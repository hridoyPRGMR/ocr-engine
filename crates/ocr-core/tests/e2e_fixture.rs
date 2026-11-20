//! End-to-end test on the fixture image. Needs the models and a release build (debug ocrs is
//! extremely slow), so it only runs with `OCR_E2E=1`:
//!   scripts/download-models.sh && OCR_E2E=1 cargo test --release -p ocr-core --test e2e_fixture
use std::path::PathBuf;

use ocr_core::{Engine, EngineConfig, Limits, OcrOptions};

#[test]
fn fixture_text_is_recognized() {
    if std::env::var("OCR_E2E").is_err() {
        eprintln!("skipped (set OCR_E2E=1)");
        return;
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let engine = Engine::new(EngineConfig {
        detection_model: root.join("models/text-detection.onnx"),
        recognition_model: root.join("models/text-recognition.onnx"),
        profiles_path: None,
        limits: Limits::default(),
        pdf: Default::default(),
    })
    .expect("models (run scripts/download-models.sh)");
    let data = std::fs::read(root.join("tests/fixtures/sample-report.png")).unwrap();
    let doc = engine
        .process(
            &data,
            &OcrOptions {
                include_plain_text: true,
                ..Default::default()
            },
        )
        .unwrap();
    let text = doc.plain_text.unwrap();
    for needle in ["Quarterly Inventory Report", "Desk lamp", "39.99", "12.50"] {
        assert!(text.contains(needle), "missing {needle:?} in:\n{text}");
    }
    let row = doc.pages[0]
        .lines
        .iter()
        .find(|l| l.text.contains("Desk lamp"))
        .unwrap();
    assert_eq!(
        row.columns.len(),
        2,
        "name and amount should be separate columns"
    );
}
