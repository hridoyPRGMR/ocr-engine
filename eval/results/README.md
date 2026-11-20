# eval/results

Result files (`*.json`) are git-ignored; only this README is committed. They contain the OCR text
of third-party images, so do not publish them.

Regenerate the baseline (needs the models and the SRD images, which are not in the repo):

```sh
cargo build --release -p ocr-eval
./target/release/ocr-eval \
  --labels eval/labels/srd.jsonl \
  --images /home/shaon/Downloads/large-receipt-image-dataset-SRD \
  --profiles document,receipt,photo \
  --jobs 2 --out eval/results/baseline.json
```

Compare a change against it:

```sh
./target/release/ocr-eval --labels eval/labels/srd.jsonl --images <dir> \
  --profiles document,receipt,photo --baseline eval/results/baseline.json --out eval/results/current.json
```

Latency numbers depend on the machine and `--jobs`; compare accuracy metrics, not latency, across
machines.
