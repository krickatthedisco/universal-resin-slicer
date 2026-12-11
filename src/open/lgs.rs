//! Longer Orange `.lgs`, `.lgs30`, `.lgs120` and `.lgs4k`. Fields sit where
//! [`crate::lgs`] writes them. The file keeps one layer height and one
//! time each for the bottom and normal layers; a layer is runs of a 4-bit
//! gray in each byte's high nibble and the length in the low nibbles, and
//! the Orange 4K's layers are stored turned a quarter turn clockwise.

use super::{Bytes, Parts, Pixels, Runs, base_settings, decode_all, picture_565, picture_file};
use crate::printer::{Move, PrintFormat};
use anyhow::{Context, Result, ensure};

const HEADER: usize = 180;

pub(super) fn recognizes(data: &[u8]) -> bool {
    data.starts_with(b"Longer3D")
}

pub(super) fn read(data: &[u8]) -> Result<Parts> {
    let b = Bytes(data);
    let model = b.u32(0x10)?;
    let (name, kind) = match model {
        30 => ("Longer Orange 30", "LGS30"),
        120 => ("Longer Orange 120", "LGS120"),
        4500 => ("Longer Orange 4K", "LGS4K"),
        _ => ("Longer Orange 10", "LGS"),
    };
    let mut s = base_settings();
    let (ppm_x, ppm_y) = (b.f32(28)?, b.f32(32)?);
    let (width, height) = (b.f32(36)?.round() as u32, b.f32(40)?.round() as u32);
    super::chitu::check_screen(width, height, b.u32(0xA4)? as usize)?;
    s.layer_mm = b.f32(44)?;
    s.exposure_s = b.f32(48)? / 1000.0;
    s.bottom_exposure_s = b.f32(52)? / 1000.0;
    s.light_off_s = (b.f32(60)? / 1000.0).max(0.0);
    if s.layer_mm > 0.0 {
        s.bottom_layers = (b.f32(68)? / s.layer_mm).round().max(0.0) as u32;
    }
    // Lift heights, then the lift and retract speeds in mm/min.
    s.set_moves(
        Move::one_stage(b.f32(76)?, b.f32(92)? / 60.0, b.f32(96)? / 60.0),
        Move::one_stage(b.f32(80)?, b.f32(84)? / 60.0, b.f32(88)? / 60.0),
    );
    let count = b.u32(0xA4)? as usize;
    let (pw, ph) = (b.u32(172)?, b.u32(176)?);
    ensure!(
        pw <= 4096 && ph <= 4096,
        "the preview claims to be {pw}×{ph}"
    );
    let preview_len = pw as usize * ph as usize * 2;
    let words: Vec<u16> = b
        .get(HEADER, preview_len)?
        .chunks_exact(2)
        .map(|w| u16::from_be_bytes([w[0], w[1]]))
        .collect();
    let mut preview = picture_565(&words, pw, ph);
    let mut at = HEADER + preview_len;
    if model == 120 {
        let len = b.u32(at)? as usize;
        if let Some(picture) = picture_file(b.get(at + 4, len)?) {
            preview = Some(picture);
        }
        at += 4 + len + 2;
    }
    let mut sources = Vec::with_capacity(count);
    for i in 0..count {
        let len = b
            .u32(at)
            .with_context(|| format!("layer {} of {count}", i + 1))? as usize;
        let start = at + 4;
        b.get(start, len)?;
        sources.push((start, len));
        at = start + len;
    }
    let turned = model == 4500;
    let decoded = decode_all(&sources, |_, &(start, len)| {
        let bytes = b.get(start, len)?;
        Ok(if turned {
            unturn(bytes, width as usize, height as usize)
        } else {
            let mut runs = Runs::new(width as usize * height as usize);
            nibble_runs(bytes, width as usize * height as usize, |gray, n| {
                runs.push(gray, n)
            });
            runs.finish()
        })
    })?;
    let size = [
        if ppm_x > 0.0 {
            width as f32 / ppm_x
        } else {
            0.0
        },
        if ppm_y > 0.0 {
            height as f32 / ppm_y
        } else {
            0.0
        },
        b.f32(148)?,
    ];
    Ok(Parts {
        format: PrintFormat::Lgs,
        kind: kind.into(),
        printer: name.into(),
        size_mm: size,
        version: 0,
        settings: s.clone(),
        width,
        height,
        steps: super::steps_from_settings(&s, count),
        pixels: decoded,
        preview,
    })
}

/// Each run of a layer: the nibble bytes of one gray give its length, most
/// significant first. Lengths stop growing past `most`, which no layer
/// reaches.
fn nibble_runs(data: &[u8], most: usize, mut run: impl FnMut(u8, usize)) {
    let mut i = 0;
    while i < data.len() {
        let gray = data[i] & 0xF0;
        let mut len = 0usize;
        while i < data.len() && data[i] & 0xF0 == gray {
            len = ((len << 4) | (data[i] & 0x0F) as usize).min(most + 1);
            i += 1;
        }
        run(gray | (gray >> 4), len);
    }
}

/// A layer stored a quarter turn clockwise, `width`×`height` once turned
/// back: stored row `x` is the layer's column `x`, bottom up.
fn unturn(data: &[u8], width: usize, height: usize) -> Pixels {
    let n = width * height;
    let mut stored = vec![0u8; n];
    let mut p = 0usize;
    let mut over = false;
    nibble_runs(data, n, |gray, len| {
        let end = (p + len).min(n);
        over |= p + len > n;
        stored[p..end].fill(gray);
        p = end;
    });
    let mut layer = vec![0u8; n];
    for (x, column) in stored.chunks_exact(height).enumerate() {
        for (k, &gray) in column.iter().enumerate() {
            layer[(height - 1 - k) * width + x] = gray;
        }
    }
    let mut runs = Runs::new(n);
    runs.push_image(&layer);
    let mut px = runs.finish();
    px.fits &= !over && p == n;
    px
}
