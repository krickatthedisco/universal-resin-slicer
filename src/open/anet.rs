//! Anet N4 (`.n4`) and N7 (`.n7`). Big-endian fields sit where
//! [`crate::anet`] writes them: UTF-16 strings, the pixel size and layer
//! height as doubles, whole-second times and a whole-millimetre lift. A
//! layer is a bit stream, each byte filled from its lowest bit and each
//! field read from its highest: the width and height, the first pixel's
//! state, then runs of alternating state, each a 5-bit width `k` and the
//! length in `k + 1` bits. The format holds no gray.

use super::{Bytes, Parts, Pixels, Runs, base_settings, decode_all, picture_565};
use crate::printer::{Move, PrintFormat};
use crate::thumbs::Picture;
use anyhow::{Context, Result, ensure};

pub(super) fn recognizes(data: &[u8], ext: &str) -> bool {
    let b = Bytes(data);
    crate::anet::EXTENSIONS.contains(&ext)
        && b.u32be(0)
            .is_ok_and(|len| (2..=64).contains(&len) && len % 2 == 0)
        && b.get(4, 2).is_ok_and(|unit| unit[0] == 0)
}

/// A UTF-16 string behind its byte length; the place after it.
fn utf16(b: Bytes, at: usize) -> Result<(String, usize)> {
    let len = b.u32be(at)? as usize;
    ensure!(
        len.is_multiple_of(2) && len < 1 << 20,
        "a text field claims {len} bytes"
    );
    let units: Vec<u16> = b
        .get(at + 4, len)?
        .chunks_exact(2)
        .map(|u| u16::from_be_bytes([u[0], u[1]]))
        .collect();
    Ok((String::from_utf16_lossy(&units), at + 4 + len))
}

fn f64be(b: Bytes, at: usize) -> Result<f64> {
    let v = f64::from_be_bytes(b.get(at, 8)?.try_into().expect("8 bytes"));
    Ok(if v.is_finite() { v } else { 0.0 })
}

pub(super) fn read(data: &[u8], ext: &str) -> Result<Parts> {
    let b = Bytes(data);
    let (version, at) = utf16(b, 0)?;
    let (_name, at) = utf16(b, at)?;
    let (_description, mut at) = utf16(b, at)?;
    let pixel_mm = f64be(b, at)? as f32;
    let mut s = base_settings();
    s.layer_mm = f64be(b, at + 8)? as f32;
    at += 16;
    let field = |k: usize| b.u32be(at + 4 * k);
    s.exposure_s = field(2)? as f32;
    s.bottom_exposure_s = field(3)? as f32;
    s.bottom_layers = field(4)?;
    // One lift, in whole mm/s and millimetres, both ways.
    let (speed, lift) = (field(5)? as f32, field(6)? as f32);
    let trip = Move::one_stage(lift, speed.max(0.1), speed.max(0.1));
    s.set_moves(trip, trip);
    let preview_len = field(9)? as usize;
    let preview = preview(b.get(at + 40, preview_len)?, field(7)?, field(8)?);
    at += 40 + preview_len + 8 + 4;
    let count = b.u32be(at)? as usize;
    at += 4;
    ensure!(
        count > 0 && count < 1_000_000,
        "the file claims {count} layers"
    );
    let mut sources = Vec::with_capacity(count);
    for i in 0..count {
        let bits = b
            .u32be(at + 20)
            .with_context(|| format!("layer {} of {count}", i + 1))? as u64;
        let len = bits.div_ceil(8) as usize;
        b.get(at + 24, len)?;
        sources.push((at + 24, len, bits));
        at += 24 + len;
    }
    let (first, len, bits) = sources[0];
    let mut reader = BitReader::new(&data[first..first + len], bits);
    let (width, height) = (reader.take(16)?, reader.take(16)?);
    super::chitu::check_screen(width, height, count)?;
    let decoded = decode_all(&sources, |_, &(start, len, bits)| {
        layer(&data[start..start + len], bits, width, height)
    })?;
    let ext = if ext == "n7" { "n7" } else { "n4" };
    Ok(Parts {
        format: PrintFormat::Anet,
        kind: format!("Anet {} v{version}", ext.to_ascii_uppercase()),
        printer: format!("Anet {}", ext.to_ascii_uppercase()),
        size_mm: [width as f32 * pixel_mm, height as f32 * pixel_mm, 0.0],
        version: version.trim().parse().unwrap_or(0),
        settings: s.clone(),
        width,
        height,
        steps: super::steps_from_settings(&s, count),
        pixels: decoded,
        preview,
    })
}

/// The preview: a 16-bit BMP whose pixels run top row first with blue in
/// the high bits, whatever its header says.
fn preview(bmp: &[u8], width: u32, height: u32) -> Option<Picture> {
    let bytes = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(2)?;
    let offset = u32::from_le_bytes(bmp.get(10..14)?.try_into().ok()?) as usize;
    let words: Vec<u16> = bmp
        .get(offset..offset.checked_add(bytes)?)?
        .chunks_exact(2)
        .map(|w| {
            let v = u16::from_le_bytes([w[0], w[1]]);
            ((v & 0x1F) << 11) | (v & 0x07E0) | (v >> 11)
        })
        .collect();
    picture_565(&words, width, height)
}

/// Bits from each byte's lowest; a field's bits highest first.
struct BitReader<'a> {
    data: &'a [u8],
    total: u64,
    pos: u64,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8], total: u64) -> Self {
        Self {
            data,
            total: total.min(data.len() as u64 * 8),
            pos: 0,
        }
    }

    fn take(&mut self, count: u32) -> Result<u32> {
        ensure!(
            self.pos + count as u64 <= self.total,
            "a layer's bits end early"
        );
        let mut v = 0u32;
        for _ in 0..count {
            let i = self.pos;
            v = (v << 1) | ((self.data[(i >> 3) as usize] >> (i & 7)) & 1) as u32;
            self.pos += 1;
        }
        Ok(v)
    }
}

fn layer(data: &[u8], bits: u64, width: u32, height: u32) -> Result<Pixels> {
    let mut r = BitReader::new(data, bits);
    let (w, h) = (r.take(16)?, r.take(16)?);
    ensure!(
        (w, h) == (width, height),
        "a layer is {w}×{h}, the first {width}×{height}"
    );
    let total = width as usize * height as usize;
    let mut runs = Runs::new(total);
    let mut on = r.take(1)? == 1;
    let mut seen = 0usize;
    while seen < total {
        let k = r.take(5)?;
        let len = r.take(k + 1)? as usize;
        ensure!(len > 0, "a run of no pixels");
        runs.push(if on { 255 } else { 0 }, len);
        seen += len;
        on = !on;
    }
    Ok(runs.finish())
}
