//! Phrozen `.phz` and Voxelab `.fdg`: one Chitu body under two headers.
//! Fields sit where [`crate::phz`] writes them. A layer is 7-bit gray runs:
//! a byte with its top bit set starts a run of its gray, one pixel long,
//! and each byte after it without that bit adds its count.

use super::chitu::{address, check_screen, preview};
use super::{Bytes, Parts, Pixels, Runs, Step, anti_alias, base_settings, decode_all};
use crate::printer::{Move, PrintFormat};
use anyhow::{Context, Result};

const PHZ: u32 = 0x9FDA_83AE;
const FDG: u32 = 0xBD3C_7AC8;

pub(super) fn recognizes(data: &[u8]) -> bool {
    data.get(0..4).is_some_and(|m| {
        matches!(
            u32::from_le_bytes(m.try_into().expect("4 bytes")),
            PHZ | FDG
        )
    })
}

/// Where each header keeps a field; the two put the same fields in other
/// orders.
struct Places {
    count: usize,
    bottom_layers: usize,
    width: usize,
    layer_mm: usize,
    exposure: usize,
    bottom_exposure: usize,
    large_preview: usize,
    small_preview: usize,
    table: usize,
    size: usize,
    key: usize,
    level: usize,
    name: usize,
    light_off: usize,
    lifts: usize,
}

const PHZ_PLACES: Places = Places {
    count: 40,
    bottom_layers: 20,
    width: 24,
    layer_mm: 8,
    exposure: 12,
    bottom_exposure: 16,
    large_preview: 32,
    small_preview: 44,
    table: 36,
    size: 76,
    key: 88,
    level: 184,
    name: 144,
    light_off: 96,
    lifts: 108,
};

const FDG_PLACES: Places = Places {
    count: 8,
    bottom_layers: 12,
    width: 24,
    layer_mm: 32,
    exposure: 36,
    bottom_exposure: 40,
    large_preview: 44,
    small_preview: 48,
    table: 52,
    size: 80,
    key: 92,
    level: 96,
    name: 116,
    light_off: 128,
    lifts: 136,
};

pub(super) fn read(data: &[u8]) -> Result<Parts> {
    let b = Bytes(data);
    let fdg = b.u32(0)? == FDG;
    let p = if fdg { FDG_PLACES } else { PHZ_PLACES };
    let mut s = base_settings();
    s.layer_mm = b.f32(p.layer_mm)?;
    s.exposure_s = b.f32(p.exposure)?;
    s.bottom_exposure_s = b.f32(p.bottom_exposure)?;
    s.bottom_layers = b.u32(p.bottom_layers)?;
    s.light_off_s = b.f32(p.light_off)?.max(0.0);
    let (width, height) = (b.u32(p.width)?, b.u32(p.width + 4)?);
    let count = b.u32(p.count)? as usize;
    check_screen(width, height, count)?;
    // One trip each for the bottom and the normal layers, sharing the
    // retract speed; speeds in mm/min.
    let l = p.lifts;
    let down = b.f32(l + 16)? / 60.0;
    s.set_moves(
        Move::one_stage(b.f32(l)?, b.f32(l + 4)? / 60.0, down),
        Move::one_stage(b.f32(l + 8)?, b.f32(l + 12)? / 60.0, down),
    );
    s.anti_alias = anti_alias(b.u32(p.level)?);
    let (name_at, name_len) = (b.u32(p.name)? as usize, b.u32(p.name + 4)? as usize);
    let printer = if name_at > 0 && name_len > 0 && name_len < 4096 {
        b.text(name_at, name_len).unwrap_or_default()
    } else {
        String::new()
    };
    let key = b.u32(p.key)?;
    let table = b.u32(p.table)? as usize;
    let mut steps = Vec::with_capacity(count);
    let mut sources = Vec::with_capacity(count);
    for i in 0..count {
        let at = table
            .checked_add(i * 36)
            .context("layer table address overflows")?;
        steps.push(Step {
            z_top_mm: b.f32(at)?,
            exposure_s: b.f32(at + 4)?,
            motion: s.layer_move(i as u32),
        });
        sources.push((
            address(b.u32(at + 12)?, b.u32(at + 20)?),
            b.u32(at + 16)? as usize,
        ));
    }
    let pixels = width as usize * height as usize;
    let decoded = decode_all(&sources, |i, &(at, len)| {
        let mut bytes = b.get(at, len)?.to_vec();
        crate::ctb::xor_layer(key, i as u32, &mut bytes);
        Ok(rle_phz(&bytes, pixels))
    })?;
    let size = [b.f32(p.size)?, b.f32(p.size + 4)?, b.f32(p.size + 8)?];
    Ok(Parts {
        format: if fdg {
            PrintFormat::Fdg
        } else {
            PrintFormat::Phz
        },
        kind: if fdg { "FDG" } else { "PHZ" }.into(),
        printer,
        size_mm: size,
        version: 0,
        settings: s,
        width,
        height,
        steps,
        pixels: decoded,
        preview: preview(b, p.large_preview, 16).or_else(|| preview(b, p.small_preview, 16)),
    })
}

/// A layer's 7-bit runs.
fn rle_phz(data: &[u8], pixels: usize) -> Pixels {
    let mut runs = Runs::new(pixels);
    let (mut gray, mut len) = (0u8, 0usize);
    for &byte in data {
        if byte & 0x80 != 0 {
            runs.push(gray, len);
            let v = byte & 0x7F;
            gray = if v == 0 { 0 } else { (v << 1) | (v & 1) };
            len = 1;
        } else {
            len += byte as usize;
        }
    }
    runs.push(gray, len);
    runs.finish()
}
