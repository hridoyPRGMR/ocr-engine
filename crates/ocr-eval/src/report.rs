//! Aggregation, table output and baseline comparison.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::Value;

use crate::score::ImageMetrics;

#[derive(Debug, Clone, Serialize)]
pub struct ImageResult {
    pub image: String,
    pub profile: String,
    pub quality: Vec<String>,
    pub usable: bool,
    pub latency_ms: f64,
    pub error: Option<String>,
    pub metrics: ImageMetrics,
    pub ocr_lines: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Default)]
pub struct Ratio {
    pub num: f64,
    pub den: f64,
    pub value: Option<f64>,
}

impl Ratio {
    fn new(num: f64, den: f64) -> Self {
        Self {
            num,
            den,
            value: (den > 0.0).then(|| num / den),
        }
    }
}

/// (JSON key, table header)
pub const METRICS: [(&str, &str); 10] = [
    ("amount_recall", "amtRec"),
    ("total_found", "totFnd"),
    ("total_paired_strict", "totPair"),
    ("total_paired_next_line", "totNext"),
    ("pair_correct", "pair OK"),
    ("pair_wrong_amount", "pair wrong"),
    ("pair_label_not_found", "pair miss"),
    ("date_found", "date"),
    ("char_similarity", "charSim"),
    ("pair_accuracy_macro", "pairMacro"),
];

#[derive(Debug, Clone, Serialize)]
pub struct Latency {
    pub mean_ms: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Agg {
    pub images: usize,
    pub errors: usize,
    pub metrics: BTreeMap<String, Ratio>,
    pub latency: Option<Latency>,
}

pub fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = (p * sorted.len() as f64).ceil().max(1.0) as usize;
    sorted[rank.min(sorted.len()) - 1]
}

fn count_opt(items: &[&ImageResult], f: impl Fn(&ImageMetrics) -> Option<bool>) -> Ratio {
    let mut num = 0.0;
    let mut den = 0.0;
    for i in items {
        if let Some(b) = f(&i.metrics) {
            den += 1.0;
            if b {
                num += 1.0;
            }
        }
    }
    Ratio::new(num, den)
}

pub fn aggregate(items: &[&ImageResult]) -> Agg {
    let sum = |f: &dyn Fn(&ImageMetrics) -> usize| {
        items.iter().map(|i| f(&i.metrics)).sum::<usize>() as f64
    };
    let pairs = sum(&|m| m.pairs_total);
    let mut metrics = BTreeMap::new();
    let mut put = |k: &str, r: Ratio| {
        metrics.insert(k.to_string(), r);
    };
    put(
        "amount_recall",
        Ratio::new(sum(&|m| m.amounts_found), sum(&|m| m.amounts_total)),
    );
    put("total_found", count_opt(items, |m| m.total_found));
    put(
        "total_paired_strict",
        count_opt(items, |m| m.total_paired_strict),
    );
    put(
        "total_paired_next_line",
        count_opt(items, |m| m.total_paired_next_line),
    );
    put("pair_correct", Ratio::new(sum(&|m| m.pairs_correct), pairs));
    put(
        "pair_wrong_amount",
        Ratio::new(sum(&|m| m.pairs_wrong_amount), pairs),
    );
    put(
        "pair_label_not_found",
        Ratio::new(sum(&|m| m.pairs_label_not_found), pairs),
    );
    put("date_found", count_opt(items, |m| m.date_found));
    let cs: f64 = items.iter().map(|i| i.metrics.char_sim_sum).sum();
    put(
        "char_similarity",
        Ratio::new(cs, sum(&|m| m.char_sim_count)),
    );
    let accs: Vec<f64> = items
        .iter()
        .filter_map(|i| i.metrics.pair_accuracy())
        .collect();
    put(
        "pair_accuracy_macro",
        Ratio::new(accs.iter().sum(), accs.len() as f64),
    );

    let mut lat: Vec<f64> = items
        .iter()
        .filter(|i| i.error.is_none())
        .map(|i| i.latency_ms)
        .collect();
    lat.sort_by(|a, b| a.total_cmp(b));
    let latency = (!lat.is_empty()).then(|| Latency {
        mean_ms: lat.iter().sum::<f64>() / lat.len() as f64,
        p50_ms: percentile(&lat, 0.5),
        p95_ms: percentile(&lat, 0.95),
    });
    Agg {
        images: items.len(),
        errors: items.iter().filter(|i| i.error.is_some()).count(),
        metrics,
        latency,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ProfileReport {
    pub overall: Agg,
    pub by_quality: BTreeMap<String, Agg>,
}

pub fn profile_report(items: &[&ImageResult]) -> ProfileReport {
    let tags: BTreeSet<&String> = items.iter().flat_map(|i| i.quality.iter()).collect();
    let by_quality = tags
        .into_iter()
        .map(|t| {
            let sel: Vec<&ImageResult> = items
                .iter()
                .copied()
                .filter(|i| i.quality.contains(t))
                .collect();
            (t.clone(), aggregate(&sel))
        })
        .collect();
    ProfileReport {
        overall: aggregate(items),
        by_quality,
    }
}

fn pct(v: Option<f64>) -> String {
    v.map_or("-".into(), |v| format!("{:.1}%", v * 100.0))
}

fn row(name: &str, a: &Agg) -> String {
    let mut s = format!("{:<14}{:>5}", name, a.images);
    for (k, _) in METRICS {
        let v = a.metrics.get(k).and_then(|r| r.value);
        s += &format!("{:>11}", pct(v));
    }
    s
}

pub fn print_table(profile: &str, r: &ProfileReport) {
    println!("\n=== profile: {profile} ===");
    let mut h = format!("{:<14}{:>5}", "group", "n");
    for (_, t) in METRICS {
        h += &format!("{t:>11}");
    }
    println!("{h}");
    println!("{}", "-".repeat(h.len()));
    println!("{}", row("ALL", &r.overall));
    for (t, a) in &r.by_quality {
        println!("{}", row(t, a));
    }
    if let Some(l) = &r.overall.latency {
        println!(
            "latency ms: mean {:.0}  p50 {:.0}  p95 {:.0}   (errors: {})",
            l.mean_ms, l.p50_ms, l.p95_ms, r.overall.errors
        );
    }
}

fn num_at<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(v, |v, k| v.get(*k))
}

/// Print metric deltas vs a baseline JSON and list images that changed on pair accuracy.
pub fn print_baseline(
    base: &Value,
    current: &BTreeMap<String, ProfileReport>,
    results: &[ImageResult],
) {
    println!("\n=== vs baseline ===");
    for (p, r) in current {
        println!("\nprofile {p}:");
        let Some(bp) = num_at(base, &["profiles", p, "overall"]) else {
            println!("  (profile not in baseline)");
            continue;
        };
        for (k, t) in METRICS {
            let now = r.overall.metrics.get(k).and_then(|x| x.value);
            let was = num_at(bp, &["metrics", k, "value"]).and_then(Value::as_f64);
            match (now, was) {
                (Some(n), Some(w)) => println!(
                    "  {t:<11} {:>7} -> {:>7}  ({:+.1} pts)",
                    pct(Some(w)),
                    pct(Some(n)),
                    (n - w) * 100.0
                ),
                _ => println!("  {t:<11} n/a"),
            }
        }
        if let (Some(l), Some(w)) = (
            &r.overall.latency,
            num_at(bp, &["latency", "mean_ms"]).and_then(Value::as_f64),
        ) {
            println!("  latency mean {:.0} -> {:.0} ms", w, l.mean_ms);
        }
        let mut base_acc: BTreeMap<String, f64> = BTreeMap::new();
        for i in base
            .get("images")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if i.get("profile").and_then(Value::as_str) != Some(p) {
                continue;
            }
            let tot = num_at(i, &["metrics", "pairs_total"]).and_then(Value::as_f64);
            let ok = num_at(i, &["metrics", "pairs_correct"]).and_then(Value::as_f64);
            if let (Some(name), Some(t), Some(o)) =
                (i.get("image").and_then(Value::as_str), tot, ok)
            {
                if t > 0.0 {
                    base_acc.insert(name.to_string(), o / t);
                }
            }
        }
        let (mut better, mut worse) = (Vec::new(), Vec::new());
        for i in results.iter().filter(|i| &i.profile == p) {
            if let (Some(n), Some(w)) = (i.metrics.pair_accuracy(), base_acc.get(&i.image)) {
                if n > w + 1e-9 {
                    better.push((&i.image, *w, n));
                } else if n < w - 1e-9 {
                    worse.push((&i.image, *w, n));
                }
            }
        }
        for (title, v) in [("better", better), ("worse", worse)] {
            println!("  images {title} on pair accuracy: {}", v.len());
            for (img, w, n) in v {
                println!("    {img}: {} -> {}", pct(Some(w)), pct(Some(n)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn res(name: &str, tags: &[&str], ok: usize, total: usize) -> ImageResult {
        ImageResult {
            image: name.into(),
            profile: "receipt".into(),
            quality: tags.iter().map(|s| s.to_string()).collect(),
            usable: true,
            latency_ms: 100.0,
            error: None,
            metrics: ImageMetrics {
                pairs_total: total,
                pairs_correct: ok,
                pairs_wrong_amount: total - ok,
                ..Default::default()
            },
            ocr_lines: vec![],
        }
    }

    #[test]
    fn aggregates_overall_and_by_tag() {
        let v = [
            res("a", &["clear"], 3, 4),
            res("b", &["clear", "tilted"], 0, 4),
        ];
        let refs: Vec<&ImageResult> = v.iter().collect();
        let r = profile_report(&refs);
        assert_eq!(r.overall.metrics["pair_correct"].value, Some(3.0 / 8.0));
        assert_eq!(
            r.by_quality["tilted"].metrics["pair_correct"].value,
            Some(0.0)
        );
        assert_eq!(r.by_quality["clear"].images, 2);
        assert_eq!(r.overall.metrics["pair_accuracy_macro"].value, Some(0.375));
    }

    #[test]
    fn percentiles() {
        let s = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0];
        assert_eq!(percentile(&s, 0.5), 5.0);
        assert_eq!(percentile(&s, 0.95), 10.0);
    }
}
