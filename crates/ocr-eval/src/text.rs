//! Text normalisation, amount extraction and fuzzy matching. Pure functions, no OCR.

/// Characters treated as OCR punctuation noise at token edges.
const EDGE_NOISE: &[char] = &[
    '.', ',', ':', ';', '|', '!', '_', '\'', '"', '`', '*', '~', '(', ')', '[', ']', '{', '}', '<',
    '>', '=', '-', '$',
];

fn trim_noise(t: &str) -> &str {
    t.trim_matches(|c| EDGE_NOISE.contains(&c))
}

/// Canonical decimal string for an amount-like token, or `None` if the token is not a number.
/// Accepts `56.58`, `$56.58`, `1,234.56`, `1,234` (thousands), `56,58` (decimal comma, exactly
/// two decimals) and a leading `-`. Anything else (e.g. `y5.90`, `56,5`) is not an amount.
pub fn parse_amount_token(tok: &str) -> Option<String> {
    let cleaned: String = tok.chars().filter(|&c| c != '$').collect();
    let neg = cleaned.trim_start_matches(['(', '*']).starts_with('-')
        && cleaned.chars().any(|c| c.is_ascii_digit());
    let t = trim_noise(&cleaned);
    if t.is_empty()
        || !t
            .chars()
            .all(|c| c.is_ascii_digit() || c == '.' || c == ',')
    {
        return None;
    }
    if !t.chars().next()?.is_ascii_digit() {
        return None;
    }
    let out = if t.contains(',') && t.contains('.') {
        // thousands separators then a decimal point
        let (int, frac) = t.split_once('.')?;
        if !valid_thousands(int) || frac.is_empty() || frac.contains(',') {
            return None;
        }
        format!("{}.{frac}", int.replace(',', ""))
    } else if t.contains(',') {
        if valid_thousands(t) {
            t.replace(',', "")
        } else {
            let (int, frac) = t.split_once(',')?;
            if frac.len() == 2 && !int.is_empty() && !int.contains(',') && !frac.contains(',') {
                format!("{int}.{frac}")
            } else {
                return None;
            }
        }
    } else {
        if t.matches('.').count() > 1 || t.ends_with('.') {
            return None;
        }
        t.to_string()
    };
    Some(if neg { format!("-{out}") } else { out })
}

fn valid_thousands(s: &str) -> bool {
    let mut parts = s.split(',');
    match parts.next() {
        Some(first)
            if (1..=3).contains(&first.len()) && first.chars().all(|c| c.is_ascii_digit()) => {}
        _ => return false,
    }
    let mut n = 0;
    for p in parts {
        n += 1;
        if p.len() != 3 || !p.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
    }
    n > 0
}

/// Canonical form of a labelled amount (falls back to the trimmed raw string).
pub fn canonical_label_amount(s: &str) -> String {
    parse_amount_token(s.trim()).unwrap_or_else(|| s.trim().to_string())
}

/// Numeric tokens of a line, canonicalised (in order, duplicates kept).
pub fn extract_amounts(text: &str) -> Vec<String> {
    text.split_whitespace()
        .filter_map(parse_amount_token)
        .collect()
}

/// Uppercase, collapse whitespace, strip `$`, canonicalise numbers (`1,234.50` -> `1234.50`) and
/// strip punctuation noise at token edges.
pub fn normalize(s: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for tok in s.split_whitespace() {
        let tok: String = tok.chars().filter(|&c| c != '$').collect();
        if let Some(a) = parse_amount_token(&tok) {
            out.push(a);
            continue;
        }
        let t = trim_noise(&tok);
        if !t.is_empty() {
            out.push(t.to_uppercase());
        }
    }
    out.join(" ")
}

pub fn levenshtein(a: &[char], b: &[char]) -> usize {
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// Normalised Levenshtein similarity in `[0, 1]` (1 = identical). Two empty strings are 1.
pub fn similarity(a: &str, b: &str) -> f64 {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let m = a.len().max(b.len());
    if m == 0 {
        return 1.0;
    }
    1.0 - levenshtein(&a, &b) as f64 / m as f64
}

/// Best similarity of `label` against a window of the *leading* text of `line` (both already
/// normalised). Windows start at the line start or after leading numeric/single-char tokens (so a leading
/// quantity such as `1 COFFEE` does not hurt) and are `len(label)-1 ..= len(label)+2` chars long.
pub fn leading_match(label: &str, line: &str) -> f64 {
    let l: Vec<char> = label.chars().collect();
    let c: Vec<char> = line.chars().collect();
    if l.is_empty() || c.is_empty() {
        return 0.0;
    }
    // Start at the line start, and after up to two leading "noise" tokens (a quantity such as
    // `2`, or a stray single character) so `1 COFFEE` still matches `COFFEE` but `SUB TOTAL`
    // does not match `TOTAL`.
    let mut starts = vec![0usize];
    let mut pos = 0usize;
    for _ in 0..2 {
        let tok_end = c[pos..].iter().position(|&ch| ch == ' ').map(|p| pos + p);
        let Some(end) = tok_end else { break };
        let tok = &c[pos..end];
        if tok.len() > 1 && !tok.iter().all(|ch| ch.is_ascii_digit()) {
            break;
        }
        pos = end + 1;
        starts.push(pos);
    }
    let mut best = 0.0f64;
    for s in starts {
        let rest = &c[s..];
        let lo = l.len().saturating_sub(1).max(1);
        for len in lo..=l.len() + 2 {
            let w = &rest[..len.min(rest.len())];
            let m = l.len().max(w.len());
            let sim = 1.0 - levenshtein(&l, w) as f64 / m as f64;
            best = best.max(sim);
            if len >= rest.len() {
                break;
            }
        }
    }
    best
}

/// True if the (normalised) line contains a word fuzzy-matching `TOTAL` that is not part of
/// `SUB TOTAL` or `TOTAL TAX`.
pub fn has_total_word(norm_line: &str) -> bool {
    let toks: Vec<&str> = norm_line.split(' ').collect();
    toks.iter().enumerate().any(|(i, t)| {
        similarity(t, "TOTAL") >= 0.7
            && !(i > 0 && similarity(toks[i - 1], "SUB") >= 0.7)
            && !(i + 1 < toks.len() && similarity(toks[i + 1], "TAX") >= 0.7)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amounts_forms() {
        assert_eq!(parse_amount_token("56.58").as_deref(), Some("56.58"));
        assert_eq!(parse_amount_token("$56.58").as_deref(), Some("56.58"));
        assert_eq!(parse_amount_token("56,58").as_deref(), Some("56.58"));
        assert_eq!(parse_amount_token("1,234.56").as_deref(), Some("1234.56"));
        assert_eq!(parse_amount_token("1,234").as_deref(), Some("1234"));
        assert_eq!(parse_amount_token("56.58.").as_deref(), Some("56.58"));
        assert_eq!(parse_amount_token("-3.00").as_deref(), Some("-3.00"));
        assert_eq!(parse_amount_token("56,5"), None);
        assert_eq!(parse_amount_token("y5.90"), None);
        assert_eq!(parse_amount_token("12:53:10"), None);
        assert_eq!(parse_amount_token("TOTAL"), None);
        assert_eq!(parse_amount_token("1.2.3"), None);
    }

    #[test]
    fn extract_from_line() {
        assert_eq!(extract_amounts("TOTAL:   $56.58"), vec!["56.58"]);
        assert_eq!(extract_amounts("1 Coffee 3.00"), vec!["1", "3.00"]);
        assert!(extract_amounts("Lunch y5.90").is_empty());
    }

    #[test]
    fn normalisation() {
        assert_eq!(normalize("  Sub   Total: $51.90 "), "SUB TOTAL 51.90");
        assert_eq!(normalize("**Tax 1:  |4,68"), "TAX 1 4.68");
        assert_eq!(normalize("Total $1,234.50"), "TOTAL 1234.50");
        assert_eq!(normalize("5/26/2016"), "5/26/2016");
    }

    #[test]
    fn fuzzy() {
        assert_eq!(similarity("ABC", "ABC"), 1.0);
        assert!((similarity("KITTEN", "SITTING") - (1.0 - 3.0 / 7.0)).abs() < 1e-9);
        assert_eq!(similarity("", ""), 1.0);
        assert!(leading_match("COFFEE", "1 COFFEE 3.00") >= 0.99);
        assert!(leading_match("SUB TOTAL", "SUB T0TAL 51.90") >= 0.7);
        assert!(leading_match("SODA", "CHEESE STEAK 10.49") < 0.7);
        assert!(leading_match("TOTAL", "SUB TOTAL 51.90") < 0.7);
        assert!(leading_match("LUNCH", "D LUNCH 45.90") >= 0.99);
    }

    #[test]
    fn total_word() {
        assert!(has_total_word("TOTAL 56.58"));
        assert!(has_total_word("TOTAI 56.58"));
        assert!(!has_total_word("SUB TOTAL 51.90"));
        assert!(!has_total_word("SUBTOTAL 51.90"));
        assert!(!has_total_word("TOTAL TAX 1.74"));
        assert!(has_total_word("04/25 17:42 TOTAL 69.25"));
    }
}
