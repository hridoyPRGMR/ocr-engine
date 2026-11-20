# OCR accuracy evaluation (`ocr-eval`)

`crates/ocr-eval` runs the engine (`ocr-core`) over labelled images and reports repeatable accuracy
numbers, so a change to preprocessing or line reconstruction can be judged as better or worse. The
engine stays generic: all receipt-specific knowledge (amounts, TOTAL, pairs) lives in the labels and
this tool.

**The images are not in this repository** (licence unknown, never copy them in). Point `--images` at a
local directory, e.g. `/home/shaon/Downloads/large-receipt-image-dataset-SRD/`. Only labels
(`eval/labels/*.jsonl`) are versioned. `eval/labels/sample.jsonl` is a 3-image hand-written set.

## Run

```sh
./scripts/download-models.sh
cargo build --release -p ocr-eval        # always release: debug OCR is extremely slow
./target/release/ocr-eval --labels eval/labels/srd.jsonl --images <dir> \
  [--profile receipt] [--profiles document,receipt,photo] [--only-usable] [--limit N] \
  [--filter-quality tilted] [--jobs N] [--out results.json] [--baseline previous.json]
```

Models are loaded once; `--jobs` (default 2) images run concurrently, so per-image latency includes
contention. `--profiles` overrides `--profile`. Images that fail to read/decode are recorded with an
error and scored as "nothing found". `--baseline` prints metric deltas and the images whose pair
accuracy improved or regressed. `--out` writes the full JSON, including every OCR line per image and
per-pair details (matched line, outcome, similarity) for inspecting failures.

## Label format (JSONL, one object per line)

```json
{"image":"1000-receipt.jpg","quality":["clear"],"usable":true,"merchant":"GREEN FIELD","date":"5/26/2016","subtotal":"51.90","tax":"4.68","total":"56.58","items":[{"name":"Coffee","qty":1,"price":"3.00"}],"pairs":[["Coffee","3.00"],["SUB TOTAL","51.90"],["TOTAL","56.58"]],"notes":""}
```

Everything except `image` may be null or missing (unknown fields such as `merchant`, `items`, `notes`
are ignored by the scorer). `pairs` = (left label text, right amount) sitting on the same visual row.
Amounts have no currency symbol or thousands separator. `quality` is a list of tags used for the
per-tag breakdown (no tags -> `untagged`). `usable: false` labels are skipped with `--only-usable`.

## Normalisation and amounts

Text is uppercased, whitespace collapsed, `$` removed, numbers canonicalised, and punctuation noise
(`. , : ; | ! _ ' " * ~ ( ) [ ] { } < > = -`) stripped at token edges. Amounts are numeric tokens of an
OCR line: `56.58`, `$56.58`, `1,234.56`, `1,234`, and `56,58` (decimal comma only with exactly two
decimals). They are compared as exact strings, so `56.5`, `56.50` vs `56.58` and `y5.90` do not match.

## Metrics

Aggregates are micro-averages (summed counts) over images, except where noted; each is reported
overall, per quality tag (an image counts in every tag it has) and per profile.

| Column | Meaning |
| :-- | :-- |
| `amtRec` | Amount recall: distinct labelled amounts (total, subtotal, tax, each pair amount) that appear anywhere in the OCR output as a numeric token |
| `totFnd` | Images whose labelled `total` appears anywhere (images without a total are excluded) |
| `totPair` | Total paired, strict: the total appears on the same line as a word fuzzy-matching `TOTAL` (similarity >= 0.7; not part of `SUB TOTAL` / `TOTAL TAX`) or matching the label of a pair with the total's amount |
| `totNext` | Same, but also accepts the amount on the next line when the TOTAL line has no numeric token |
| `pair OK` | Pair accuracy (key layout metric): for each pair, the OCR line whose leading text best matches the label (normalised Levenshtein similarity >= 0.7 against a window of the line start, skipping a leading quantity) contains the exact amount. Ties between equally good lines (duplicate rows) go to the line holding the amount |
| `pair wrong` | Label line found, but the amount is not on it (e.g. prices shifted one row) |
| `pair miss` | No line matches the label at >= 0.7 (`pair OK + wrong + miss = 100%`) |
| `date` | The label date appears (normalised) in the joined OCR text |
| `charSim` | Mean over pairs of the best similarity of `label + " " + amount` against any whole OCR line: a soft "close but not exact" score |
| `pairMacro` | Mean of per-image pair accuracy (every image weighs the same, unlike `pair OK`) |
| latency | Mean / p50 / p95 wall-clock ms of `Engine::process` per image |

Sanity expectations on the sample set: `1050-receipt.jpg` (tilted, prices shifted a row) scores about
20% pair OK with most pairs "wrong"; `1000-receipt.jpg` reads `45.90` as `y5.90` and `56.58` as
`56.50`, so the `Lunch` and `TOTAL` pairs are "wrong" and `totFnd` is a miss.
