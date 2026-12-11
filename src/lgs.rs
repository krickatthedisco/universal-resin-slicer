//! Longer Orange `.lgs` (Orange 10), `.lgs30`, `.lgs120` and `.lgs4k`.
//!
//! A 180-byte little-endian header ("Longer3D"), a 120×150 RGB565 preview
//! (big-endian words), for the Orange 120 a PNG preview, then every layer
//! as its byte count and its runs. A run is the pixels' 4-bit gray in each
//! byte's high nibble and the run length in the low nibbles, most
//! significant first. The Orange 4K's layers are stored turned a quarter
//! turn clockwise.
//!
//! Layout as documented by UVtools.

use crate::archive;
use crate::printer::{Machine, PrintSettings};
use crate::slice::{Slice, rle_runs};
use crate::thumbs;
use rayon::prelude::*;
use std::io::{self, BufWriter, Write};
use std::path::Path;

pub const EXTENSIONS: [&str; 4] = ["lgs", "lgs30", "lgs120", "lgs4k"];
const HEADER: usize = 180;
const PREVIEW: (u32, u32) = (120, 150);
const PNG_PREVIEW: (u32, u32) = (1200, 1600);

/// The model number the header carries, and the machine height its plugin
/// writes, from the file suffix.
fn model(ext: &str) -> (u32, f32) {
    match ext {
        "lgs30" => (30, 170.0),
        "lgs120" => (120, 150.0),
        "lgs4k" => (4500, 190.0),
        _ => (10, 140.0),
    }
}

pub fn write_lgs(
    path: &Path,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
) -> io::Result<()> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .filter(|e| EXTENSIONS.contains(&e.as_str()))
        .unwrap_or_else(|| machine.printer_extension.to_string());
    let file = std::fs::File::create(path)?;
    let mut out = BufWriter::with_capacity(1 << 20, file);
    encode_into(&mut out, slice, machine, settings, &ext)?;
    out.flush()
}

pub fn encode_lgs(
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    ext: &str,
) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    encode_into(&mut out, slice, machine, settings, ext)?;
    Ok(out)
}

/// Runs of `(gray, count)` as nibble bytes; neighbouring runs of the same
/// gray merge so every boundary is a change of gray.
fn push_runs(out: &mut Vec<u8>, runs: impl Iterator<Item = (u8, usize)>) {
    fn push(out: &mut Vec<u8>, gray: u8, n: usize) {
        if n == 0 {
            return;
        }
        let nibbles = (usize::BITS - n.leading_zeros()).div_ceil(4);
        for k in (0..nibbles).rev() {
            out.push(gray | ((n >> (4 * k)) & 0xF) as u8);
        }
    }
    let mut run: Option<(u8, usize)> = None;
    for (gray, len) in runs {
        let g = gray & 0xF0;
        run = match run {
            Some((c, n)) if c == g => Some((c, n + len)),
            Some((c, n)) => {
                push(out, c, n);
                Some((g, len))
            }
            None => Some((g, len)),
        };
    }
    if let Some((c, n)) = run {
        push(out, c, n);
    }
}

/// One layer's runs, turned a quarter turn clockwise when `rotate`.
pub(crate) fn encode_layer(
    rle: &[u8],
    width: u32,
    height: u32,
    rotate: bool,
) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    if !rotate {
        push_runs(&mut out, rle_runs(rle));
        return Ok(out);
    }
    let (w, h) = (width as usize, height as usize);
    let n = w * h;
    // Row r of the turned image is column r of the layer, read bottom up.
    // Only lit pixels are moved; the rest of the plate stays black.
    let mut turned = vec![0u8; n];
    let mut p = 0usize;
    for (gray, len) in rle_runs(rle) {
        let end = (p + len).min(n);
        if gray != 0 {
            for q in p..end {
                let (y, x) = (q / w, q % w);
                turned[x * h + (h - 1 - y)] = gray;
            }
        }
        p = end;
    }
    if p != n {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("layer covers {p} of {n} pixels"),
        ));
    }
    push_runs(&mut out, pixel_runs(&turned));
    Ok(out)
}

/// Runs of equal pixels, skipping eight at a time through long runs.
fn pixel_runs(pixels: &[u8]) -> impl Iterator<Item = (u8, usize)> + '_ {
    let n = pixels.len();
    let mut i = 0;
    std::iter::from_fn(move || {
        if i >= n {
            return None;
        }
        let v = pixels[i];
        let word = u64::from_ne_bytes([v; 8]);
        let mut j = i + 1;
        while j + 8 <= n && u64::from_ne_bytes(pixels[j..j + 8].try_into().unwrap()) == word {
            j += 8;
        }
        while j < n && pixels[j] == v {
            j += 1;
        }
        let run = (v, j - i);
        i = j;
        Some(run)
    })
}

fn encode_into<W: Write>(
    w: &mut W,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    ext: &str,
) -> io::Result<()> {
    let n = slice.layers.len();
    if n == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "nothing to export",
        ));
    }
    let s = settings.sanitized().one_stage();
    let (model, machine_z) = model(ext);
    let rotate = model == 4500;
    let wait_ms = s.wait_s() * 1000.0;

    let mut h = Vec::with_capacity(HEADER);
    h.extend_from_slice(b"Longer3D");
    let u = |h: &mut Vec<u8>, v: u32| h.extend_from_slice(&v.to_le_bytes());
    let f = |h: &mut Vec<u8>, v: f32| h.extend_from_slice(&v.to_le_bytes());
    u(&mut h, 1);
    u(&mut h, 1);
    u(&mut h, model);
    u(&mut h, 0);
    u(&mut h, 34);
    f(&mut h, 1.0 / machine.pixel_mm());
    f(&mut h, 1.0 / machine.pixel_mm_y());
    f(&mut h, machine.res_x as f32);
    f(&mut h, machine.res_y as f32);
    f(&mut h, s.layer_mm);
    f(&mut h, s.exposure_s * 1000.0);
    f(&mut h, s.bottom_exposure_s * 1000.0);
    f(&mut h, 10.0);
    f(&mut h, wait_ms);
    f(&mut h, wait_ms);
    f(&mut h, s.bottom_layers as f32 * s.layer_mm);
    f(&mut h, 0.6);
    f(&mut h, s.bottom_lift_mm);
    f(&mut h, s.lift_mm);
    f(&mut h, s.lift_speed * 60.0);
    f(&mut h, s.lift_speed * 60.0);
    f(&mut h, s.bottom_lift_speed * 60.0);
    f(&mut h, s.bottom_lift_speed * 60.0);
    for v in [
        5.0, 60.0, 10.0, 600.0, 600.0, 2.0, 0.2, 60.0, 1.0, 6.0, 150.0, 1001.0,
    ] {
        f(&mut h, v);
    }
    f(&mut h, machine_z);
    u(&mut h, 0);
    u(&mut h, 0);
    u(&mut h, 0);
    u(&mut h, n as u32);
    u(&mut h, 4);
    u(&mut h, PREVIEW.0);
    u(&mut h, PREVIEW.1);
    debug_assert_eq!(h.len(), HEADER);
    w.write_all(&h)?;

    let preview: Vec<u8> = slice
        .thumbnail
        .fit(PREVIEW.0, PREVIEW.1)
        .into_iter()
        .flat_map(|px| thumbs::rgb565(px).to_be_bytes())
        .collect();
    w.write_all(&preview)?;
    if model == 120 {
        let png = archive::preview_png(slice, PNG_PREVIEW.0, PNG_PREVIEW.1)?;
        w.write_all(&(png.len() as u32).to_le_bytes())?;
        w.write_all(&png)?;
        w.write_all(&[0, 0])?;
    }

    // A turned layer is decoded whole, so fewer go at once.
    let threads = rayon::current_num_threads();
    let batch = if rotate {
        threads.max(2)
    } else {
        (threads * 4).max(8)
    };
    for start in (0..n).step_by(batch) {
        let end = (start + batch).min(n);
        let blobs = slice.layers[start..end]
            .par_iter()
            .map(|layer| encode_layer(&layer.rle, slice.width, slice.height, rotate))
            .collect::<io::Result<Vec<_>>>()?;
        for blob in blobs {
            w.write_all(&(blob.len() as u32).to_le_bytes())?;
            w.write_all(&blob)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctb::tests::{pw0, sample_slice};

    fn decode(data: &[u8], n: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(n);
        let mut i = 0;
        while i < data.len() {
            let gray = data[i] & 0xF0;
            let mut count = 0usize;
            while i < data.len() && data[i] & 0xF0 == gray {
                count = (count << 4) | (data[i] & 0x0F) as usize;
                i += 1;
            }
            assert!(count > 0);
            out.extend(std::iter::repeat_n(gray | (gray >> 4), count));
        }
        assert_eq!(out.len(), n);
        out
    }

    fn quantized(img: &[u8]) -> Vec<u8> {
        img.iter().map(|&g| (g & 0xF0) | (g >> 4)).collect()
    }

    #[test]
    fn one_lift_speed_is_the_slow_one() {
        let (slice, _) = sample_slice();
        let m = Machine::from_profile(crate::catalog::find("longer-orange-30").unwrap());
        let mut s = PrintSettings::default();
        s.set_two_stage(true);
        assert!(s.lift_speed > s.peel_speed);
        let bytes = encode_lgs(&slice, m, &s, "lgs30").unwrap();
        let rdf = |at: usize| f32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        assert_eq!(rdf(80), s.lift_mm, "the whole lift");
        assert_eq!(rdf(84), s.peel_speed * 60.0, "at the peel speed");
        assert_eq!(rdf(92), s.bottom_peel_speed * 60.0);
    }

    #[test]
    fn every_model_holds_its_layers() {
        let (slice, images) = sample_slice();
        let mut m = Machine::from_profile(crate::catalog::find("longer-orange-30").unwrap());
        m.res_x = 64;
        m.res_y = 40;
        for ext in EXTENSIONS {
            let bytes = encode_lgs(&slice, m, &PrintSettings::default(), ext).unwrap();
            assert_eq!(&bytes[..8], b"Longer3D");
            let rd = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
            let (model, _) = model(ext);
            assert_eq!(rd(0x10), model);
            assert_eq!(rd(0xA4), 3);
            let mut at = HEADER + 120 * 150 * 2;
            if model == 120 {
                let size = rd(at) as usize;
                assert_eq!(&bytes[at + 5..at + 8], b"PNG");
                at += 4 + size + 2;
            }
            for img in &images {
                let size = rd(at) as usize;
                let got = decode(&bytes[at + 4..at + 4 + size], 64 * 40);
                let want = quantized(img);
                if model == 4500 {
                    // Turned: 40 wide, 64 tall.
                    for y in 0..64 {
                        for x in 0..40 {
                            assert_eq!(got[y * 40 + x], want[(39 - x) * 64 + y]);
                        }
                    }
                } else {
                    assert_eq!(got, want);
                }
                at += 4 + size;
            }
            assert_eq!(at, bytes.len());
        }
    }

    #[test]
    fn long_runs_take_several_nibbles() {
        let img = vec![255u8; 0x1234];
        let mut out = Vec::new();
        push_runs(&mut out, rle_runs(&pw0(&img)));
        assert_eq!(out, [0xF1, 0xF2, 0xF3, 0xF4]);
    }
}
