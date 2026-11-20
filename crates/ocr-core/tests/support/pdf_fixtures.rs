//! Generates the PDF test fixtures in code (lopdf, dev-dependency only). Shared by the e2e test
//! (`#[path]` include) and the `make_pdf_fixtures` example that writes them to `tests/fixtures/`.
#![allow(dead_code)]

use lopdf::content::{Content, Operation};
use lopdf::encryption::crypt_filters::{Aes128CryptFilter, CryptFilter};
use lopdf::{
    dictionary, Document, EncryptionState, EncryptionVersion, Object, ObjectId, Permissions, Stream,
};
use std::collections::BTreeMap;
use std::sync::Arc;

pub const USER_PASSWORD: &str = "secret";

/// One page: `(x, y, size, text)` text runs in PDF points (origin bottom-left, Helvetica).
pub type Run = (f32, f32, f32, &'static str);

pub enum PageSpec {
    Text(Vec<Run>),
    /// Grayscale raster drawn full-width at the top of a Letter page (no text layer).
    Image {
        gray: Vec<u8>,
        w: u32,
        h: u32,
    },
    /// Landscape view of a portrait MediaBox with /Rotate 90: runs are given in *upright* landscape
    /// coordinates (792x612, origin bottom-left) and drawn with a rotated text matrix so the text
    /// reads normally once the viewer applies /Rotate.
    RotatedText(Vec<Run>),
}

pub fn report_runs() -> Vec<Run> {
    vec![
        (72.0, 720.0, 20.0, "Quarterly Inventory Report"),
        (72.0, 680.0, 12.0, "Item description"),
        (400.0, 680.0, 12.0, "Amount"),
        (72.0, 660.0, 12.0, "Blue notebook A5"),
        (400.0, 660.0, 12.0, "12.50"),
        (72.0, 640.0, 12.0, "Desk lamp"),
        (400.0, 640.0, 12.0, "39.99"),
        (
            72.0,
            600.0,
            12.0,
            "Digital text layer page, extracted without OCR.",
        ),
    ]
}

pub fn sample_image() -> (Vec<u8>, u32, u32) {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/sample-report.png"
    );
    let img = image::open(path).expect("sample-report.png").to_luma8();
    let (w, h) = img.dimensions();
    (img.into_raw(), w, h)
}

pub fn build(pages: Vec<PageSpec>) -> Document {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding",
    });
    let mut kids: Vec<Object> = Vec::new();
    for spec in pages {
        let (ops, resources, rotate): (Vec<Operation>, lopdf::Dictionary, Option<i64>) = match spec
        {
            PageSpec::Text(runs) => (text_ops(&runs), font_resources(font_id), None),
            PageSpec::RotatedText(runs) => (rotated_ops(&runs), font_resources(font_id), Some(90)),
            PageSpec::Image { gray, w, h } => {
                let mut st = Stream::new(
                    dictionary! {
                        "Type" => "XObject", "Subtype" => "Image", "Width" => w as i64, "Height" => h as i64,
                        "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
                    },
                    gray,
                );
                let _ = st.compress();
                let img_id = doc.add_object(st);
                let draw_w = 540.0f32;
                let draw_h = draw_w * h as f32 / w as f32;
                let ops = vec![
                    Operation::new("q", vec![]),
                    Operation::new(
                        "cm",
                        vec![
                            draw_w.into(),
                            0.into(),
                            0.into(),
                            draw_h.into(),
                            36.into(),
                            (756.0 - draw_h).into(),
                        ],
                    ),
                    Operation::new("Do", vec!["Im0".into()]),
                    Operation::new("Q", vec![]),
                ];
                (
                    ops,
                    dictionary! { "XObject" => dictionary! { "Im0" => img_id } },
                    None,
                )
            }
        };
        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            Content { operations: ops }.encode().unwrap(),
        ));
        let mut page = dictionary! {
            "Type" => "Page", "Parent" => pages_id, "Contents" => content_id, "Resources" => resources,
        };
        if let Some(r) = rotate {
            page.set("Rotate", r);
        }
        kids.push(doc.add_object(page).into());
    }
    let count = kids.len() as i64;
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages", "Kids" => kids, "Count" => count,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        }),
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    doc
}

fn font_resources(font_id: ObjectId) -> lopdf::Dictionary {
    dictionary! { "Font" => dictionary! { "F1" => font_id } }
}

fn text_ops(runs: &[Run]) -> Vec<Operation> {
    let mut ops = Vec::new();
    for (x, y, size, text) in runs {
        ops.push(Operation::new("BT", vec![]));
        ops.push(Operation::new("Tf", vec!["F1".into(), (*size).into()]));
        ops.push(Operation::new("Td", vec![(*x).into(), (*y).into()]));
        ops.push(Operation::new("Tj", vec![Object::string_literal(*text)]));
        ops.push(Operation::new("ET", vec![]));
    }
    ops
}

fn rotated_ops(runs: &[Run]) -> Vec<Operation> {
    let mut ops = Vec::new();
    for (x, y, size, text) in runs {
        // upright (X, Y) -> unrotated user space (612 - Y, X), glyph "up" along -x.
        ops.push(Operation::new("BT", vec![]));
        ops.push(Operation::new("Tf", vec!["F1".into(), (*size).into()]));
        ops.push(Operation::new(
            "Tm",
            vec![
                0.into(),
                1.into(),
                (-1).into(),
                0.into(),
                (612.0 - *y).into(),
                (*x).into(),
            ],
        ));
        ops.push(Operation::new("Tj", vec![Object::string_literal(*text)]));
        ops.push(Operation::new("ET", vec![]));
    }
    ops
}

pub fn to_bytes(mut doc: Document) -> Vec<u8> {
    let mut out = Vec::new();
    doc.save_to(&mut out).expect("save pdf");
    out
}

pub fn digital() -> Vec<u8> {
    to_bytes(build(vec![PageSpec::Text(report_runs())]))
}

pub fn scanned() -> Vec<u8> {
    let (gray, w, h) = sample_image();
    to_bytes(build(vec![PageSpec::Image { gray, w, h }]))
}

/// Page 1 text layer, page 2 scanned image.
pub fn mixed() -> Vec<u8> {
    let (gray, w, h) = sample_image();
    to_bytes(build(vec![
        PageSpec::Text(report_runs()),
        PageSpec::Image { gray, w, h },
    ]))
}

/// `n` text pages, each with a distinct line "Page number N of the long document".
pub fn many_pages(n: usize) -> Vec<u8> {
    const NAMES: [&str; 8] = [
        "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel",
    ];
    let pages = (0..n)
        .map(|i| {
            let s: &'static str = Box::leak(
                format!("Long document page {} marker {}", i + 1, NAMES[i % 8]).into_boxed_str(),
            );
            PageSpec::Text(vec![(72.0, 700.0, 14.0, s)])
        })
        .collect();
    to_bytes(build(pages))
}

/// Landscape page produced with /Rotate 90 (text-layer coordinates must be rotated back).
pub fn rotated() -> Vec<u8> {
    let runs = report_runs()
        .into_iter()
        .map(|(x, y, s, t)| (x, y - 150.0, s, t))
        .collect();
    to_bytes(build(vec![PageSpec::RotatedText(runs)]))
}

/// AES-128 encrypted with a non-empty user password (pdfium cannot open it without the password).
pub fn encrypted() -> Vec<u8> {
    let mut doc = build(vec![PageSpec::Text(report_runs())]);
    // Encryption needs a trailer /ID.
    let id = Object::string_literal(b"0123456789abcdef".to_vec());
    doc.trailer.set("ID", vec![id.clone(), id]);
    let cf: Arc<dyn CryptFilter> = Arc::new(Aes128CryptFilter);
    let version = EncryptionVersion::V4 {
        document: &doc,
        encrypt_metadata: true,
        crypt_filters: BTreeMap::from([(b"StdCF".to_vec(), cf)]),
        stream_filter: b"StdCF".to_vec(),
        string_filter: b"StdCF".to_vec(),
        owner_password: "owner-secret",
        user_password: USER_PASSWORD,
        permissions: Permissions::PRINTABLE,
    };
    let state = EncryptionState::try_from(version).expect("encryption state");
    doc.encrypt(&state).expect("encrypt");
    to_bytes(doc)
}

/// A real PDF cut off mid-file (no xref/trailer).
pub fn truncated() -> Vec<u8> {
    let mut b = digital();
    b.truncate(b.len() * 55 / 100);
    b
}
