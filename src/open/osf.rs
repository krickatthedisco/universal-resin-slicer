//! Peopoly `.osf`. Big-endian fields sit where [`crate::osf`] writes them:
//! four previews behind a header, a settings block with each lift and
//! retract as a slow and a fast part, then the layers. A layer starts at
//! its first lit row; each run is a gray whose lowest bit says a length of
//! one to four bytes follows.

use super::{Bytes, Parts, Pixels, Runs, anti_alias, base_settings, decode_all, picture_565};
use crate::printer::{Move, PrintFormat};
use anyhow::{Context, Result, bail, ensure};

const SETTINGS: usize = 126;
const LAYER_MARK: u16 = 0x0D0A;

/// The file has no magic number: its suffix and a header that adds up.
pub(super) fn recognizes(data: &[u8], ext: &str) -> bool {
    let b = Bytes(data);
    ext == "osf"
        && b.u32be(0)
            .is_ok_and(|len| (7 + SETTINGS..=data.len()).contains(&(len as usize)))
        && b.u16be(4).is_ok_and(|v| (1..=16).contains(&v))
}

/// A 24-bit big-endian number.
fn u24(b: Bytes, at: usize) -> Result<u32> {
    let v = b.get(at, 3)?;
    Ok(u32::from_be_bytes([0, v[0], v[1], v[2]]))
}

pub(super) fn read(data: &[u8]) -> Result<Parts> {
    let b = Bytes(data);
    let header_len = b.u32be(0)? as usize;
    let version = b.u16be(4)?;
    // The previews, each behind its length; the largest is the last.
    let mut at = 7;
    let mut preview = None;
    for (pw, ph) in [(148u32, 80u32), (300, 140), (208, 116), (404, 240)] {
        let len = u24(b, at)? as usize;
        let bytes = b.get(at + 3, len)?;
        if len == pw as usize * ph as usize * 2 {
            let words: Vec<u16> = bytes
                .chunks_exact(2)
                .map(|w| u16::from_le_bytes([w[0], w[1]]))
                .collect();
            preview = picture_565(&words, pw, ph).or(preview);
        }
        at += 3 + len;
        if at + SETTINGS > header_len {
            break;
        }
    }
    let q = header_len
        .checked_sub(SETTINGS)
        .context("the header is too short")?;
    let (width, height) = (b.u16be(q)? as u32, b.u16be(q + 2)? as u32);
    let pixel_um = b.u16be(q + 4)? as f32 / 100.0;
    let count = b.u32be(q + 12)? as usize;
    super::chitu::check_screen(width, height, count)?;
    let mut s = base_settings();
    if b.u8(q + 9)? > 0 {
        s.anti_alias = anti_alias(4);
    }
    s.layer_mm = u24(b, q + 22)? as f32 / 100_000.0;
    s.bottom_layers = b.u8(q + 25)? as u32;
    s.exposure_s = u24(b, q + 26)? as f32 / 100.0;
    s.bottom_exposure_s = u24(b, q + 29)? as f32 / 100.0;
    s.transition_layers = b.u8(q + 38)? as u32;
    s.rest_after_lift_s = u24(b, q + 46)? as f32 / 100.0;
    s.light_off_s = u24(b, q + 49)? as f32 / 100.0;
    // Heights in microns as (slow part, whole), speeds in mm/min as
    // (start, slow, fast). The slow part of a lift comes first, of a
    // retract last.
    let mm = |at: usize| -> Result<f32> { Ok(u24(b, at)? as f32 / 1000.0) };
    let speeds = |k: usize| -> Result<(f32, f32)> {
        let at = q + 77 + 7 * k;
        Ok((
            b.u16be(at + 2)? as f32 / 60.0,
            b.u16be(at + 4)? as f32 / 60.0,
        ))
    };
    let trip = |lift_at: usize, retract_at: usize, up: usize, down: usize| -> Result<Move> {
        let lift = mm(q + lift_at + 3)?;
        let lift_slow = mm(q + lift_at)?.min(lift);
        let retract_slow = mm(q + retract_at)?.min(lift);
        let (up_slow, up_fast) = speeds(up)?;
        let (down_slow, down_fast) = speeds(down)?;
        Ok(Move::from_stages(
            [(lift_slow, up_slow), (lift - lift_slow, up_fast)],
            [(lift - retract_slow, down_fast), (retract_slow, down_slow)],
        ))
    };
    s.set_moves(trip(52, 64, 0, 2)?, trip(58, 70, 1, 3)?);

    // Each layer's place: a marker, its run count and first row, then the
    // runs, whose lengths must be walked to find the next layer.
    let mut sources = Vec::with_capacity(count);
    let mut at = header_len;
    for i in 0..count {
        ensure!(
            b.u16be(at)? == LAYER_MARK,
            "layer {} does not start with its marker",
            i + 1
        );
        let runs = b.u32be(at + 2)? as usize;
        let first_row = b.u16be(at + 6)? as usize;
        let start = at + 8;
        let mut end = start;
        for _ in 0..runs {
            let code = b.u8(end)?;
            end += 1;
            if code & 1 == 1 {
                end += match b.u8(end)? {
                    v if v & 0x80 == 0 => 1,
                    v if v & 0xC0 == 0x80 => 2,
                    v if v & 0xE0 == 0xC0 => 3,
                    _ => 4,
                };
            }
        }
        b.get(start, end - start)?;
        sources.push((start, end, first_row));
        at = end;
    }
    let pixels = width as usize * height as usize;
    let decoded = decode_all(&sources, |_, &(start, end, first_row)| {
        layer(&data[start..end], first_row * width as usize, pixels)
    })?;
    Ok(Parts {
        format: PrintFormat::Osf,
        kind: format!("OSF v{version}"),
        printer: String::new(),
        size_mm: [
            width as f32 * pixel_um / 1000.0,
            height as f32 * pixel_um / 1000.0,
            0.0,
        ],
        version: version as u32,
        settings: s.clone(),
        width,
        height,
        steps: super::steps_from_settings(&s, count),
        pixels: decoded,
        preview,
    })
}

/// One layer's runs, from pixel `skip` on.
fn layer(data: &[u8], skip: usize, pixels: usize) -> Result<Pixels> {
    let mut runs = Runs::new(pixels);
    runs.push(0, skip);
    let mut i = 0;
    let next = |i: &mut usize| -> Result<usize> {
        let v = *data.get(*i).context("a run ends early")?;
        *i += 1;
        Ok(v as usize)
    };
    while i < data.len() {
        let code = next(&mut i)? as u8;
        let len = if code & 1 == 0 {
            1
        } else {
            let first = next(&mut i)?;
            match first {
                0x00..=0x7F => first,
                0x80..=0xBF => ((first & 0x3F) << 8) | next(&mut i)?,
                0xC0..=0xDF => {
                    let (a, b) = (next(&mut i)?, next(&mut i)?);
                    ((first & 0x1F) << 16) | (a << 8) | b
                }
                0xE0..=0xEF => {
                    let (a, b, c) = (next(&mut i)?, next(&mut i)?, next(&mut i)?);
                    ((first & 0x0F) << 24) | (a << 16) | (b << 8) | c
                }
                _ => bail!("a run length starts with {first:#04x}"),
            }
        };
        let gray = code & 0xFE;
        runs.push(if gray == 0 { 0 } else { gray | 1 }, len);
    }
    Ok(runs.finish())
}
