//! Layout reconstruction: words -> lines -> columns. Generic; shared by every input path.

use crate::document::{BBox, Column, Line, Span, WordOut};

/// A recognized word with its box in page pixel coordinates.
#[derive(Debug, Clone)]
pub struct Word {
    pub text: String,
    pub bbox: BBox,
    /// `None` when the recognizer does not report confidence.
    pub confidence: Option<f32>,
    /// `(angle, weight)`: baseline angle in degrees (text running down to the right is positive,
    /// image coordinates) of the recogniser's own text line containing this word, weighted by that
    /// line's character count. `None` when unknown (e.g. PDF text layer).
    pub angle_hint: Option<(f32, f32)>,
}

#[derive(Debug, Clone)]
pub struct LayoutParams {
    /// Vertical-centre tolerance as a fraction of the median word height (plan: ~0.5).
    pub line_tolerance: f32,
    /// A horizontal gap larger than `column_gap * median word height` starts a new column.
    pub column_gap: f32,
    pub min_confidence: f32,
    pub include_words: bool,
    /// Group words along the dominant text baseline angle (from `Word::angle_hint`) instead of
    /// horizontal bands. Needed for tilted photos.
    pub slope_aware: bool,
}

impl Default for LayoutParams {
    fn default() -> Self {
        Self {
            line_tolerance: 0.5,
            column_gap: 2.0,
            min_confidence: 0.80,
            include_words: false,
            slope_aware: false,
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

/// Local baseline angle for each word (degrees). Hints from the recogniser's text lines are
/// combined with a triangular kernel over vertical distance (`window` pixels), so perspective or
/// curled paper, where the angle changes down the page, is followed. Words with no hint in range
/// get the global weighted median; all zero when there are no hints at all.
pub fn local_angles(words: &[Word], window: f32) -> Vec<f32> {
    let hints: Vec<(f32, f32, f32)> = words
        .iter()
        .filter_map(|w| w.angle_hint.map(|(a, wt)| (y_mid(&w.bbox), a, wt)))
        .collect();
    let wmedian = |mut v: Vec<(f32, f32)>| -> Option<f32> {
        if v.is_empty() {
            return None;
        }
        v.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let total: f32 = v.iter().map(|x| x.1).sum();
        let mut acc = 0.0;
        for (a, wgt) in &v {
            acc += wgt;
            if acc >= total / 2.0 {
                return Some(*a);
            }
        }
        None
    };
    let global = wmedian(hints.iter().map(|h| (h.1, h.2)).collect()).unwrap_or(0.0);
    words
        .iter()
        .map(|w| {
            let y = y_mid(&w.bbox);
            let near: Vec<(f32, f32)> = hints
                .iter()
                .filter_map(|&(hy, a, wt)| {
                    let k = 1.0 - (hy - y).abs() / window;
                    (k > 0.0).then_some((a, wt * k))
                })
                .collect();
            wmedian(near).unwrap_or(global)
        })
        .collect()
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

    // Baseline angle per word: words are projected onto the axis perpendicular to the local text
    // direction, so tilted lines become horizontal bands again.
    let angles = if params.slope_aware {
        local_angles(&words, med_h * 12.0)
    } else {
        vec![0.0; words.len()]
    };
    let x_ref = median(
        words
            .iter()
            .map(|w| w.bbox.x as f32 + w.bbox.w as f32 / 2.0)
            .collect(),
    );
    // (along-baseline position, perpendicular position, effective height) per word.
    let proj: Vec<(f32, f32, f32)> = words
        .iter()
        .zip(&angles)
        .map(|(w, &a)| {
            let (cx, cy) = (
                w.bbox.x as f32 + w.bbox.w as f32 / 2.0,
                w.bbox.y as f32 + w.bbox.h as f32 / 2.0,
            );
            let (sin, cos) = a.to_radians().sin_cos();
            // A tilted word's axis-aligned box is taller than the word by about width * |sin|.
            let h = (w.bbox.h as f32 - w.bbox.w as f32 * sin.abs()).max(w.bbox.h as f32 * 0.4);
            (cx, cy - (cx - x_ref) * sin / cos, h)
        })
        .collect();

    // Greedy grouping by perpendicular position, top to bottom.
    let mut order: Vec<usize> = (0..words.len()).collect();
    order.sort_by(|&a, &b| {
        proj[a]
            .1
            .partial_cmp(&proj[b].1)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    struct Group {
        members: Vec<usize>,
        mean_v: f32,
        max_h: f32,
    }
    let mut groups: Vec<Group> = Vec::new();
    for i in order {
        let (_, v, h) = proj[i];
        match groups.last_mut() {
            Some(g) if (v - g.mean_v).abs() <= tol => {
                g.members.push(i);
                let n = g.members.len() as f32;
                g.mean_v += (v - g.mean_v) / n;
                g.max_h = g.max_h.max(h);
            }
            _ => groups.push(Group {
                members: vec![i],
                mean_v: v,
                max_h: h,
            }),
        }
    }

    let mut lines = Vec::with_capacity(groups.len());
    for (k, g) in groups.into_iter().enumerate() {
        let mut members: Vec<usize> = g.members;
        members.sort_by(|&a, &b| {
            proj[a]
                .0
                .partial_cmp(&proj[b].0)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let members: Vec<&Word> = members.iter().map(|&i| &words[i]).collect();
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
            angle_hint: None,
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

    fn wa(text: &str, x: i32, y: i32, wd: i32, h: i32, hint: Option<(f32, f32)>) -> Word {
        Word {
            text: text.into(),
            bbox: BBox { x, y, w: wd, h },
            confidence: None,
            angle_hint: hint,
        }
    }

    /// Two rows of text tilted 5 degrees (down to the right), label at the left and price at the
    /// right 500 px away: the price sits 44 px lower than its label, i.e. level with the next row.
    fn tilted_rows(hint: Option<(f32, f32)>) -> Vec<Word> {
        let slope = 5f32.to_radians().tan();
        let mut v = Vec::new();
        for (row, (label, price)) in [("SODA", "2.49"), ("CHIPS", "1.99")].iter().enumerate() {
            let y0 = 100 + row as i32 * 40;
            v.push(wa(label, 20, y0, 60, 20, hint));
            v.push(wa(price, 520, y0 + (500.0 * slope) as i32, 60, 20, hint));
        }
        v
    }

    #[test]
    fn horizontal_bands_misgroup_tilted_rows() {
        let lines = reconstruct_lines(tilted_rows(Some((5.0, 20.0))), &LayoutParams::default(), 0);
        // Without slope awareness the price lands on the wrong row: not "SODA 2.49".
        assert!(!lines
            .iter()
            .any(|l| l.text.contains("SODA") && l.text.contains("2.49")));
    }

    #[test]
    fn slope_aware_grouping_pairs_prices_on_tilted_rows() {
        let params = LayoutParams {
            slope_aware: true,
            ..Default::default()
        };
        let lines = reconstruct_lines(tilted_rows(Some((5.0, 20.0))), &params, 0);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].text.starts_with("SODA") && lines[0].text.ends_with("2.49"));
        assert!(lines[1].text.starts_with("CHIPS") && lines[1].text.ends_with("1.99"));
    }

    #[test]
    fn slope_aware_without_hints_behaves_like_horizontal() {
        let params = LayoutParams {
            slope_aware: true,
            ..Default::default()
        };
        let a = reconstruct_lines(tilted_rows(None), &params, 0);
        let b = reconstruct_lines(tilted_rows(None), &LayoutParams::default(), 0);
        let texts = |l: &[Line]| l.iter().map(|x| x.text.clone()).collect::<Vec<_>>();
        assert_eq!(texts(&a), texts(&b));
    }

    #[test]
    fn local_angles_follow_the_page_and_fall_back_to_global() {
        // Top of the page tilted -2, bottom level; a far word without a nearby hint gets the
        // global weighted median.
        let words = vec![
            wa("a", 0, 0, 10, 10, Some((-2.0, 10.0))),
            wa("b", 0, 20, 10, 10, Some((-2.0, 10.0))),
            wa("c", 0, 1000, 10, 10, Some((0.0, 4.0))),
            wa("d", 0, 2000, 10, 10, None),
        ];
        let a = local_angles(&words, 100.0);
        assert!((a[0] + 2.0).abs() < 1e-3 && (a[1] + 2.0).abs() < 1e-3);
        assert!(a[2].abs() < 1e-3);
        assert!((a[3] + 2.0).abs() < 1e-3);
        assert!(local_angles(&[wa("x", 0, 0, 5, 5, None)], 100.0)[0] == 0.0);
    }
}
