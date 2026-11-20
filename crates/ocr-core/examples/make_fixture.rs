//! Renders a small synthetic test image (no downloads, no third-party artwork).
//!
//! Usage: cargo run -p ocr-core --example make_fixture -- <font.ttf> <out.png>
//! The committed fixture was made with DejaVu Sans (`/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf`).

use ab_glyph::{point, Font, FontVec, PxScale, ScaleFont};
use image::{GrayImage, Luma};

fn draw(img: &mut GrayImage, font: &FontVec, size: f32, x: f32, y: f32, text: &str) {
    let scaled = font.as_scaled(PxScale::from(size));
    let mut cx = x;
    for ch in text.chars() {
        let gid = scaled.glyph_id(ch);
        let glyph =
            gid.with_scale_and_position(PxScale::from(size), point(cx, y + scaled.ascent()));
        cx += scaled.h_advance(gid);
        if let Some(o) = font.outline_glyph(glyph) {
            let b = o.px_bounds();
            o.draw(|gx, gy, cov| {
                let (px, py) = (b.min.x as i32 + gx as i32, b.min.y as i32 + gy as i32);
                if px >= 0 && py >= 0 && (px as u32) < img.width() && (py as u32) < img.height() {
                    let p = img.get_pixel_mut(px as u32, py as u32);
                    p.0[0] = (p.0[0] as f32 * (1.0 - cov)) as u8;
                }
            });
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let font = FontVec::try_from_vec(std::fs::read(&args[1]).expect("font")).expect("parse font");
    let mut img = GrayImage::from_pixel(900, 520, Luma([250]));
    let rows: &[(&str, &str)] = &[
        ("Quarterly Inventory Report", ""),
        ("", ""),
        ("Item description", "Amount"),
        ("Blue notebook A5", "12.50"),
        ("Ballpoint pens x10", "7.90"),
        ("Printer paper 500 sheets", "24.00"),
        ("Desk lamp", "39.99"),
        ("", ""),
        ("Report generated on 2024-03-15", ""),
    ];
    for (i, (left, right)) in rows.iter().enumerate() {
        let y = 30.0 + i as f32 * 52.0;
        let size = if i == 0 { 38.0 } else { 30.0 };
        draw(&mut img, &font, size, 40.0, y, left);
        if !right.is_empty() {
            draw(&mut img, &font, size, 700.0, y, right);
        }
    }
    img.save(&args[2]).expect("save");
}
