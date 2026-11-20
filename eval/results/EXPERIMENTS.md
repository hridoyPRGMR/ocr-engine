# Accuracy experiments (SRD receipts)

Split: **tune** = 35 images 1000-1136 (`eval/labels/srd-tune.jsonl`), **holdout** = 15 images 1140-1196
(`eval/labels/srd-holdout.jsonl`). All tuning used the tune set only; holdout was run twice (start, end).
`--jobs 2`. Latency on this shared machine varies by +-15% between identical runs, so treat it as
indicative. Numbers: pair OK / pairMacro (percent) unless stated.

Baseline (commit 31b48d9), tune: receipt 61.3 / 61.2 (tilted 52.1, low_res 45.2); photo 65.4 / 66.3
(tilted 55.6, low_res 52.4); document 63.0 / 63.3.

| # | Change (one at a time, cumulative if kept) | Result on tune | Latency | Decision |
| :-- | :-- | :-- | :-- | :-- |
| E1 | `slope_aware` layout, ONE global baseline angle (weighted median of ocrs line angles from `rotated_rect`) | receipt 61.3 -> 66.4 (pairMacro 66.2), photo 65.4 -> 68.8 (69.7); tilted receipt 52.1 -> 64.1 | none | superseded by E2 |
| E2 | Angle hints from least-squares fit of character centres per ocrs line (the `rotated_rect` angle is 0 for most short lines), and a **local** angle per word (triangular kernel over vertical distance, 12 median heights) so perspective/curl is followed; projection `v = cy - (cx - x_ref) * tan(angle)` | receipt 70.2 / 68.9, photo 75.0 / 74.4 (vs baseline +9.6 / +8.1); tilted photo 55.6 -> 71.8; images better 6, worse 1 (1108); totPair +5.9 pts | +-0 | **kept** (`slope_aware`) |
| E3a | `mixed_heights`: tolerance scales with the taller of word/group height | photo 75.0 -> 74.0, pairMacro 74.4 -> 73.5, miss +2 pts | +3% | **reverted** (code removed) |
| E3b | Upscale small images: `upscale_min_short_side=600`, factor <= 3 (low_res images are 250-400 px) | pair OK 75.0 -> 75.0, pairMacro 74.4 -> 75.1, totFnd 82.4 -> 85.3, date 87.9 -> 90.9; low_res pair OK 52.4 -> 59.5, pairMacro 48.2 -> 58.1 | +0 (only tiny images get bigger) | **kept** (min factor 1.25 added) |
| E3c | same with `upscale_min_short_side=900` (also upscales the 750x1000 photos) | pair OK 72.3, low_res 42.9, amtRec -3 pts | +8% | **reverted**: ocrs' detector has a fixed ~800x600 input, larger images are shrunk again |
| E4a | deskew off (slope aware + upscale) | identical pair OK 76.0 / 76.1 | slightly different | kept deskew on (no gain from removing) |
| E4b | `line_tolerance` 0.4 / 0.65 (default 0.5) | 75.0 / 75.0 and 76.0 -> 75.7 | -- | kept 0.5; knob exposed per profile |
| E5 | `crop_to_text`: detection-only first pass, crop (robust 2-98 percentile extent + 4% pad) and re-recognise, optionally upscale crop to 800/1000 px | crop only: 76.0 -> 77.1 pair OK, amtRec +1.9, but totFnd -2.9; with upscale to 800/1000: 76.0 / 76.0 | one extra detection pass on every image (roughly +20-30%) | **reverted** (gain within noise, not worth the CPU) |
| E6 | receipt profile variants: contrast_clip 0.02 -> 0.01; column_gap 1.5 -> 2.0; deskew 8 -> 15 deg | clip 0.01: 71.9 -> 76.0 pair OK (pairMacro 71.1 -> 76.1); the other two: no change | none | **kept** contrast_clip 0.01 for receipt |
| E7 | contrast_clip 0.005 / 0.0025 / contrast off (receipt) | 73.3 / 73.6 / 75.3 (totFnd 76.5 without contrast) | none | kept 0.01 |

Final embedded profiles (`config/profiles.toml`): receipt and photo get `slope_aware = true`,
`upscale_min_short_side = 600`, `upscale_max_factor = 3.0`; receipt also `contrast_clip = 0.01`.
`document` is unchanged and its numbers are bit-identical to the baseline (tune and holdout).

## Final (embedded profiles; `after-tuning-{tune,holdout}.json`)

| set | profile | pair OK | pairMacro | totFnd | totPair | amtRec | date | latency mean / p95 (ms) |
| :-- | :-- | :-- | :-- | :-- | :-- | :-- | :-- | :-- |
| tune | receipt before | 61.3 | 61.2 | 82.4 | 73.5 | 78.1 | 78.8 | 2898 / 5093 |
| tune | receipt after | 76.0 | 76.1 | 88.2 | 85.3 | 81.9 | 90.9 | 2818 / 6010 |
| tune | photo before | 65.4 | 66.3 | 82.4 | 76.5 | 81.2 | 87.9 | 2789 / 3988 |
| tune | photo after | 76.0 | 76.1 | 88.2 | 85.3 | 81.9 | 90.9 | 2910 / 5323 |
| holdout | receipt before | 58.3 | 49.6 | 92.3 | 84.6 | 71.3 | 61.5 | 2598 / 4772 |
| holdout | receipt after | 68.5 | 70.0 | 84.6 | 84.6 | 80.9 | 61.5 | 2866 / 5028 |
| holdout | photo before | 54.6 | 51.5 | 84.6 | 84.6 | 68.1 | 61.5 | 2438 / 5312 |
| holdout | photo after | 64.8 | 66.7 | 76.9 | 76.9 | 78.7 | 61.5 | 2724 / 5852 |

Per-tag pair OK: tune receipt tilted 52.1 -> 71.8, low_res 45.2 -> 59.5; holdout receipt tilted 29.0 -> 54.8,
low_res 43.9 -> 57.9.
