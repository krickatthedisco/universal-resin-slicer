//! Zip containers of per-layer PNG pictures, shared by every format that
//! stores its layers that way (`.sl1`, Chitubox `.zip`, Klipper, NanoDLP,
//! Anycubic zips, CWS).
//!
//! Layers are encoded in parallel batches and written in order. Each PNG is
//! streamed row by row from the slice's runs, so even a 16K layer never needs
//! a full-size bitmap.

use crate::slice::{Slice, rle_runs};
use crate::thumbs;
use rayon::prelude::*;
use std::io::{self, Cursor, Seek, Write};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

/// Deflate, quick level. Layer PNGs are already compressed, so a slow level
/// only costs time; deflate rather than store keeps every printer's unzip
/// happy.
pub fn png_entry() -> SimpleFileOptions {
    SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .compression_level(Some(1))
        .large_file(false)
}

/// Deflate for text and settings files.
pub fn text_entry() -> SimpleFileOptions {
    SimpleFileOptions::default().compression_method(CompressionMethod::Deflated)
}

fn invalid(err: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, err.to_string())
}

/// How a layer becomes pixels in the PNG.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PngKind {
    /// 8-bit gray, one byte per pixel.
    Gray,
    /// 24-bit RGB with the gray copied to all three channels. Some boards
    /// only read color PNGs.
    Rgb,
    /// 32-bit RGBA, gray in the color channels and opaque (Creation
    /// Workshop).
    Rgba,
    /// Three printer pixels packed into one PNG pixel, left to right as red,
    /// green, blue: monochrome panels driven as color ones (UniFormation
    /// GKone, Concepts3D Athena). The PNG is a third as wide.
    PackedRgb,
    /// As [`PngKind::PackedRgb`] with the order reversed, blue first
    /// (Nova3D Bene4 Mono, Elfin Mono SE, Whale).
    PackedBgr,
}

/// One layer as a PNG, streamed row by row from its runs.
pub fn layer_png(rle: &[u8], width: u32, height: u32, kind: PngKind) -> io::Result<Vec<u8>> {
    let (png_w, color, bpp) = match kind {
        PngKind::Gray => (width, png::ColorType::Grayscale, 1usize),
        PngKind::Rgb => (width, png::ColorType::Rgb, 3),
        PngKind::Rgba => (width, png::ColorType::Rgba, 4),
        PngKind::PackedRgb | PngKind::PackedBgr => (width.div_ceil(3), png::ColorType::Rgb, 3),
    };
    let mut buf = Vec::new();
    let mut encoder = png::Encoder::new(Cursor::new(&mut buf), png_w, height);
    encoder.set_color(color);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().map_err(invalid)?;
    {
        let mut stream = writer.stream_writer().map_err(invalid)?;
        let w = width as usize;
        let mut row = vec![0u8; w];
        let mut out_row = vec![0u8; png_w as usize * bpp];
        let mut filled = 0usize;
        let mut rows = 0u32;
        let mut emit = |row: &[u8], stream: &mut png::StreamWriter<'_, _>| -> io::Result<()> {
            match kind {
                PngKind::Gray => stream.write_all(row),
                PngKind::Rgb => {
                    for (px, g) in out_row.chunks_exact_mut(3).zip(row) {
                        px.fill(*g);
                    }
                    stream.write_all(&out_row)
                }
                PngKind::Rgba => {
                    for (px, g) in out_row.chunks_exact_mut(4).zip(row) {
                        px.copy_from_slice(&[*g, *g, *g, 255]);
                    }
                    stream.write_all(&out_row)
                }
                PngKind::PackedRgb | PngKind::PackedBgr => {
                    out_row.fill(0);
                    out_row[..row.len()].copy_from_slice(row);
                    if kind == PngKind::PackedBgr {
                        out_row.chunks_exact_mut(3).for_each(|px| px.swap(0, 2));
                    }
                    stream.write_all(&out_row)
                }
            }
        };
        for (gray, mut len) in rle_runs(rle) {
            while len > 0 && rows < height {
                let take = len.min(w - filled);
                row[filled..filled + take].fill(gray);
                filled += take;
                len -= take;
                if filled == w {
                    emit(&row, &mut stream)?;
                    rows += 1;
                    filled = 0;
                }
            }
        }
        // A short stream ends in black.
        if rows < height {
            row[filled..].fill(0);
            emit(&row, &mut stream)?;
            rows += 1;
            row.fill(0);
            while rows < height {
                emit(&row, &mut stream)?;
                rows += 1;
            }
        }
        stream.finish().map_err(invalid)?;
    }
    writer.finish().map_err(invalid)?;
    Ok(buf)
}

/// An RGB picture as a PNG.
pub fn rgb_png(pixels: &[[u8; 3]], width: u32, height: u32) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut encoder = png::Encoder::new(Cursor::new(&mut buf), width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(invalid)?;
    writer
        .write_image_data(pixels.as_flattened())
        .map_err(invalid)?;
    writer.finish().map_err(invalid)?;
    Ok(buf)
}

/// The slice's preview fitted to `w`×`h`, as a PNG.
pub fn preview_png(slice: &Slice, w: u32, h: u32) -> io::Result<Vec<u8>> {
    rgb_png(&thumbs::fit_rgb(&slice.thumbnail, 224, 168, w, h), w, h)
}

/// Add every layer as a PNG entry, named by `name(index)`.
pub fn write_layers<W: Write + Seek>(
    zip: &mut ZipWriter<W>,
    slice: &Slice,
    kind: PngKind,
    name: impl Fn(usize) -> String,
) -> io::Result<()> {
    let n = slice.layers.len();
    let batch = (rayon::current_num_threads() * 4).max(8);
    for start in (0..n).step_by(batch) {
        let end = (start + batch).min(n);
        let pngs: Vec<io::Result<Vec<u8>>> = slice.layers[start..end]
            .par_iter()
            .map(|layer| layer_png(&layer.rle, slice.width, slice.height, kind))
            .collect();
        for (i, png) in (start..end).zip(pngs) {
            zip.start_file(name(i), png_entry())?;
            zip.write_all(&png?)?;
        }
    }
    Ok(())
}

/// Add a text or settings entry.
pub fn write_text<W: Write + Seek>(
    zip: &mut ZipWriter<W>,
    name: &str,
    bytes: &[u8],
) -> io::Result<()> {
    zip.start_file(name, text_entry())?;
    zip.write_all(bytes)
}

/// A number the way slicers print it in text files: at most `places`
/// decimals, no trailing zeros, never `-0`.
pub fn num(v: f32, places: usize) -> String {
    let v = if v.is_finite() { v } else { 0.0 };
    let mut s = format!("{v:.places$}");
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if s == "-0" { "0".into() } else { s }
}

/// A name safe to embed in a text header line.
pub fn one_line(s: &str) -> String {
    s.replace(['\n', '\r'], " ")
}

/// Text safe inside an XML attribute or element; control characters become spaces.
pub fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_png(bytes: &[u8]) -> (png::OutputInfo, Vec<u8>) {
        let decoder = png::Decoder::new(Cursor::new(bytes));
        let mut reader = decoder.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        buf.truncate(info.buffer_size());
        (info, buf)
    }

    #[test]
    fn layer_pngs_match_the_runs_in_every_kind() {
        let (slice, images) = crate::ctb::tests::sample_slice();
        for (layer, img) in slice.layers.iter().zip(&images) {
            let (info, gray) = decode_png(
                &layer_png(&layer.rle, slice.width, slice.height, PngKind::Gray).unwrap(),
            );
            assert_eq!((info.width, info.height), (slice.width, slice.height));
            assert_eq!(&gray, img);
            let (_, rgb) = decode_png(
                &layer_png(&layer.rle, slice.width, slice.height, PngKind::Rgb).unwrap(),
            );
            assert!(rgb.chunks_exact(3).zip(img).all(|(px, g)| px == [*g; 3]));
            let (_, rgba) = decode_png(
                &layer_png(&layer.rle, slice.width, slice.height, PngKind::Rgba).unwrap(),
            );
            assert!(
                rgba.chunks_exact(4)
                    .zip(img)
                    .all(|(px, g)| px == [*g, *g, *g, 255])
            );
            let (info, packed) = decode_png(
                &layer_png(&layer.rle, slice.width, slice.height, PngKind::PackedRgb).unwrap(),
            );
            assert_eq!(info.width, slice.width.div_ceil(3));
            let w = slice.width as usize;
            let pw = info.width as usize * 3;
            for y in 0..slice.height as usize {
                assert_eq!(&packed[y * pw..y * pw + w], &img[y * w..(y + 1) * w]);
            }
            let (_, bgr) = decode_png(
                &layer_png(&layer.rle, slice.width, slice.height, PngKind::PackedBgr).unwrap(),
            );
            for (a, b) in packed.chunks_exact(3).zip(bgr.chunks_exact(3)) {
                assert_eq!([a[2], a[1], a[0]], [b[0], b[1], b[2]]);
            }
        }
    }

    #[test]
    fn short_streams_end_in_black() {
        let rle = [0xF0, 0x05]; // five white pixels
        let (_, gray) = decode_png(&layer_png(&rle, 4, 3, PngKind::Gray).unwrap());
        assert_eq!(gray, [255, 255, 255, 255, 255, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn numbers_drop_trailing_zeros() {
        assert_eq!(num(5.0, 3), "5");
        assert_eq!(num(0.05, 3), "0.05");
        assert_eq!(num(-0.0001, 3), "0");
        assert_eq!(num(2.5, 2), "2.5");
    }
}
