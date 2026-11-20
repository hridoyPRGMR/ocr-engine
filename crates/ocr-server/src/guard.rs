//! Rate limiting and authentication guards.
//!
//! Layering (outermost first): per-IP limit + auth-failure lockout (all routes except
//! `/v1/health`) -> API-key authentication (`/v1/ocr`, `/v1/info`) -> per-key limit (`/v1/ocr`).
//! All state is in memory and per replica.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::MethodRouter;
use axum::Router;
use governor::clock::{Clock, DefaultClock};
use governor::{DefaultDirectRateLimiter, DefaultKeyedRateLimiter, Quota, RateLimiter};
use tracing::warn;

use crate::ApiError;

// ---------------------------------------------------------------- configuration

/// A token-bucket rate: `count` tokens per `per`, bucket capacity `burst`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rate {
    pub count: u32,
    pub per: Duration,
    pub burst: u32,
}

impl Rate {
    /// Parse `N/unit[:burst]` (unit: sec|s|second, min|m|minute, hour|h|hr). `0`, `off` (and
    /// `0/min`) mean "disabled" and yield `Ok(None)`. Burst defaults to `N`.
    pub fn parse(s: &str) -> Result<Option<Rate>, String> {
        let t = s.trim().to_ascii_lowercase();
        if t.is_empty() {
            return Err("empty rate (use e.g. `60/min`, or `off`)".into());
        }
        if t == "off" || t == "0" {
            return Ok(None);
        }
        let (rate, burst) = match t.split_once(':') {
            Some((r, b)) => (r, Some(b)),
            None => (t.as_str(), None),
        };
        let (n, unit) = rate
            .split_once('/')
            .ok_or_else(|| format!("`{s}`: expected N/sec, N/min or N/hour"))?;
        let count: u32 = n
            .trim()
            .parse()
            .map_err(|_| format!("`{s}`: `{n}` is not a whole number"))?;
        let per = match unit.trim() {
            "s" | "sec" | "second" => Duration::from_secs(1),
            "m" | "min" | "minute" => Duration::from_secs(60),
            "h" | "hr" | "hour" => Duration::from_secs(3600),
            u => return Err(format!("`{s}`: unknown unit `{u}` (use sec, min or hour)")),
        };
        if count == 0 {
            return Ok(None);
        }
        if count > 1_000_000 {
            return Err(format!("`{s}`: rate too high (max 1000000 per unit)"));
        }
        let burst = match burst {
            None => count,
            Some(b) => b
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|b| *b >= 1)
                .ok_or_else(|| format!("`{s}`: burst `{b}` must be a whole number >= 1"))?,
        };
        Ok(Some(Rate { count, per, burst }))
    }

    /// Time to refill one token.
    fn cell(&self) -> Duration {
        self.per / self.count
    }

    /// Time for an empty bucket to fill completely.
    fn full_refill(&self) -> Duration {
        self.cell() * self.burst
    }

    fn quota(&self) -> Quota {
        Quota::with_period(self.cell())
            .expect("rate validated")
            .allow_burst(NonZeroU32::new(self.burst).expect("burst validated"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateLimitConfig {
    /// Default per-API-key limit on `/v1/ocr` (`None` = unlimited).
    pub per_key: Option<Rate>,
    /// Per-key-name overrides (`None` = unlimited for that key).
    pub per_key_overrides: Vec<(String, Option<Rate>)>,
    /// Per-client-IP limit on every route except `/v1/health`.
    pub per_ip: Option<Rate>,
    /// Failed authentications per client IP; once exceeded the IP is locked out (429).
    pub auth_failures_per_ip: Option<Rate>,
    /// Take the client IP from the right-most `X-Forwarded-For` entry instead of the socket peer.
    pub trust_forwarded_for: bool,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        let r = |count, per, burst| {
            Some(Rate {
                count,
                per: Duration::from_secs(per),
                burst,
            })
        };
        Self {
            per_key: r(60, 60, 10),
            per_key_overrides: vec![],
            per_ip: r(120, 60, 30),
            auth_failures_per_ip: r(10, 60, 10),
            trust_forwarded_for: false,
        }
    }
}

impl RateLimitConfig {
    /// Build from environment-like lookups. Errors name the offending variable.
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let mut c = Self::default();
        let rate = |var: &str, slot: &mut Option<Rate>| -> Result<(), String> {
            if let Some(v) = get(var) {
                *slot = Rate::parse(&v).map_err(|e| format!("invalid {var}: {e}"))?;
            }
            Ok(())
        };
        rate("OCR_RATE_LIMIT_PER_KEY", &mut c.per_key)?;
        rate("OCR_RATE_LIMIT_PER_IP", &mut c.per_ip)?;
        rate("OCR_AUTH_FAILURES_PER_IP", &mut c.auth_failures_per_ip)?;
        if let Some(v) = get("OCR_RATE_LIMIT_OVERRIDES") {
            for e in v.split(',').map(str::trim).filter(|e| !e.is_empty()) {
                let (name, r) = e.split_once(':').ok_or_else(|| {
                    format!("invalid OCR_RATE_LIMIT_OVERRIDES: `{e}` is not name:rate (e.g. copilot:120/min)")
                })?;
                if name.trim().is_empty() {
                    return Err(format!(
                        "invalid OCR_RATE_LIMIT_OVERRIDES: `{e}` has no key name"
                    ));
                }
                let r = Rate::parse(r)
                    .map_err(|er| format!("invalid OCR_RATE_LIMIT_OVERRIDES: {er}"))?;
                c.per_key_overrides.push((name.trim().to_string(), r));
            }
        }
        if let Some(v) = get("OCR_TRUST_FORWARDED_FOR") {
            c.trust_forwarded_for = match v.trim().to_ascii_lowercase().as_str() {
                "true" | "1" => true,
                "false" | "0" | "" => false,
                _ => {
                    return Err(format!(
                        "invalid OCR_TRUST_FORWARDED_FOR: `{v}` (use true or false)"
                    ))
                }
            };
        }
        Ok(c)
    }
}

// ---------------------------------------------------------------- state

/// Per-client-IP key. IPv6 is truncated to its /64 so one host cannot dodge limits by rotating
/// addresses inside its prefix; IPv4-mapped IPv6 is folded to IPv4.
fn ip_key(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => {
                let mut o = v6.octets();
                o[8..].fill(0);
                IpAddr::V6(o.into())
            }
        },
    }
}

fn retry_secs(d: Duration) -> u64 {
    (d.as_secs() + u64::from(d.subsec_nanos() > 0)).max(1)
}

/// Authenticated key name, inserted into request extensions by [`auth_mw`].
#[derive(Debug, Clone)]
pub struct KeyName(pub String);

#[derive(Clone, Copy)]
struct ClientIp(IpAddr);

pub struct Guard {
    api_keys: Vec<(String, String)>,
    trust_xff: bool,
    ip_limiter: Option<DefaultKeyedRateLimiter<IpAddr>>,
    fail_limiter: Option<(DefaultKeyedRateLimiter<IpAddr>, Duration)>,
    /// Locked-out IPs -> lockout end. Only filled by failed authentications.
    lockouts: Mutex<HashMap<IpAddr, Instant>>,
    /// One bucket per configured key name (bounded by configuration, no eviction needed).
    key_limiters: HashMap<String, DefaultDirectRateLimiter>,
    /// Throttles the warn lines themselves: one line per subject per minute.
    log_limiter: DefaultKeyedRateLimiter<String>,
    clock: DefaultClock,
}

impl Guard {
    pub fn new(api_keys: &[(String, String)], cfg: &RateLimitConfig) -> Self {
        let mut key_limiters = HashMap::new();
        for (name, _) in api_keys {
            let rate = cfg
                .per_key_overrides
                .iter()
                .rev()
                .find(|(n, _)| n == name)
                .map(|(_, r)| *r)
                .unwrap_or(cfg.per_key);
            if let Some(r) = rate {
                key_limiters.insert(name.clone(), RateLimiter::direct(r.quota()));
            }
        }
        for (n, _) in &cfg.per_key_overrides {
            if !api_keys.iter().any(|(k, _)| k == n) {
                warn!(key = %n, "OCR_RATE_LIMIT_OVERRIDES names a key that is not in OCR_API_KEYS");
            }
        }
        Self {
            api_keys: api_keys.to_vec(),
            trust_xff: cfg.trust_forwarded_for,
            ip_limiter: cfg.per_ip.map(|r| RateLimiter::keyed(r.quota())),
            fail_limiter: cfg
                .auth_failures_per_ip
                .map(|r| (RateLimiter::keyed(r.quota()), r.full_refill())),
            lockouts: Mutex::new(HashMap::new()),
            key_limiters,
            log_limiter: RateLimiter::keyed(
                Quota::with_period(Duration::from_secs(60))
                    .unwrap()
                    .allow_burst(NonZeroU32::MIN),
            ),
            clock: DefaultClock::default(),
        }
    }

    /// Evict idle entries (buckets that have fully refilled carry no information). Called
    /// periodically by [`Guard::spawn_cleanup`].
    pub fn cleanup(&self) {
        for l in self
            .ip_limiter
            .iter()
            .chain(self.fail_limiter.iter().map(|(l, _)| l))
        {
            l.retain_recent();
            l.shrink_to_fit();
        }
        self.log_limiter.retain_recent();
        self.log_limiter.shrink_to_fit();
        let now = Instant::now();
        let mut lo = self.lockouts.lock().unwrap();
        lo.retain(|_, end| *end > now);
        lo.shrink_to_fit();
    }

    /// Number of tracked IP buckets (for tests/metrics).
    pub fn tracked_ips(&self) -> usize {
        self.ip_limiter.as_ref().map_or(0, |l| l.len())
    }

    /// Run [`Guard::cleanup`] every `every` on the tokio runtime.
    pub fn spawn_cleanup(self: &Arc<Self>, every: Duration) {
        let g = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut t = tokio::time::interval(every);
            loop {
                t.tick().await;
                match g.upgrade() {
                    Some(g) => g.cleanup(),
                    None => break,
                }
            }
        });
    }

    fn warn_ok(&self, subject: String) -> bool {
        self.log_limiter.check_key(&subject).is_ok()
    }

    fn client_ip(&self, req: &Request) -> IpAddr {
        let peer = req
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|c| c.0.ip())
            .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        let ip = if self.trust_xff {
            rightmost_forwarded(req.headers()).unwrap_or(peer)
        } else {
            peer
        };
        ip_key(ip)
    }

    fn locked_out(&self, ip: IpAddr) -> Option<Duration> {
        let mut lo = self.lockouts.lock().unwrap();
        let now = Instant::now();
        match lo.get(&ip) {
            Some(end) if *end > now => Some(*end - now),
            Some(_) => {
                lo.remove(&ip);
                None
            }
            None => None,
        }
    }

    /// Count a failed authentication; start a lockout when the failure bucket is exhausted.
    fn record_failure(&self, ip: IpAddr) {
        let Some((l, lock_for)) = &self.fail_limiter else {
            return;
        };
        if l.check_key(&ip).is_err() {
            self.lockouts
                .lock()
                .unwrap()
                .insert(ip, Instant::now() + *lock_for);
            if self.warn_ok(format!("lockout:{ip}")) {
                warn!(client_ip = %ip, lockout_secs = lock_for.as_secs(), "too many failed authentications: client locked out");
            }
        }
    }

    fn authenticate(&self, headers: &HeaderMap) -> Option<&str> {
        let given = headers
            .get("x-api-key")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let mut found = None;
        for (name, key) in &self.api_keys {
            if ct_eq(given, key) {
                found = Some(name.as_str());
            }
        }
        found
    }
}

/// Constant-time-ish comparison (length leak only).
fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

/// Right-most `X-Forwarded-For` entry (the one our own ingress appended; everything to its left
/// is client-controlled). Multiple header lines are treated as one comma-joined list.
fn rightmost_forwarded(h: &HeaderMap) -> Option<IpAddr> {
    let last = h
        .get_all("x-forwarded-for")
        .iter()
        .next_back()?
        .to_str()
        .ok()?;
    let tok = last.rsplit(',').next()?.trim();
    tok.parse::<IpAddr>()
        .ok()
        .or_else(|| tok.parse::<SocketAddr>().ok().map(|s| s.ip()))
}

fn limited(what: &str, wait: Duration) -> Response {
    ApiError::rate_limited(what, retry_secs(wait)).into_response()
}

// ---------------------------------------------------------------- middleware

async fn ip_mw(State(g): State<Arc<Guard>>, mut req: Request, next: Next) -> Response {
    if req.uri().path() == "/v1/health" {
        return next.run(req).await;
    }
    let ip = g.client_ip(&req);
    req.extensions_mut().insert(ClientIp(ip));
    if let Some(wait) = g.locked_out(ip) {
        return limited(
            "too many failed authentication attempts; try again later",
            wait,
        );
    }
    if let Some(l) = &g.ip_limiter {
        if let Err(nu) = l.check_key(&ip) {
            if g.warn_ok(format!("ip:{ip}")) {
                warn!(client_ip = %ip, "per-IP rate limit exceeded");
            }
            return limited(
                "rate limit exceeded for this client",
                nu.wait_time_from(g.clock.now()),
            );
        }
    }
    next.run(req).await
}

async fn auth_mw(State(g): State<Arc<Guard>>, mut req: Request, next: Next) -> Response {
    match g.authenticate(req.headers()).map(str::to_string) {
        Some(name) => {
            req.extensions_mut().insert(KeyName(name));
            next.run(req).await
        }
        None => {
            let ip = req
                .extensions()
                .get::<ClientIp>()
                .map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |c| c.0);
            g.record_failure(ip);
            tracing::debug!(client_ip = %ip, "rejected request: invalid api key");
            ApiError::new(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "missing or invalid X-Api-Key",
            )
            .into_response()
        }
    }
}

async fn key_mw(State(g): State<Arc<Guard>>, req: Request, next: Next) -> Response {
    if let Some(KeyName(name)) = req.extensions().get::<KeyName>() {
        if let Some(l) = g.key_limiters.get(name) {
            if let Err(nu) = l.check() {
                if g.warn_ok(format!("key:{name}")) {
                    warn!(api_key = %name, "per-key rate limit exceeded");
                }
                return limited(
                    "rate limit exceeded for this API key",
                    nu.wait_time_from(g.clock.now()),
                );
            }
        }
    }
    next.run(req).await
}

/// Assemble the guarded route table. `/v1/health` is open and not rate limited; `/v1/info`
/// needs a valid key; `/v1/ocr` needs a valid key and is limited per key name.
pub fn assemble<S: Clone + Send + Sync + 'static>(
    guard: Arc<Guard>,
    ocr: MethodRouter<S>,
    info: MethodRouter<S>,
    health: MethodRouter<S>,
) -> Router<S> {
    let ocr_r = Router::new()
        .route("/v1/ocr", ocr)
        .route_layer(middleware::from_fn_with_state(guard.clone(), key_mw));
    let protected = Router::new()
        .route("/v1/info", info)
        .merge(ocr_r)
        .route_layer(middleware::from_fn_with_state(guard.clone(), auth_mw));
    Router::new()
        .merge(protected)
        .route("/v1/health", health)
        // The fallback must be added before the layer so unknown routes are throttled too.
        .fallback(|| async { ApiError::new(StatusCode::NOT_FOUND, "not_found", "no such route") })
        .layer(middleware::from_fn_with_state(guard, ip_mw))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request as HttpRequest;
    use axum::routing::{get, post};
    use tower::ServiceExt;

    fn keys() -> Vec<(String, String)> {
        vec![("a".into(), "sa".into()), ("b".into(), "sb".into())]
    }

    fn cfg(f: impl Fn(&mut RateLimitConfig)) -> RateLimitConfig {
        let mut c = RateLimitConfig {
            per_key: None,
            per_key_overrides: vec![],
            per_ip: None,
            auth_failures_per_ip: None,
            trust_forwarded_for: false,
        };
        f(&mut c);
        c
    }

    fn r(s: &str) -> Option<Rate> {
        Rate::parse(s).unwrap()
    }

    fn app(c: RateLimitConfig) -> (Router, Arc<Guard>) {
        let g = Arc::new(Guard::new(&keys(), &c));
        let app = assemble(
            g.clone(),
            post(|| async { "ocr" }),
            get(|| async { "info" }),
            get(|| async { "health" }),
        );
        (app, g)
    }

    async fn send(
        app: &Router,
        method: &str,
        path: &str,
        key: Option<&str>,
        peer: &str,
        xff: &[&str],
    ) -> Response {
        let mut b = HttpRequest::builder().method(method).uri(path);
        if let Some(k) = key {
            b = b.header("x-api-key", k);
        }
        for x in xff {
            b = b.header("x-forwarded-for", *x);
        }
        let mut req = b.body(Body::empty()).unwrap();
        let addr: SocketAddr = format!("{peer}:4000").parse().unwrap();
        req.extensions_mut().insert(ConnectInfo(addr));
        app.clone().oneshot(req).await.unwrap()
    }

    async fn ocr(app: &Router, key: Option<&str>, peer: &str) -> Response {
        send(app, "POST", "/v1/ocr", key, peer, &[]).await
    }

    async fn code(r: Response) -> String {
        let b = axum::body::to_bytes(r.into_body(), 4096).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&b).unwrap_or_default();
        v["error"]["code"].as_str().unwrap_or("").to_string()
    }

    #[test]
    fn rate_parsing() {
        let x = r("60/min").unwrap();
        assert_eq!((x.count, x.per, x.burst), (60, Duration::from_secs(60), 60));
        let x = r("5/sec:2").unwrap();
        assert_eq!((x.count, x.per, x.burst), (5, Duration::from_secs(1), 2));
        assert_eq!(r("10/hour").unwrap().per, Duration::from_secs(3600));
        assert_eq!(r(" 3/MIN ").unwrap().count, 3);
        for off in ["0", "off", "OFF", "0/min"] {
            assert!(Rate::parse(off).unwrap().is_none(), "{off}");
        }
        for bad in [
            "",
            "60",
            "abc/min",
            "-1/min",
            "5/day",
            "5/min:0",
            "5/min:x",
            "5/",
            "/min",
            "9999999/sec",
        ] {
            assert!(Rate::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn config_from_env_and_errors() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            RateLimitConfig::from_env(move |k| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.to_string())
            })
        };
        let d = env(&[]).unwrap();
        assert_eq!(d, RateLimitConfig::default());
        assert!(!d.trust_forwarded_for);
        let c = env(&[
            ("OCR_RATE_LIMIT_PER_KEY", "30/min:5"),
            ("OCR_RATE_LIMIT_OVERRIDES", "copilot:120/min, batch:off"),
            ("OCR_RATE_LIMIT_PER_IP", "off"),
            ("OCR_TRUST_FORWARDED_FOR", "true"),
        ])
        .unwrap();
        assert_eq!(c.per_key.unwrap().burst, 5);
        assert_eq!(c.per_ip, None);
        assert!(c.trust_forwarded_for);
        assert_eq!(c.per_key_overrides.len(), 2);
        assert_eq!(c.per_key_overrides[0].0, "copilot");
        assert_eq!(c.per_key_overrides[1].1, None);

        for (k, v, needle) in [
            ("OCR_RATE_LIMIT_PER_KEY", "fast", "OCR_RATE_LIMIT_PER_KEY"),
            ("OCR_RATE_LIMIT_PER_IP", "10/day", "unknown unit"),
            (
                "OCR_AUTH_FAILURES_PER_IP",
                "x/min",
                "OCR_AUTH_FAILURES_PER_IP",
            ),
            ("OCR_RATE_LIMIT_OVERRIDES", "copilot", "name:rate"),
            (
                "OCR_RATE_LIMIT_OVERRIDES",
                "copilot:fast",
                "OCR_RATE_LIMIT_OVERRIDES",
            ),
            ("OCR_RATE_LIMIT_OVERRIDES", ":10/min", "no key name"),
            (
                "OCR_TRUST_FORWARDED_FOR",
                "maybe",
                "OCR_TRUST_FORWARDED_FOR",
            ),
        ] {
            let pairs: &'static [(&str, &str)] = Box::leak(Box::new([(k, v)]));
            let e = env(pairs).unwrap_err();
            assert!(e.contains(needle), "{k}={v}: {e}");
        }
    }

    #[tokio::test]
    async fn key_limit_429_with_retry_after_and_code() {
        let (app, _) = app(cfg(|c| c.per_key = r("60/min:2")));
        assert_eq!(ocr(&app, Some("sa"), "1.1.1.1").await.status(), 200);
        assert_eq!(ocr(&app, Some("sa"), "1.1.1.1").await.status(), 200);
        let res = ocr(&app, Some("sa"), "1.1.1.1").await;
        assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS);
        let ra: u64 = res.headers()["retry-after"]
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!((1..=2).contains(&ra), "retry-after {ra}");
        assert_eq!(code(res).await, "rate_limited");
    }

    #[tokio::test]
    async fn keys_have_independent_buckets_and_overrides_apply() {
        let (app, _) = app(cfg(|c| {
            c.per_key = r("60/min:1");
            c.per_key_overrides = vec![("b".into(), r("60/min:3"))];
        }));
        assert_eq!(ocr(&app, Some("sa"), "1.1.1.1").await.status(), 200);
        assert_eq!(ocr(&app, Some("sa"), "1.1.1.1").await.status(), 429);
        // b unaffected by a's exhaustion, and has its own larger burst.
        for _ in 0..3 {
            assert_eq!(ocr(&app, Some("sb"), "1.1.1.1").await.status(), 200);
        }
        assert_eq!(ocr(&app, Some("sb"), "1.1.1.1").await.status(), 429);
        // an override of `off` disables the limit for that key
        let (app, _) = app_off();
        for _ in 0..5 {
            assert_eq!(ocr(&app, Some("sb"), "1.1.1.1").await.status(), 200);
        }
        assert_eq!(ocr(&app, Some("sa"), "1.1.1.1").await.status(), 200);
        assert_eq!(ocr(&app, Some("sa"), "1.1.1.1").await.status(), 429);
    }

    fn app_off() -> (Router, Arc<Guard>) {
        app(cfg(|c| {
            c.per_key = r("60/min:1");
            c.per_key_overrides = vec![("b".into(), None)];
        }))
    }

    #[tokio::test]
    async fn ip_limit_applies_before_auth_and_skips_health() {
        let (app, _) = app(cfg(|c| c.per_ip = r("60/min:2")));
        // anonymous requests (no key) are counted: 401, 401, then 429 before auth runs
        assert_eq!(ocr(&app, None, "2.2.2.2").await.status(), 401);
        assert_eq!(ocr(&app, None, "2.2.2.2").await.status(), 401);
        let res = ocr(&app, Some("sa"), "2.2.2.2").await; // even a valid key is throttled
        assert_eq!(res.status(), 429);
        assert!(res.headers().contains_key("retry-after"));
        assert_eq!(code(res).await, "rate_limited");
        // unknown routes are throttled too
        assert_eq!(
            send(&app, "GET", "/nope", None, "2.2.2.2", &[])
                .await
                .status(),
            429
        );
        // health is neither counted nor limited
        for _ in 0..10 {
            assert_eq!(
                send(&app, "GET", "/v1/health", None, "2.2.2.2", &[])
                    .await
                    .status(),
                200
            );
        }
        // another IP is unaffected
        assert_eq!(ocr(&app, Some("sa"), "3.3.3.3").await.status(), 200);
    }

    #[tokio::test]
    async fn auth_failure_lockout() {
        let (app, _) = app(cfg(|c| c.auth_failures_per_ip = r("60/min:3")));
        for _ in 0..3 {
            assert_eq!(ocr(&app, Some("wrong"), "4.4.4.4").await.status(), 401);
        }
        // 4th failure exhausts the bucket and starts the lockout (still reported as 401)
        assert_eq!(ocr(&app, Some("wrong"), "4.4.4.4").await.status(), 401);
        // now everything from that IP is 429 (even a valid key and /v1/info), until refill
        let res = ocr(&app, Some("sa"), "4.4.4.4").await;
        assert_eq!(res.status(), 429);
        let ra: u64 = res.headers()["retry-after"]
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!(
            (1..=3).contains(&ra),
            "full refill of 3 tokens at 1/s: {ra}"
        );
        assert_eq!(code(res).await, "rate_limited");
        assert_eq!(
            send(&app, "GET", "/v1/info", Some("sa"), "4.4.4.4", &[])
                .await
                .status(),
            429
        );
        // health stays open; other IPs unaffected
        assert_eq!(
            send(&app, "GET", "/v1/health", None, "4.4.4.4", &[])
                .await
                .status(),
            200
        );
        assert_eq!(ocr(&app, Some("sa"), "5.5.5.5").await.status(), 200);
    }

    #[tokio::test]
    async fn lockout_expires() {
        let (app, _) = app(cfg(|c| c.auth_failures_per_ip = r("600/sec:1")));
        assert_eq!(ocr(&app, Some("x"), "4.4.4.4").await.status(), 401);
        assert_eq!(ocr(&app, Some("x"), "4.4.4.4").await.status(), 401);
        assert_eq!(ocr(&app, Some("sa"), "4.4.4.4").await.status(), 429);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(ocr(&app, Some("sa"), "4.4.4.4").await.status(), 200);
    }

    #[tokio::test]
    async fn forwarded_for_ignored_unless_trusted() {
        let (app, _) = app(cfg(|c| c.per_ip = r("60/min:1")));
        // not trusted: header is ignored, both requests share the peer's bucket
        assert_eq!(
            send(&app, "POST", "/v1/ocr", Some("sa"), "6.6.6.6", &["9.9.9.1"])
                .await
                .status(),
            200
        );
        assert_eq!(
            send(&app, "POST", "/v1/ocr", Some("sa"), "6.6.6.6", &["9.9.9.2"])
                .await
                .status(),
            429
        );
    }

    #[tokio::test]
    async fn forwarded_for_rightmost_when_trusted() {
        let (app, _) = app(cfg(|c| {
            c.per_ip = r("60/min:1");
            c.trust_forwarded_for = true;
        }));
        let s = |peer: &'static str, xff: &'static [&'static str]| {
            let app = app.clone();
            async move {
                send(&app, "POST", "/v1/ocr", Some("sa"), peer, xff)
                    .await
                    .status()
            }
        };
        // left-most (spoofed) differs, right-most identical -> same bucket
        assert_eq!(s("10.0.0.1", &["1.1.1.1, 7.7.7.7"]).await, 200);
        assert_eq!(s("10.0.0.1", &["2.2.2.2, 7.7.7.7"]).await, 429);
        // a different right-most entry is a different client, even from the same peer
        assert_eq!(s("10.0.0.1", &["2.2.2.2, 8.8.8.8"]).await, 200);
        // multiple header lines: the last line's last entry wins
        assert_eq!(s("10.0.0.1", &["1.1.1.1", "3.3.3.3, 7.7.7.7"]).await, 429);
        // port suffix is tolerated; garbage / missing header falls back to the peer address
        assert_eq!(s("10.0.0.1", &["4.4.4.4:5555"]).await, 200);
        assert_eq!(s("10.0.0.2", &["junk"]).await, 200);
        assert_eq!(s("10.0.0.2", &[]).await, 429);
    }

    #[test]
    fn ipv6_grouped_by_slash_64_and_mapped_folded() {
        let a: IpAddr = "2001:db8:1:2:aaaa::1".parse().unwrap();
        let b: IpAddr = "2001:db8:1:2:bbbb::2".parse().unwrap();
        let c: IpAddr = "2001:db8:1:3::1".parse().unwrap();
        assert_eq!(ip_key(a), ip_key(b));
        assert_ne!(ip_key(a), ip_key(c));
        let m: IpAddr = "::ffff:1.2.3.4".parse().unwrap();
        assert_eq!(ip_key(m), "1.2.3.4".parse::<IpAddr>().unwrap());
    }

    #[tokio::test]
    async fn info_needs_key_health_stays_open() {
        let (app, _) = app(RateLimitConfig::default());
        let r1 = send(&app, "GET", "/v1/info", None, "1.1.1.1", &[]).await;
        assert_eq!(r1.status(), 401);
        assert_eq!(code(r1).await, "unauthorized");
        assert_eq!(
            send(&app, "GET", "/v1/info", Some("nope"), "1.1.1.1", &[])
                .await
                .status(),
            401
        );
        assert_eq!(
            send(&app, "GET", "/v1/info", Some("sa"), "1.1.1.1", &[])
                .await
                .status(),
            200
        );
        assert_eq!(
            send(&app, "GET", "/v1/health", None, "1.1.1.1", &[])
                .await
                .status(),
            200
        );
    }

    #[tokio::test]
    async fn idle_ip_buckets_are_evicted() {
        let (app, g) = app(cfg(|c| c.per_ip = r("1000/sec:2")));
        for i in 0..200u32 {
            let ip = format!("10.1.{}.{}", i / 250, i % 250 + 1);
            send(&app, "GET", "/nope", None, &ip, &[]).await;
        }
        assert!(g.tracked_ips() >= 150);
        tokio::time::sleep(Duration::from_millis(20)).await; // 2 tokens refill in 2ms
        g.cleanup();
        assert_eq!(g.tracked_ips(), 0);
    }
}
