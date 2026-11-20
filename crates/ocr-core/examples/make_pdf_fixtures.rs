//! Writes the generated PDF fixtures into a directory (default `tests/fixtures`).
//! Usage: cargo run -p ocr-core --example make_pdf_fixtures -- [out_dir]
#[path = "../tests/support/pdf_fixtures.rs"]
mod pdf_fixtures;

fn main() {
    let dir = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "tests/fixtures".into());
    std::fs::create_dir_all(&dir).unwrap();
    let files: [(&str, Vec<u8>); 7] = [
        ("digital.pdf", pdf_fixtures::digital()),
        ("scanned.pdf", pdf_fixtures::scanned()),
        ("mixed.pdf", pdf_fixtures::mixed()),
        ("rotated90.pdf", pdf_fixtures::rotated()),
        ("encrypted.pdf", pdf_fixtures::encrypted()),
        ("truncated.pdf", pdf_fixtures::truncated()),
        ("many-pages-25.pdf", pdf_fixtures::many_pages(25)),
    ];
    for (name, bytes) in files {
        let p = std::path::Path::new(&dir).join(name);
        std::fs::write(&p, &bytes).unwrap();
        println!("{} ({} bytes)", p.display(), bytes.len());
    }
}
