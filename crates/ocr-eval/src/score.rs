//! Labels and per-image scoring against an `OcrDocument`.

use std::collections::BTreeSet;

use ocr_core::OcrDocument;
use serde::{Deserialize, Serialize};

use crate::text::{
    canonical_label_amount, extract_amounts, has_total_word, leading_match, normalize, similarity,
};

/// Minimum similarity for a label to be considered found on an OCR line.
pub const MATCH_THRESHOLD: f64 = 0.7;

#[derive(Debug, Clone, Deserialize, Default)]
pub struct Label {
    pub image: String,
    #[serde(default)]
    pub quality: Option<Vec<String>>,
    #[serde(default)]
    pub usable: Option<bool>,
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub subtotal: Option<String>,
    #[serde(default)]
    pub tax: Option<String>,
    #[serde(default)]
    pub total: Option<String>,
    #[serde(default)]
    pub pairs: Option<Vec<(String, String)>>,
}

impl Label {
    pub fn is_usable(&self) -> bool {
        self.usable.unwrap_or(true)
    }
    pub fn tags(&self) -> Vec<String> {
        match &self.quality {
            Some(q) if !q.is_empty() => q.clone(),
            _ => vec!["untagged".to_string()],
        }
    }
}

/// An OCR line prepared for matching.
#[derive(Debug, Clone)]
pub struct PreLine {
    pub text: String,
    pub norm: String,
    pub amounts: Vec<String>,
}

pub fn prepare_lines(doc: &OcrDocument) -> Vec<PreLine> {
    doc.pages
        .iter()
        .flat_map(|p| p.lines.iter())
        .map(|l| PreLine {
            text: l.text.clone(),
            norm: normalize(&l.text),
            amounts: extract_amounts(&l.text),
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairOutcome {
    Correct,
    WrongAmount,
    LabelNotFound,
}

#[derive(Debug, Clone, Serialize)]
pub struct PairDetail {
    pub label: String,
    pub amount: String,
    pub outcome: PairOutcome,
    /// Index (in the flattened line list) of the best label match, if any.
    pub matched_line: Option<usize>,
    pub label_similarity: f64,
    /// Best similarity of `label + " " + amount` to any line.
    pub char_similarity: f64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct ImageMetrics {
    pub amounts_total: usize,
    pub amounts_found: usize,
    /// `None` when the label has no total.
    pub total_found: Option<bool>,
    pub total_paired_strict: Option<bool>,
    pub total_paired_next_line: Option<bool>,
    pub pairs_total: usize,
    pub pairs_correct: usize,
    pub pairs_wrong_amount: usize,
    pub pairs_label_not_found: usize,
    pub date_found: Option<bool>,
    pub char_sim_sum: f64,
    pub char_sim_count: usize,
    pub pairs: Vec<PairDetail>,
}

impl ImageMetrics {
    pub fn pair_accuracy(&self) -> Option<f64> {
        (self.pairs_total > 0).then(|| self.pairs_correct as f64 / self.pairs_total as f64)
    }
}

/// Score one labelled pair: the line that best matches the label (>= threshold) must contain the
/// amount. Among equally good lines the one containing the amount wins (duplicate rows such as
/// two `Coffee` lines).
pub fn score_pair(lines: &[PreLine], label: &str, amount: &str) -> PairDetail {
    let nl = normalize(label);
    let amt = canonical_label_amount(amount);
    let mut best: Option<(usize, f64, bool)> = None;
    let mut char_best = 0.0f64;
    let full = normalize(&format!("{label} {amount}"));
    for (i, l) in lines.iter().enumerate() {
        char_best = char_best.max(similarity(&full, &l.norm));
        let sim = leading_match(&nl, &l.norm);
        if sim < MATCH_THRESHOLD {
            continue;
        }
        let has = l.amounts.contains(&amt);
        let better = match best {
            None => true,
            Some((_, bs, bh)) => sim > bs + 1e-9 || ((sim - bs).abs() <= 1e-9 && has && !bh),
        };
        if better {
            best = Some((i, sim, has));
        }
    }
    let (outcome, matched_line, label_similarity) = match best {
        None => (PairOutcome::LabelNotFound, None, 0.0),
        Some((i, s, true)) => (PairOutcome::Correct, Some(i), s),
        Some((i, s, false)) => (PairOutcome::WrongAmount, Some(i), s),
    };
    PairDetail {
        label: label.to_string(),
        amount: amt,
        outcome,
        matched_line,
        label_similarity,
        char_similarity: char_best,
    }
}

pub fn score_image(label: &Label, lines: &[PreLine]) -> ImageMetrics {
    let mut m = ImageMetrics::default();
    let all: BTreeSet<&str> = lines
        .iter()
        .flat_map(|l| l.amounts.iter().map(String::as_str))
        .collect();

    // Amount recall over distinct labelled amounts.
    let pairs = label.pairs.clone().unwrap_or_default();
    let mut wanted: BTreeSet<String> = BTreeSet::new();
    for a in [&label.total, &label.subtotal, &label.tax]
        .into_iter()
        .flatten()
    {
        wanted.insert(canonical_label_amount(a));
    }
    for (_, a) in &pairs {
        wanted.insert(canonical_label_amount(a));
    }
    m.amounts_total = wanted.len();
    m.amounts_found = wanted.iter().filter(|a| all.contains(a.as_str())).count();

    // Total found / paired.
    if let Some(t) = &label.total {
        let t = canonical_label_amount(t);
        m.total_found = Some(all.contains(t.as_str()));
        let pair_labels: Vec<String> = pairs
            .iter()
            .filter(|(_, a)| canonical_label_amount(a) == t)
            .map(|(l, _)| normalize(l))
            .filter(|l| !l.is_empty())
            .collect();
        let is_total_line = |l: &PreLine| {
            has_total_word(&l.norm)
                || pair_labels
                    .iter()
                    .any(|pl| leading_match(pl, &l.norm) >= MATCH_THRESHOLD)
        };
        let mut strict = false;
        let mut next = false;
        for (i, l) in lines.iter().enumerate() {
            if !is_total_line(l) {
                continue;
            }
            if l.amounts.contains(&t) {
                strict = true;
                next = true;
            } else if l.amounts.is_empty() {
                if let Some(n) = lines.get(i + 1) {
                    if n.amounts.contains(&t) {
                        next = true;
                    }
                }
            }
        }
        m.total_paired_strict = Some(strict);
        m.total_paired_next_line = Some(next);
    }

    // Pairs.
    for (l, a) in &pairs {
        let d = score_pair(lines, l, a);
        match d.outcome {
            PairOutcome::Correct => m.pairs_correct += 1,
            PairOutcome::WrongAmount => m.pairs_wrong_amount += 1,
            PairOutcome::LabelNotFound => m.pairs_label_not_found += 1,
        }
        m.char_sim_sum += d.char_similarity;
        m.char_sim_count += 1;
        m.pairs.push(d);
    }
    m.pairs_total = pairs.len();

    // Date.
    if let Some(d) = &label.date {
        let nd = normalize(d);
        if !nd.is_empty() {
            let joined = lines
                .iter()
                .map(|l| l.norm.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            m.date_found = Some(joined.contains(&nd));
        }
    }
    m
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use ocr_core::{BBox, Line, Page, PageSource};

    pub fn doc(lines: &[&str]) -> OcrDocument {
        let bbox = BBox {
            x: 0,
            y: 0,
            w: 10,
            h: 10,
        };
        OcrDocument {
            engine_version: "t".into(),
            model_version: "t".into(),
            duration_ms: 0,
            plain_text: None,
            pages: vec![Page {
                index: 0,
                width: 100,
                height: 100,
                source: PageSource::Image,
                rotation_degrees: 0,
                average_confidence: None,
                dpi: None,
                lines: lines
                    .iter()
                    .enumerate()
                    .map(|(i, t)| Line {
                        index: i,
                        text: t.to_string(),
                        bbox,
                        columns: vec![],
                        min_confidence: None,
                        low_confidence_spans: vec![],
                        words: None,
                    })
                    .collect(),
            }],
        }
    }

    fn label() -> Label {
        serde_json::from_str(
            r#"{"image":"x.jpg","date":"5/26/2016","subtotal":"51.90","tax":"4.68","total":"56.58",
            "pairs":[["Coffee","3.00"],["Lunch","45.90"],["SUB TOTAL","51.90"],["TOTAL","56.58"]]}"#,
        )
        .unwrap()
    }

    #[test]
    fn perfect_read() {
        let d = doc(&[
            "1 Coffee      3.00",
            "2 Lunch       45.90",
            "SUB TOTAL:    51.90",
            "Tax 1:        4.68",
            "TOTAL:        $56.58",
            "5/26/2016 12:53:10 PM",
        ]);
        let m = score_image(&label(), &prepare_lines(&d));
        assert_eq!(m.amounts_found, m.amounts_total);
        assert_eq!(m.pairs_correct, 4);
        assert_eq!(m.total_paired_strict, Some(true));
        assert_eq!(m.date_found, Some(true));
        assert!(m.char_sim_sum / m.char_sim_count as f64 > 0.7);
    }

    #[test]
    fn misread_digits() {
        let d = doc(&[
            "1 Coffee      3.00",
            "2 Lunch       y5.90",
            "SUB TOTAL:    51.90",
            "TOTAL:        56.50",
        ]);
        let m = score_image(&label(), &prepare_lines(&d));
        assert_eq!(m.pairs_correct, 2);
        assert_eq!(m.pairs_wrong_amount, 2);
        assert_eq!(m.total_found, Some(false));
        assert_eq!(m.total_paired_strict, Some(false));
        assert_eq!(m.date_found, Some(false));
        // 45.90 and 56.58 and 4.68 missing
        assert_eq!(m.amounts_total, 5);
        assert_eq!(m.amounts_found, 2);
        // close but not exact still earns soft credit
        assert!(m.pairs[1].char_similarity > 0.7 && m.pairs[1].char_similarity < 1.0);
    }

    #[test]
    fn shifted_prices_are_wrong_amount() {
        let d = doc(&["2.49", "10.49", "SODA", "CHEESE STEAK"]);
        let l: Label = serde_json::from_str(
            r#"{"image":"x","pairs":[["SODA","2.49"],["CHEESE STEAK","10.49"]]}"#,
        )
        .unwrap();
        let m = score_image(&l, &prepare_lines(&d));
        assert_eq!(m.pairs_correct, 0);
        assert_eq!(m.pairs_wrong_amount, 2);
        assert_eq!(m.amounts_found, 2);
    }

    #[test]
    fn label_not_found() {
        let d = doc(&["HELLO WORLD 1.00"]);
        let p = score_pair(&prepare_lines(&d), "Coffee", "1.00");
        assert_eq!(p.outcome, PairOutcome::LabelNotFound);
    }

    #[test]
    fn duplicate_rows_prefer_line_with_amount() {
        let d = doc(&["Coffee 2.95", "Burger 13.95", "Coffee 3.50"]);
        let p = score_pair(&prepare_lines(&d), "Coffee", "3.50");
        assert_eq!(p.outcome, PairOutcome::Correct);
        assert_eq!(p.matched_line, Some(2));
    }

    #[test]
    fn total_next_line_variant() {
        let l: Label = serde_json::from_str(r#"{"image":"x","total":"56.58"}"#).unwrap();
        let m = score_image(&l, &prepare_lines(&doc(&["TOTAL:", "$56.58"])));
        assert_eq!(m.total_found, Some(true));
        assert_eq!(m.total_paired_strict, Some(false));
        assert_eq!(m.total_paired_next_line, Some(true));
        // a TOTAL line that has a (wrong) amount does not borrow the next line
        let m = score_image(&l, &prepare_lines(&doc(&["TOTAL: 56.50", "56.58"])));
        assert_eq!(m.total_paired_next_line, Some(false));
        // SUB TOTAL does not count as the total line
        let m = score_image(&l, &prepare_lines(&doc(&["Sub Total: 56.58"])));
        assert_eq!(m.total_found, Some(true));
        assert_eq!(m.total_paired_strict, Some(false));
    }

    #[test]
    fn missing_fields_are_skipped() {
        let l: Label = serde_json::from_str(r#"{"image":"x","total":null}"#).unwrap();
        let m = score_image(&l, &prepare_lines(&doc(&["x"])));
        assert_eq!(m.total_found, None);
        assert_eq!(m.pairs_total, 0);
        assert_eq!(m.pair_accuracy(), None);
    }
}
