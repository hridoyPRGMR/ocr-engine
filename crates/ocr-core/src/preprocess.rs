//! Profile-driven image preprocessing. Pure Rust, no external image-processing crate.

use image::{imageops::FilterType, DynamicImage, GrayImage, Luma};
use tracing::warn;

use crate::config::Profile;

pub struct Preprocessed {
    pub image: DynamicImage,
    /// `preprocessed_size / original_size`; divide recognized coordinates by this.
    pub scale: f32,
    /// Skew angle removed, in degrees (0 if deskew was off or not needed).
    pub deskew_degrees: f32,
}

pub fn preprocess(img: DynamicImage, p: &Profile) -> Preprocessed {
    // 1. Downscale to `max_side`; or upscale small images so the short side reaches
    //    `upscale_min_short_side` (capped at `upscale_max_factor` and at `max_side`).
    let (w0, h0) = (img.width(), img.height());
    let longest = w0.max(h0);
    let shortest = w0.min(h0);
    let target_scale = if p.max_side > 0 && longest > p.max_side {
        p.max_side as f32 / longest as f32
    } else if p.upscale_min_short_side > 0 && shortest < p.upscale_min_short_side {
        let mut s = (p.upscale_min_short_side as f32 / shortest as f32).min(p.upscale_max_factor);
        if p.max_side > 0 {
            s = s.min(p.max_side as f32 / longest as f32);
        }
        // Skip marginal upscales: resampling alone costs sharpness for no gain.
        if s < 1.25 {
            1.0
        } else {
            s
        }
    } else {
        1.0
    };
    let (mut img, scale) = if (target_scale - 1.0).abs() > 0.01 {
        let nw = ((w0 as f32 * target_scale).round() as u32).max(1);
        let nh = ((h0 as f32 * target_scale).round() as u32).max(1);
        (
            img.resize_exact(nw, nh, FilterType::Lanczos3),
            nw as f32 / w0 as f32,
        )
    } else {
        (img, 1.0)
    };

    if p.perspective {
        warn!("profile enables `perspective`, which is reserved and currently a no-op");
    }

    // Contrast / threshold / deskew all work on luma, so they imply grayscale.
    let needs_gray = p.grayscale || p.contrast || p.adaptive_threshold || p.deskew;
    let mut deskew_degrees = 0.0;
    if needs_gray {
        let mut g = img.to_luma8();
        if p.contrast {
            contrast_stretch(&mut g, p.contrast_clip);
        }
        if p.adaptive_threshold {
            g = adaptive_threshold(&g, p.threshold_block, p.threshold_bias);
        }
        if p.deskew {
            let angle = estimate_skew(&g, p.deskew_max_degrees);
            if angle.abs() >= 0.3 {
                g = rotate_gray(&g, angle);
                deskew_degrees = angle;
            }
        }
        img = DynamicImage::ImageLuma8(g);
    }
    Preprocessed {
        image: img,
        scale,
        deskew_degrees,
    }
}

/// Percentile contrast stretch: clip `clip` of pixels at each end and rescale to 0..255.
pub fn contrast_stretch(g: &mut GrayImage, clip: f32) {
    let mut hist = [0u64; 256];
    for p in g.pixels() {
        hist[p.0[0] as usize] += 1;
    }
    let total: u64 = hist.iter().sum();
    if total == 0 {
        return;
    }
    let cut = (total as f64 * clip.clamp(0.0, 0.49) as f64) as u64;
    let (mut lo, mut acc) = (0usize, 0u64);
    while lo < 255 && acc + hist[lo] <= cut {
        acc += hist[lo];
        lo += 1;
    }
    let (mut hi, mut acc) = (255usize, 0u64);
    while hi > lo && acc + hist[hi] <= cut {
        acc += hist[hi];
        hi -= 1;
    }
    if hi <= lo + 8 {
        return; // essentially flat; stretching would only amplify noise
    }
    let scale = 255.0 / (hi - lo) as f32;
    for p in g.pixels_mut() {
        let v = ((p.0[0] as f32 - lo as f32) * scale).clamp(0.0, 255.0);
        p.0[0] = v as u8;
    }
}

/// Local-mean binarisation using an integral image. A pixel is black if it is darker than
/// `mean * (1 - bias)` of its surrounding window.
pub fn adaptive_threshold(g: &GrayImage, block_frac: f32, bias: f32) -> GrayImage {
    let (w, h) = g.dimensions();
    let (wu, hu) = (w as usize, h as usize);
    let mut integral = vec![0u64; (wu + 1) * (hu + 1)];
    for y in 0..hu {
        let mut row = 0u64;
        for x in 0..wu {
            row += g.get_pixel(x as u32, y as u32).0[0] as u64;
            integral[(y + 1) * (wu + 1) + x + 1] = integral[y * (wu + 1) + x + 1] + row;
        }
    }
    let r = (((w as f32 * block_frac) / 2.0) as usize).max(3);
    let mut out = GrayImage::new(w, h);
    for y in 0..hu {
        let (y0, y1) = (y.saturating_sub(r), (y + r + 1).min(hu));
        for x in 0..wu {
            let (x0, x1) = (x.saturating_sub(r), (x + r + 1).min(wu));
            let sum = integral[y1 * (wu + 1) + x1] + integral[y0 * (wu + 1) + x0]
                - integral[y0 * (wu + 1) + x1]
                - integral[y1 * (wu + 1) + x0];
            let mean = sum as f32 / ((x1 - x0) * (y1 - y0)) as f32;
            let v = g.get_pixel(x as u32, y as u32).0[0] as f32;
            out.put_pixel(
                x as u32,
                y as u32,
                Luma([if v < mean * (1.0 - bias) { 0 } else { 255 }]),
            );
        }
    }
    out
}

fn otsu(g: &GrayImage) -> u8 {
    let mut hist = [0u64; 256];
    for p in g.pixels() {
        hist[p.0[0] as usize] += 1;
    }
    let total: u64 = hist.iter().sum();
    let sum_all: f64 = hist
        .iter()
        .enumerate()
        .map(|(i, &c)| i as f64 * c as f64)
        .sum();
    let (mut wb, mut sum_b, mut best, mut thr) = (0u64, 0f64, 0f64, 128u8);
    for (t, &c) in hist.iter().enumerate() {
        wb += c;
        if wb == 0 {
            continue;
        }
        let wf = total - wb;
        if wf == 0 {
            break;
        }
        sum_b += t as f64 * c as f64;
        let (mb, mf) = (sum_b / wb as f64, (sum_all - sum_b) / wf as f64);
        let var = wb as f64 * wf as f64 * (mb - mf) * (mb - mf);
        if var > best {
            best = var;
            thr = t as u8;
        }
    }
    thr
}

/// Estimate the text skew in degrees (rotate the image by the returned angle to straighten it)
/// using a projection-profile search over dark pixels. Returns 0 when there is no clear winner.
pub fn estimate_skew(g: &GrayImage, max_deg: f32) -> f32 {
    let (w, h) = g.dimensions();
    let thr = otsu(g);
    // Subsample dark pixels so cost is bounded regardless of image size.
    let stride = (((w as u64 * h as u64) / 400_000).max(1) as f64)
        .sqrt()
        .ceil() as u32;
    let mut pts: Vec<(f32, f32)> = Vec::new();
    let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
    let mut y = 0;
    while y < h {
        let mut x = 0;
        while x < w {
            if g.get_pixel(x, y).0[0] < thr {
                pts.push((x as f32 - cx, y as f32 - cy));
            }
            x += stride;
        }
        y += stride;
    }
    // Too few dark pixels (or mostly-dark image): nothing reliable to measure.
    if pts.len() < 200 || pts.len() as f64 > 0.5 * (w as f64 * h as f64) / (stride * stride) as f64
    {
        return 0.0;
    }
    let bin = stride as f32; // one bin per sampled row
    let nbins = ((w.max(h) as f32 * 1.5) / bin) as usize + 2;
    let offset = nbins as f32 * bin / 2.0;
    let score = |deg: f32| -> f64 {
        let (s, c) = deg.to_radians().sin_cos();
        let mut hist = vec![0u32; nbins];
        for &(px, py) in &pts {
            let yy = -px * s + py * c + offset;
            let b = (yy / bin) as usize;
            if b < nbins {
                hist[b] += 1;
            }
        }
        hist.iter().map(|&n| (n as f64) * (n as f64)).sum()
    };
    let base = score(0.0);
    let (mut best_a, mut best_s) = (0.0f32, base);
    let mut a = -max_deg;
    while a <= max_deg {
        let s = score(a);
        if s > best_s {
            best_s = s;
            best_a = a;
        }
        a += 0.5;
    }
    let (lo, hi) = (best_a - 0.5, best_a + 0.5);
    let mut a = lo;
    while a <= hi {
        let s = score(a);
        if s > best_s {
            best_s = s;
            best_a = a;
        }
        a += 0.1;
    }
    // Require a clear improvement over "no rotation" to avoid rotating on noise.
    if best_s > base * 1.03 {
        best_a
    } else {
        0.0
    }
}

/// Rotate by `deg` (same convention as `estimate_skew`) about the centre, keeping the canvas size.
pub fn rotate_gray(g: &GrayImage, deg: f32) -> GrayImage {
    let (w, h) = g.dimensions();
    let (s, c) = deg.to_radians().sin_cos();
    let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
    let fill = {
        let mut hist = [0u64; 256];
        for p in g.pixels() {
            hist[p.0[0] as usize] += 1;
        }
        hist.iter()
            .enumerate()
            .max_by_key(|(_, &n)| n)
            .map(|(i, _)| i as u8)
            .unwrap_or(255)
    };
    let mut out = GrayImage::from_pixel(w, h, Luma([fill]));
    for y in 0..h {
        for x in 0..w {
            let (dx, dy) = (x as f32 - cx, y as f32 - cy);
            let sx = dx * c - dy * s + cx;
            let sy = dx * s + dy * c + cy;
            if sx < 0.0 || sy < 0.0 || sx >= (w - 1) as f32 || sy >= (h - 1) as f32 {
                continue;
            }
            let (x0, y0) = (sx as u32, sy as u32);
            let (fx, fy) = (sx - x0 as f32, sy - y0 as f32);
            let p = |xx: u32, yy: u32| g.get_pixel(xx, yy).0[0] as f32;
            let v = p(x0, y0) * (1.0 - fx) * (1.0 - fy)
                + p(x0 + 1, y0) * fx * (1.0 - fy)
                + p(x0, y0 + 1) * (1.0 - fx) * fy
                + p(x0 + 1, y0 + 1) * fx * fy;
            out.put_pixel(x, y, Luma([v as u8]));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn striped(w: u32, h: u32) -> GrayImage {
        GrayImage::from_fn(w, h, |_, y| Luma([if (y / 6) % 3 == 0 { 20 } else { 235 }]))
    }

    #[test]
    fn contrast_stretch_expands_range() {
        let mut g = GrayImage::from_fn(50, 50, |x, _| Luma([100 + (x as u8 % 40)]));
        contrast_stretch(&mut g, 0.01);
        let min = g.pixels().map(|p| p.0[0]).min().unwrap();
        let max = g.pixels().map(|p| p.0[0]).max().unwrap();
        assert!(min < 10 && max > 245, "{min} {max}");
    }

    #[test]
    fn threshold_is_binary() {
        let g = GrayImage::from_fn(60, 60, |x, y| {
            Luma([if x > 20 && x < 30 && y > 10 { 30 } else { 200 }])
        });
        let t = adaptive_threshold(&g, 0.2, 0.1);
        assert!(t.pixels().all(|p| p.0[0] == 0 || p.0[0] == 255));
        assert_eq!(t.get_pixel(25, 30).0[0], 0);
        assert_eq!(t.get_pixel(50, 30).0[0], 255);
    }

    #[test]
    fn deskew_recovers_known_rotation() {
        let g = striped(600, 400);
        let skewed = rotate_gray(&g, 4.0);
        let est = estimate_skew(&skewed, 10.0);
        // Rotating the skewed image by `est` should undo the 4 degree rotation.
        assert!((est + 4.0).abs() < 0.6, "est {est}");
        assert!(estimate_skew(&g, 10.0).abs() < 0.3);
    }

    fn profile_with(extra: &str) -> Profile {
        let toml = format!("[profiles.document]\n[profiles.x]\n{extra}\n");
        crate::config::Profiles::from_toml(&toml)
            .unwrap()
            .get("x")
            .unwrap()
            .clone()
    }

    #[test]
    fn upscales_small_images_and_reports_scale() {
        let img = DynamicImage::ImageLuma8(GrayImage::from_pixel(250, 300, Luma([200])));
        let p = profile_with("upscale_min_short_side = 600\nupscale_max_factor = 3.0");
        let out = preprocess(img.clone(), &p);
        assert_eq!(out.image.width(), 600);
        assert!((out.scale - 2.4).abs() < 0.01);
        // Disabled by default; marginal upscales (< 1.25x) are skipped; factor is capped.
        assert_eq!(preprocess(img.clone(), &profile_with("")).scale, 1.0);
        let marginal = DynamicImage::ImageLuma8(GrayImage::new(520, 700));
        assert_eq!(preprocess(marginal, &p).scale, 1.0);
        let capped = profile_with("upscale_min_short_side = 600\nupscale_max_factor = 2.0");
        assert_eq!(preprocess(img, &capped).image.width(), 500);
    }
}
