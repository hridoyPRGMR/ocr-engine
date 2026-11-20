//! Layout reconstruction: words -> lines -> columns. Generic; shared by every input path.

use crate::document::{BBox, Column, Line, Span, WordOut};

/// A recognized word with its box in page pixel coordinates.
#[derive(Debug, Clone)]
pub struct Word {
    pub text: String,
    pub bbox: BBox,
    /// `None` when the recognizer does not report confidence.
    pub confidence: Option<f32>,
}

#[derive(Debug, Clone)]
pub struct LayoutParams {
    /// Vertical-centre tolerance as a fraction of the median word height (plan: ~0.5).
    pub line_tolerance: f32,
    /// A horizontal gap larger than `column_gap * median word height` starts a new column.
    pub column_gap: f32,
    pub min_confidence: f32,
    pub include_words: bool,
}

impl Default for LayoutParams {
    fn default() -> Self {
        Self {
            line_tolerance: 0.5,
            column_gap: 2.0,
            min_confidence: 0.80,
            include_words: false,
        }
    }
}

fn median(mut v: Vec<f32>) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

fn y_mid(b: &BBox) -> f32 {
    b.y as f32 + b.h as f32 / 2.0
}

/// Group words into lines in reading order. `first_index` numbers lines across the document.
pub fn reconstruct_lines(words: Vec<Word>, params: &LayoutParams, first_index: usize) -> Vec<Line> {
    let words: Vec<Word> = words
        .into_iter()
        .filter(|w| !w.text.trim().is_empty() && w.bbox.w > 0 && w.bbox.h > 0)
        .collect();
    if words.is_empty() {
        return Vec::new();
    }
    let med_h = median(words.iter().map(|w| w.bbox.h as f32).collect());
    let tol = (med_h * params.line_tolerance).max(1.0);

    // Greedy grouping by vertical centre, top to bottom.
    let mut order: Vec<usize> = (0..words.len()).collect();
    order.sort_by(|&a, &b| {
        y_mid(&words[a].bbox)
            .partial_cmp(&y_mid(&words[b].bbox))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    struct Group {
        members: Vec<usize>,
        mean_y: f32,
    }
    let mut groups: Vec<Group> = Vec::new();
    for i in order {
        let y = y_mid(&words[i].bbox);
        match groups.last_mut() {
            Some(g) if (y - g.mean_y).abs() <= tol => {
                g.members.push(i);
                let n = g.members.len() as f32;
                g.mean_y += (y - g.mean_y) / n;
            }
            _ => groups.push(Group {
                members: vec![i],
                mean_y: y,
            }),
        }
    }

    let mut lines = Vec::with_capacity(groups.len());
    for (k, g) in groups.into_iter().enumerate() {
        let mut members: Vec<&Word> = g.members.iter().map(|&i| &words[i]).collect();
        members.sort_by_key(|w| w.bbox.x);
        lines.push(build_line(first_index + k, &members, med_h, params));
    }
    lines
}

fn build_line(index: usize, members: &[&Word], med_h: f32, params: &LayoutParams) -> Line {
    let gap_limit = med_h * params.column_gap;

    // Split into columns on large horizontal gaps.
    let mut cols: Vec<Vec<&Word>> = vec![vec![members[0]]];
    for pair in members.windows(2) {
        let gap = (pair[1].bbox.x - pair[0].bbox.right()) as f32;
        if gap > gap_limit {
            cols.push(vec![pair[1]]);
        } else {
            cols.last_mut().unwrap().push(pair[1]);
        }
    }

    let columns: Vec<Column> = cols
        .iter()
        .map(|c| Column {
            text: join_words(c),
            bbox: union_all(c),
        })
        .collect();

    // Line text: columns separated by padding proportional to the gap, to keep alignment readable.
    let chars: usize = members.iter().map(|w| w.text.chars().count()).sum();
    let width: i32 = members.iter().map(|w| w.bbox.w).sum();
    let char_w = if chars > 0 {
        (width as f32 / chars as f32).max(1.0)
    } else {
        1.0
    };
    let mut text = String::new();
    for (i, col) in columns.iter().enumerate() {
        if i > 0 {
            let gap = (col.bbox.x - columns[i - 1].bbox.right()).max(0) as f32;
            let pad = ((gap / char_w).round() as usize).clamp(2, 60);
            text.extend(std::iter::repeat_n(' ', pad));
        }
        text.push_str(&col.text);
    }

    let confs: Vec<f32> = members.iter().filter_map(|w| w.confidence).collect();
    let min_confidence = confs.iter().copied().reduce(f32::min);
    let low_confidence_spans = members
        .iter()
        .filter_map(|w| match w.confidence {
            Some(c) if c < params.min_confidence => Some(Span {
                text: w.text.clone(),
                confidence: c,
            }),
            _ => None,
        })
        .collect();

    let words = params.include_words.then(|| {
        members
            .iter()
            .map(|w| WordOut {
                text: w.text.clone(),
                bbox: w.bbox,
                confidence: w.confidence,
            })
            .collect()
    });

    Line {
        index,
        text,
        bbox: union_all(members),
        columns,
        min_confidence,
        low_confidence_spans,
        words,
    }
}

fn join_words(ws: &[&Word]) -> String {
    ws.iter()
        .map(|w| w.text.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

fn union_all(ws: &[&Word]) -> BBox {
    ws.iter()
        .skip(1)
        .fold(ws[0].bbox, |acc, w| acc.union(&w.bbox))
}

/// Mean of all known word confidences, or `None` if none are known.
pub fn average_confidence(words: &[Word]) -> Option<f32> {
    let confs: Vec<f32> = words.iter().filter_map(|w| w.confidence).collect();
    (!confs.is_empty()).then(|| confs.iter().sum::<f32>() / confs.len() as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(text: &str, x: i32, y: i32, wd: i32, h: i32, conf: Option<f32>) -> Word {
        Word {
            text: text.into(),
            bbox: BBox { x, y, w: wd, h },
            confidence: conf,
        }
    }

    #[test]
    fn groups_words_into_lines_sorted_left_to_right() {
        // Given in scrambled order; second line is slightly jittered vertically.
        let words = vec![
            w("world", 100, 12, 60, 20, None),
            w("second", 10, 62, 70, 20, None),
            w("Hello", 10, 10, 60, 20, None),
            w("line", 90, 58, 40, 20, None),
        ];
        let lines = reconstruct_lines(words, &LayoutParams::default(), 0);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "Hello world");
        assert_eq!(lines[1].text, "second line");
        assert_eq!(lines[0].index, 0);
        assert_eq!(lines[1].index, 1);
        assert_eq!(
            lines[0].bbox,
            BBox {
                x: 10,
                y: 10,
                w: 150,
                h: 22
            }
        );
    }

    #[test]
    fn tolerance_is_half_median_height() {
        // Median height 20 -> tolerance 10. Offset 9 merges, offset 12 splits.
        let merged = reconstruct_lines(
            vec![w("a", 0, 0, 10, 20, None), w("b", 20, 9, 10, 20, None)],
            &LayoutParams::default(),
            0,
        );
        assert_eq!(merged.len(), 1);
        let split = reconstruct_lines(
            vec![w("a", 0, 0, 10, 20, None), w("b", 20, 12, 10, 20, None)],
            &LayoutParams::default(),
            0,
        );
        assert_eq!(split.len(), 2);
    }

    #[test]
    fn splits_columns_on_large_gaps_and_pads_text() {
        let words = vec![
            w("MILK", 40, 610, 50, 22, None),
            w("1L", 96, 610, 24, 22, None),
            w("120.00", 480, 610, 80, 22, None),
        ];
        let lines = reconstruct_lines(words, &LayoutParams::default(), 7);
        assert_eq!(lines.len(), 1);
        let l = &lines[0];
        assert_eq!(l.index, 7);
        assert_eq!(l.columns.len(), 2);
        assert_eq!(l.columns[0].text, "MILK 1L");
        assert_eq!(l.columns[1].text, "120.00");
        assert_eq!(
            l.columns[0].bbox,
            BBox {
                x: 40,
                y: 610,
                w: 80,
                h: 22
            }
        );
        assert!(l.text.starts_with("MILK 1L  "));
        assert!(l.text.ends_with("120.00"));
        assert!(l.text.len() > "MILK 1L 120.00".len() + 3);
    }

    #[test]
    fn small_gaps_stay_in_one_column() {
        let words = vec![w("a", 0, 0, 10, 20, None), w("b", 25, 0, 10, 20, None)];
        let lines = reconstruct_lines(words, &LayoutParams::default(), 0);
        assert_eq!(lines[0].columns.len(), 1);
        assert_eq!(lines[0].text, "a b");
    }

    #[test]
    fn confidence_and_low_confidence_spans() {
        let words = vec![
            w("MILK", 0, 0, 50, 20, Some(0.95)),
            w("120.00", 300, 0, 80, 20, Some(0.71)),
        ];
        let lines = reconstruct_lines(
            words,
            &LayoutParams {
                min_confidence: 0.8,
                include_words: true,
                ..Default::default()
            },
            0,
        );
        let l = &lines[0];
        assert_eq!(l.min_confidence, Some(0.71));
        assert_eq!(l.low_confidence_spans.len(), 1);
        assert_eq!(l.low_confidence_spans[0].text, "120.00");
        assert_eq!(l.words.as_ref().unwrap().len(), 2);
        let avg = average_confidence(&[
            w("a", 0, 0, 1, 1, Some(0.95)),
            w("b", 0, 0, 1, 1, Some(0.71)),
            w("c", 0, 0, 1, 1, None),
        ])
        .unwrap();
        assert!((avg - 0.83).abs() < 1e-4);
    }

    #[test]
    fn unknown_confidence_stays_null() {
        let lines = reconstruct_lines(
            vec![w("a", 0, 0, 10, 20, None)],
            &LayoutParams::default(),
            0,
        );
        assert_eq!(lines[0].min_confidence, None);
        assert!(lines[0].low_confidence_spans.is_empty());
        assert!(lines[0].words.is_none());
    }

    #[test]
    fn empty_and_blank_words_are_dropped() {
        assert!(reconstruct_lines(vec![], &LayoutParams::default(), 0).is_empty());
        let l = reconstruct_lines(
            vec![w("  ", 0, 0, 10, 20, None)],
            &LayoutParams::default(),
            0,
        );
        assert!(l.is_empty());
    }
}
