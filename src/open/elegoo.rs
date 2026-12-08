//! Elegoo `.goo`: big-endian, fields where [`crate::goo`] writes them.

use super::{Bytes, Parts, Pixels, Runs, Step, anti_alias, base_settings, decode_all, picture_565};
use crate::goo;
use crate::printer::{Move, PrintFormat};
use anyhow::{Context, Result, ensure};

/// Where the fields after the two previews begin.
const P: usize = 194 + 116 * 116 * 2 + 2 + 290 * 290 * 2 + 2;
const LAYER_DEF: usize = 70;

pub(super) fn recognizes(data: &[u8]) -> bool {
    data.get(4..12) == Some(&goo::MAGIC[..])
}

/// A trip from four (height, mm/min) pairs at `at`: the first and second
/// lift stage, then the first and second part of the way down.
fn trip(b: Bytes, at: [usize; 4]) -> Result<Move> {
    let pair = |at: usize| -> Result<(f32, f32)> { Ok((b.f32be(at)?, b.f32be(at + 4)? / 60.0)) };
    Ok(Move::from_stages(
        [pair(at[0])?, pair(at[1])?],
        [pair(at[2])?, pair(at[3])?],
    ))
}

pub(super) fn read(data: &[u8]) -> Result<Parts> {
    let b = Bytes(data);
    let version = b.text(0, 4)?;
    let printer = b.text(4 + 8 + 32 + 24 + 24, 32)?;
    let resin = b.text(4 + 8 + 32 + 24 + 24 + 32 + 32, 32)?;
    let aa = b.u16be(188)?;
    let count = b.u32be(P)? as usize;
    let (width, height) = (b.u16be(P + 4)? as u32, b.u16be(P + 6)? as u32);
    ensure!(
        width > 0 && height > 0,
        "the file gives a {width}×{height} screen"
    );
    ensure!(
        count > 0 && count < 1_000_000,
        "the file claims {count} layers"
    );
    let size = [b.f32be(P + 10)?, b.f32be(P + 14)?, b.f32be(P + 18)?];
    let mut s = base_settings();
    s.resin = resin;
    s.anti_alias = anti_alias(aa as u32);
    s.layer_mm = b.f32be(P + 22)?;
    s.exposure_s = b.f32be(P + 26)?;
    let wait_mode = b.u8(P + 30)? == 1;
    let light_off = b.f32be(P + 31)?;
    let before_lift = b.f32be(P + 47)?;
    let after_lift = b.f32be(P + 51)?;
    let after_retract = b.f32be(P + 55)?;
    s.bottom_exposure_s = b.f32be(P + 59)?;
    s.bottom_layers = b.u32be(P + 63)?;
    // Bottom and normal fields alternate: lift, lift speed, then the same
    // for normal layers, retract and its speed, and so on.
    let stages = P + 67;
    let bottom = trip(b, [stages, stages + 32, stages + 16, stages + 48])?;
    let normal = trip(b, [stages + 8, stages + 40, stages + 24, stages + 56])?;
    s.set_moves(bottom, normal);
    if wait_mode {
        s.light_off_s = 0.0;
        s.rest_before_s = (after_retract + before_lift).max(0.0);
        s.rest_after_lift_s = after_lift.max(0.0);
    } else {
        // The light-off time runs from one exposure to the next, the trip
        // included.
        s.light_off_s = (light_off - normal.seconds()).max(0.0);
    }
    let advanced = b.u8(P + 135)? != 0;
    let first = b.u32be(P + 160)? as usize;
    s.transition_layers = b.u16be(P + 165).unwrap_or(0) as u32;

    let mut at = if first > 0 { first } else { goo::HEADER };
    let mut steps = Vec::with_capacity(count);
    let mut sources = Vec::with_capacity(count);
    for i in 0..count {
        let len = b.u32be(at + 66)? as usize;
        let motion = if advanced {
            Move::from_stages(
                [
                    (b.f32be(at + 30)?, b.f32be(at + 34)? / 60.0),
                    (b.f32be(at + 38)?, b.f32be(at + 42)? / 60.0),
                ],
                [
                    (b.f32be(at + 46)?, b.f32be(at + 50)? / 60.0),
                    (b.f32be(at + 54)?, b.f32be(at + 58)? / 60.0),
                ],
            )
        } else {
            s.layer_move(i as u32)
        };
        steps.push(Step {
            z_top_mm: b.f32be(at + 6)?,
            exposure_s: b.f32be(at + 10)?,
            motion,
        });
        sources.push((at + LAYER_DEF, len));
        at = at
            .checked_add(LAYER_DEF + len + 2)
            .context("layer address overflows")?;
    }
    let pixels = width as usize * height as usize;
    let decoded = decode_all(&sources, |_, &(at, len)| layer(b.get(at, len)?, pixels))?;
    let words = |at: usize, side: usize| -> Option<Vec<u16>> {
        let bytes = b.get(at, side * side * 2).ok()?;
        Some(
            bytes
                .chunks_exact(2)
                .map(|c| u16::from_be_bytes([c[0], c[1]]))
                .collect(),
        )
    };
    let preview = words(194 + 116 * 116 * 2 + 2, 290)
        .and_then(|w| picture_565(&w, 290, 290))
        .or_else(|| words(194, 116).and_then(|w| picture_565(&w, 116, 116)));
    Ok(Parts {
        format: PrintFormat::Goo,
        kind: if version.is_empty() {
            "GOO".into()
        } else {
            format!("GOO {version}")
        },
        printer,
        size_mm: size,
        version: 0,
        settings: s,
        width,
        height,
        steps,
        pixels: decoded,
        preview,
    })
}

/// A layer: `0x55`, runs, and a checksum byte. A run's top two bits say
/// black, a gray in the next byte, a step from the last gray, or white;
/// the next two how many bytes extend the length in its low four bits.
pub(super) fn layer(data: &[u8], pixels: usize) -> Result<Pixels> {
    ensure!(
        data.first() == Some(&0x55),
        "the layer starts with {:#04x}, not 0x55",
        data.first().copied().unwrap_or(0)
    );
    let body = &data[1..data.len().saturating_sub(1).max(1)];
    let mut runs = Runs::new(pixels);
    let mut gray = 0u8;
    let mut i = 0;
    let next = |i: &mut usize| -> Result<usize> {
        let v = *body.get(*i).context("a run ends early")?;
        *i += 1;
        Ok(v as usize)
    };
    while i < body.len() {
        let code = next(&mut i)?;
        let kind = code >> 6;
        let size = (code >> 4) & 3;
        let low = code & 0x0F;
        if kind == 2 {
            gray = if size & 2 == 0 {
                gray.saturating_add(low as u8)
            } else {
                gray.saturating_sub(low as u8)
            };
            let len = if size & 1 == 1 { next(&mut i)? } else { 1 };
            runs.push(gray, len);
            continue;
        }
        gray = match kind {
            0 => 0,
            3 => 255,
            _ => next(&mut i)? as u8,
        };
        let mut extra = 0usize;
        for _ in 0..size {
            extra = (extra << 8) | next(&mut i)?;
        }
        runs.push(gray, (extra << 4) | low);
    }
    Ok(runs.finish())
}
