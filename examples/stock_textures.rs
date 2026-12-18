//! Makes Amber's stock textures from scanned height maps: each is shrunk to
//! 512 pixels by averaging, which keeps it seamless; most of its broad rise
//! and fall is taken out, so the fine relief prints rather than a slow wave;
//! its heights are stretched to the full range, and it is saved as an 8-bit
//! grey PNG.
//!
//! `cargo run --release --example stock_textures -- <downloads> <out> [sheet.png]`
//!
//! `<downloads>` holds one folder per texture with its height map in it, as
//! Poly Haven names them (`<id>_disp_1k.png`). Each lands in `<out>` as
//! `<id>.png`. A contact sheet of them all is written when asked for.
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, GrayImage, ImageEncoder, Luma};
use std::path::{Path, PathBuf};

const SIDE: u32 = 512;
const THUMB: u32 = 160;

/// The heights averaged down to `side` across, 0 to 1.
fn shrink(img: &image::ImageBuffer<Luma<u16>, Vec<u16>>, side: u32) -> Vec<f32> {
    let (w, h) = img.dimensions();
    let (fx, fy) = (w / side, h / side);
    assert!(fx >= 1 && fy >= 1, "{w} × {h} is smaller than {side}");
    let mut out = vec![0.0f32; (side * side) as usize];
    for y in 0..side {
        for x in 0..side {
            let mut sum = 0.0f64;
            for dy in 0..fy {
                for dx in 0..fx {
                    sum += f64::from(img.get_pixel(x * fx + dx, y * fy + dy).0[0]);
                }
            }
            out[(y * side + x) as usize] = (sum / f64::from(fx * fy) / 65535.0) as f32;
        }
    }
    out
}

/// A box blur `radius` pixels each way, wrapping round the edges as the
/// texture repeats. Three of them in turn come close to a bell curve.
fn blur(heights: &[f32], side: usize, radius: usize) -> Vec<f32> {
    let width = (2 * radius + 1) as f32;
    let mut across = vec![0.0f32; heights.len()];
    for y in 0..side {
        let row = &heights[y * side..(y + 1) * side];
        let mut sum: f32 = (0..=2 * radius)
            .map(|k| row[(k + side - radius) % side])
            .sum();
        for x in 0..side {
            across[y * side + x] = sum / width;
            sum += row[(x + radius + 1) % side] - row[(x + side - radius) % side];
        }
    }
    let mut out = vec![0.0f32; heights.len()];
    for x in 0..side {
        let at = |y: usize| across[(y % side) * side + x];
        let mut sum: f32 = (0..=2 * radius).map(|k| at(k + side - radius)).sum();
        for y in 0..side {
            out[y * side + x] = sum / width;
            sum += at(y + radius + 1) - at(y + side - radius);
        }
    }
    out
}

/// Takes out most of the broad rise and fall, wider than about a sixth of
/// the tile, keeping a little of it so stones still sit at their own heights.
fn flatten(heights: &mut [f32], side: usize) {
    let mut broad = heights.to_vec();
    for _ in 0..3 {
        broad = blur(&broad, side, side / 16);
    }
    for (h, b) in heights.iter_mut().zip(&broad) {
        *h -= 0.85 * b;
    }
}

/// Stretches the heights so the lowest and highest half per cent of them
/// reach black and white.
fn stretch(heights: &mut [f32]) {
    let mut sorted = heights.to_vec();
    sorted.sort_by(f32::total_cmp);
    let at = |q: f32| sorted[((sorted.len() - 1) as f32 * q) as usize];
    let (lo, hi) = (at(0.005), at(0.995));
    let span = (hi - lo).max(1e-6);
    for h in heights.iter_mut() {
        *h = ((*h - lo) / span).clamp(0.0, 1.0);
    }
}

fn save_png(img: &GrayImage, path: &Path) {
    let file = std::fs::File::create(path).expect("create");
    let encoder = PngEncoder::new_with_quality(
        std::io::BufWriter::new(file),
        CompressionType::Best,
        FilterType::Adaptive,
    );
    encoder
        .write_image(
            img.as_raw(),
            img.width(),
            img.height(),
            ExtendedColorType::L8,
        )
        .expect("write");
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(src), Some(out)) = (args.first(), args.get(1)) else {
        eprintln!("stock_textures <downloads> <out> [sheet.png]");
        std::process::exit(2);
    };
    let (src, out) = (PathBuf::from(src), PathBuf::from(out));
    std::fs::create_dir_all(&out).expect("out folder");
    let mut folders: Vec<PathBuf> = std::fs::read_dir(&src)
        .expect("downloads")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    folders.sort();
    let mut thumbs = Vec::new();
    for folder in folders {
        let id = folder.file_name().unwrap().to_string_lossy().to_string();
        let Some(file) = std::fs::read_dir(&folder)
            .expect("folder")
            .filter_map(|e| e.ok().map(|e| e.path()))
            .find(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("png")))
        else {
            eprintln!("{id}: no PNG");
            continue;
        };
        let img = image::open(&file).expect("decode").to_luma16();
        let mut heights = shrink(&img, SIDE);
        flatten(&mut heights, SIDE as usize);
        stretch(&mut heights);
        let grey = GrayImage::from_fn(SIDE, SIDE, |x, y| {
            Luma([(heights[(y * SIDE + x) as usize] * 255.0).round() as u8])
        });
        let path = out.join(format!("{id}.png"));
        save_png(&grey, &path);
        let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        println!("{id}: {} KB", bytes / 1024);
        thumbs.push(image::imageops::resize(
            &grey,
            THUMB,
            THUMB,
            image::imageops::FilterType::Triangle,
        ));
    }
    if let Some(sheet) = args.get(2) {
        let cols = 6u32;
        let rows = (thumbs.len() as u32).div_ceil(cols);
        let gap = 6;
        let mut page = GrayImage::from_pixel(
            cols * (THUMB + gap) + gap,
            rows * (THUMB + gap) + gap,
            Luma([40]),
        );
        for (k, thumb) in thumbs.iter().enumerate() {
            let (c, r) = (k as u32 % cols, k as u32 / cols);
            image::imageops::overlay(
                &mut page,
                thumb,
                i64::from(gap + c * (THUMB + gap)),
                i64::from(gap + r * (THUMB + gap)),
            );
        }
        save_png(&page, Path::new(sheet));
        println!("sheet: {sheet}");
    }
}
