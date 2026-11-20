//! End-to-end PDF tests. Need the models and libpdfium (scripts/download-models.sh,
//! scripts/download-pdfium.sh) and a release build, so they only run with `OCR_E2E=1`:
//!   OCR_E2E=1 cargo test --release -p ocr-core --test e2e_pdf
//! All fixtures are generated in code (tests/support/pdf_fixtures.rs).
#[path = "support/pdf_fixtures.rs"]
mod pdf_fixtures;

use std::path::PathBuf;
use std::sync::OnceLock;

use ocr_core::{
    Engine, EngineConfig, ErrorCode, Limits, OcrDocument, OcrOptions, PageSelection, PageSource,
    PdfConfig, PdfMode,
};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn engine() -> Option<&'static Engine> {
    if std::env::var("OCR_E2E").is_err() {
        eprintln!("skipped (set OCR_E2E=1)");
        return None;
    }
    static E: OnceLock<Engine> = OnceLock::new();
    Some(E.get_or_init(|| {
        let e = Engine::new(EngineConfig {
            detection_model: root().join("models/text-detection.onnx"),
            recognition_model: root().join("models/text-recognition.onnx"),
            profiles_path: None,
            limits: Limits::default(),
            pdf: PdfConfig {
                pdfium_path: Some(root().join("vendor/pdfium")),
                render_dpi: 200.0,
            },
        })
        .expect("models (run scripts/download-models.sh)");
        assert!(
            e.pdf_supported(),
            "libpdfium missing (run scripts/download-pdfium.sh)"
        );
        e
    }))
}

fn run(pdf: &[u8], mode: PdfMode, pages: Option<&str>) -> ocr_core::Result<OcrDocument> {
    engine().unwrap().process(
        pdf,
        &OcrOptions {
            include_plain_text: true,
            pdf_mode: mode,
            pages: pages.map(|p| PageSelection::parse(p).unwrap()),
            ..Default::default()
        },
    )
}

fn assert_has(text: &str, needles: &[&str]) {
    for n in needles {
        assert!(text.contains(n), "missing {n:?} in:\n{text}");
    }
}

fn unique_contiguous_indexes(doc: &OcrDocument) {
    let idx: Vec<usize> = doc
        .pages
        .iter()
        .flat_map(|p| p.lines.iter().map(|l| l.index))
        .collect();
    assert_eq!(
        idx,
        (0..idx.len()).collect::<Vec<_>>(),
        "line indexes must be unique and ascending"
    );
}

#[test]
fn digital_pdf_uses_text_layer() {
    if engine().is_none() {
        return;
    }
    let doc = run(&pdf_fixtures::digital(), PdfMode::Auto, None).unwrap();
    assert_eq!(doc.pages.len(), 1);
    let p = &doc.pages[0];
    assert_eq!(p.source, PageSource::PdfText);
    assert_eq!((p.width, p.height), (1700, 2200)); // Letter at 200 DPI
    assert_eq!(p.dpi, Some(200.0));
    assert_eq!(p.average_confidence, Some(1.0));
    assert_has(
        doc.plain_text.as_deref().unwrap(),
        &["Quarterly Inventory Report", "Desk lamp", "39.99", "12.50"],
    );
    let row = p
        .lines
        .iter()
        .find(|l| l.text.contains("Desk lamp"))
        .unwrap();
    assert_eq!(row.columns.len(), 2, "name and amount are separate columns");
    assert_eq!(row.min_confidence, Some(1.0));
    // Title: x = 72pt -> 200px; origin top-left (title is near the top, y = 792-720-20pt).
    let title = &p.lines[0];
    assert!((title.bbox.x - 200).abs() <= 3, "{:?}", title.bbox);
    assert!(title.bbox.y > 100 && title.bbox.y < 220, "{:?}", title.bbox);
    unique_contiguous_indexes(&doc);
}

#[test]
fn scanned_pdf_is_ocrd() {
    if engine().is_none() {
        return;
    }
    let doc = run(&pdf_fixtures::scanned(), PdfMode::Auto, None).unwrap();
    assert_eq!(doc.pages.len(), 1);
    assert_eq!(doc.pages[0].source, PageSource::PdfOcr);
    assert_has(
        doc.plain_text.as_deref().unwrap(),
        &["Quarterly Inventory Report", "39.99", "12.50"],
    );
    unique_contiguous_indexes(&doc);
}

#[test]
fn mixed_pdf_decides_per_page() {
    if engine().is_none() {
        return;
    }
    let doc = run(&pdf_fixtures::mixed(), PdfMode::Auto, None).unwrap();
    let src: Vec<_> = doc.pages.iter().map(|p| (p.index, p.source)).collect();
    assert_eq!(src, vec![(0, PageSource::PdfText), (1, PageSource::PdfOcr)]);
    assert!(doc.pages.iter().all(|p| p
        .lines
        .iter()
        .any(|l| l.text.contains("Quarterly Inventory Report"))));
    assert!(doc.pages[0]
        .lines
        .iter()
        .any(|l| l.text.contains("extracted without OCR")));
    assert!(doc.pages[1]
        .lines
        .iter()
        .any(|l| l.text.contains("2024-03-15")));
    unique_contiguous_indexes(&doc);
    assert!(
        doc.plain_text.unwrap().contains("\n\n"),
        "pages are separated by a blank line"
    );
}

#[test]
fn pdf_modes() {
    if engine().is_none() {
        return;
    }
    // text-only: the scanned page has no text layer -> no lines, but still a page.
    let doc = run(&pdf_fixtures::mixed(), PdfMode::TextOnly, None).unwrap();
    assert_eq!(doc.pages[0].source, PageSource::PdfText);
    assert!(!doc.pages[0].lines.is_empty());
    assert_eq!(doc.pages[1].source, PageSource::PdfText);
    assert!(doc.pages[1].lines.is_empty());
    // ocr-only: even the digital page is rasterized.
    let doc = run(&pdf_fixtures::mixed(), PdfMode::OcrOnly, None).unwrap();
    assert!(doc.pages.iter().all(|p| p.source == PageSource::PdfOcr));
    assert_has(
        &doc.pages[0]
            .lines
            .iter()
            .map(|l| l.text.clone())
            .collect::<Vec<_>>()
            .join("\n"),
        &["Desk lamp", "39.99"],
    );
    unique_contiguous_indexes(&doc);
}

#[test]
fn pages_option() {
    if engine().is_none() {
        return;
    }
    let long = pdf_fixtures::many_pages(25);
    let doc = run(&long, PdfMode::Auto, Some("2,24-25")).unwrap();
    let idx: Vec<_> = doc.pages.iter().map(|p| p.index).collect();
    assert_eq!(idx, vec![1, 23, 24]);
    assert_has(
        doc.plain_text.as_deref().unwrap(),
        &[
            "page 2 marker bravo",
            "page 24 marker hotel",
            "page 25 marker alpha",
        ],
    );
    unique_contiguous_indexes(&doc);
    let doc = run(&pdf_fixtures::mixed(), PdfMode::Auto, Some("2")).unwrap();
    assert_eq!(
        (doc.pages.len(), doc.pages[0].index, doc.pages[0].source),
        (1, 1, PageSource::PdfOcr)
    );
    assert_eq!(
        run(&long, PdfMode::Auto, Some("26")).unwrap_err().code,
        ErrorCode::InvalidRequest
    );
}

#[test]
fn error_codes() {
    if engine().is_none() {
        return;
    }
    let e = run(&pdf_fixtures::encrypted(), PdfMode::Auto, None).unwrap_err();
    assert_eq!(e.code, ErrorCode::PdfEncrypted, "{e}");
    let e = run(&pdf_fixtures::truncated(), PdfMode::Auto, None).unwrap_err();
    assert_eq!(e.code, ErrorCode::PdfCorrupt, "{e}");
    let e = run(b"%PDF-1.4\nnot really a pdf", PdfMode::Auto, None).unwrap_err();
    assert_eq!(e.code, ErrorCode::PdfCorrupt, "{e}");
    // 25 pages > default maxPages (20); selecting 20 of them is fine.
    let long = pdf_fixtures::many_pages(25);
    assert_eq!(
        run(&long, PdfMode::Auto, None).unwrap_err().code,
        ErrorCode::TooLarge
    );
    assert_eq!(
        run(&long, PdfMode::TextOnly, Some("1-20"))
            .unwrap()
            .pages
            .len(),
        20
    );
}

#[test]
fn coordinates_agree_between_text_and_ocr_paths_even_with_page_rotation() {
    if engine().is_none() {
        return;
    }
    // Landscape page made with /Rotate 90: 792x612pt -> 2200x1700 px at 200 DPI.
    let pdf = pdf_fixtures::rotated();
    let t = run(&pdf, PdfMode::TextOnly, None).unwrap();
    let o = run(&pdf, PdfMode::OcrOnly, None).unwrap();
    for d in [&t, &o] {
        assert_eq!((d.pages[0].width, d.pages[0].height), (2200, 1700));
    }
    let title = |d: &OcrDocument| {
        d.pages[0]
            .lines
            .iter()
            .find(|l| l.text.contains("Quarterly"))
            .unwrap()
            .bbox
    };
    let (a, b) = (title(&t), title(&o));
    assert!(
        (a.x - b.x).abs() <= 12 && (a.w - b.w).abs() <= 30,
        "{a:?} vs {b:?}"
    );
    // Vertical position: text boxes are taller (font box), so compare centres.
    let (ca, cb) = (a.y + a.h / 2, b.y + b.h / 2);
    assert!((ca - cb).abs() <= 20, "{a:?} vs {b:?}");
}

#[test]
fn dpi_shrinks_to_respect_pixel_limit() {
    if engine().is_none() {
        return;
    }
    // Same process-wide pdfium; a second engine with a tight pixel limit.
    let e = Engine::new(EngineConfig {
        detection_model: root().join("models/text-detection.onnx"),
        recognition_model: root().join("models/text-recognition.onnx"),
        profiles_path: None,
        limits: Limits {
            max_pixels: 1_000_000,
            ..Default::default()
        },
        pdf: PdfConfig {
            pdfium_path: Some(root().join("vendor/pdfium")),
            render_dpi: 300.0,
        },
    })
    .unwrap();
    for mode in [PdfMode::TextOnly, PdfMode::OcrOnly] {
        let doc = e
            .process(
                &pdf_fixtures::digital(),
                &OcrOptions {
                    pdf_mode: mode,
                    ..Default::default()
                },
            )
            .unwrap();
        let p = &doc.pages[0];
        assert!(
            p.width as u64 * p.height as u64 <= 1_000_000,
            "{}x{}",
            p.width,
            p.height
        );
        assert!(p.dpi.unwrap() < 300.0);
    }
}
