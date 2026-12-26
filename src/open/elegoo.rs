//! Elegoo `.goo`, versions 3 and 5: fields where [`crate::goo`] writes them.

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
fn trip(b: Numbers, at: [usize; 4]) -> Result<Move> {
    let pair = |at: usize| -> Result<(f32, f32)> { Ok((b.f32(at)?, b.f32(at + 4)? / 60.0)) };
    Ok(Move::from_stages(
        [pair(at[0])?, pair(at[1])?],
        [pair(at[2])?, pair(at[3])?],
    ))
}

/// Fields whose byte order goes by the file's version.
#[derive(Clone, Copy)]
struct Numbers<'a> {
    bytes: Bytes<'a>,
    little: bool,
}

impl Numbers<'_> {
    fn u16(&self, at: usize) -> Result<u16> {
        if self.little {
            self.bytes.u16(at)
        } else {
            self.bytes.u16be(at)
        }
    }
    fn u32(&self, at: usize) -> Result<u32> {
        if self.little {
            self.bytes.u32(at)
        } else {
            self.bytes.u32be(at)
        }
    }
    fn f32(&self, at: usize) -> Result<f32> {
        if self.little {
            self.bytes.f32(at)
        } else {
            self.bytes.f32be(at)
        }
    }
}

/// Where version 5 keeps each layer's settings and its two images.
#[derive(Clone, Copy)]
struct Tables {
    layers: usize,
    images: usize,
}

impl Tables {
    fn at(b: Numbers) -> Result<Tables> {
        let images = b.bytes.u8(goo::HEADER)?;
        ensure!(
            images == 2,
            "a layer of the file has {images} images, not 2"
        );
        let table = |k: usize| -> Result<usize> {
            let at = b.u32(goo::HEADER + 1 + 4 * k)? as usize;
            let starts = b.bytes.u8(at)?;
            ensure!(
                starts == goo::v5::TABLES[k],
                "a table of the file is damaged"
            );
            Ok(at + 1)
        };
        Ok(Tables {
            layers: table(0)?,
            images: table(1)?,
        })
    }
    fn layer(self, b: Numbers, i: usize) -> Result<usize> {
        Ok(b.u32(self.layers + 8 * i)? as usize)
    }
    fn halves(self, b: Numbers, i: usize) -> Result<[(usize, usize); 2]> {
        let part = |k: usize| -> Result<(usize, usize)> {
            let at = self.images + 8 * (2 * i + k);
            Ok((b.u32(at)? as usize, b.u32(at + 4)? as usize))
        };
        Ok([part(0)?, part(1)?])
    }
}

/// A version 5 layer from the images of its left and right halves.
fn halves(images: [&[u8]; 2], half: usize, pixels: usize) -> Result<Pixels> {
    ensure!(half > 0, "a layer has no width");
    let [left, right] = images.map(half_runs);
    let mut sides = [left?.into_iter(), right?.into_iter()];
    let mut held = [(0u8, 0usize); 2];
    let mut runs = Runs::new(pixels);
    'rows: for _ in 0..pixels / (2 * half) {
        for side in 0..2 {
            let mut want = half;
            while want > 0 {
                if held[side].1 == 0 {
                    match sides[side].next() {
                        Some(run) => held[side] = run,
                        // Short of its end: the rest is left dark.
                        None => break 'rows,
                    }
                }
                let take = want.min(held[side].1);
                runs.push(held[side].0, take);
                held[side].1 -= take;
                want -= take;
            }
        }
    }
    Ok(runs.finish())
}

/// The runs of one image: see [`goo::v5`].
fn half_runs(data: &[u8]) -> Result<Vec<(u8, usize)>> {
    ensure!(
        data.first() == Some(&0x55),
        "a layer does not start as it should"
    );
    // A checksum and a delimiter end it.
    let body = &data[1..data.len().saturating_sub(3).max(1)];
    let mut out = Vec::new();
    let mut level = 0u8;
    let mut i = 0;
    while let Some(&code) = body.get(i) {
        i += 1;
        let len = match code >> 6 {
            0 => {
                level = code & 7;
                usize::from(code >> 3 & 7)
            }
            1 => {
                let more = usize::from(code >> 4 & 3);
                let bytes = body.get(i..i + more).context("a run ends early")?;
                i += more;
                let high = bytes
                    .iter()
                    .rev()
                    .fold(0usize, |v, b| v << 8 | usize::from(*b));
                (high << 4 | usize::from(code & 0xF)) + 1
            }
            2 => {
                level = (i16::from(level) + i16::from(code & 0x3F) - 32).clamp(0, 7) as u8;
                1
            }
            _ => anyhow::bail!("a run of an unknown kind"),
        };
        if len > 0 {
            out.push((((u16::from(level) * 255 + 3) / 7) as u8, len));
        }
    }
    Ok(out)
}

pub(super) fn read(data: &[u8]) -> Result<Parts> {
    let version = Bytes(data).text(0, 4)?;
    let v5 = version.starts_with("V5");
    let b = Numbers {
        bytes: Bytes(data),
        little: v5,
    };
    let printer = b.bytes.text(4 + 8 + 32 + 24 + 24, 32)?;
    let resin = b.bytes.text(4 + 8 + 32 + 24 + 24 + 32 + 32, 32)?;
    let aa = b.u16(188)?;
    let count = b.u32(P)? as usize;
    let (width, height) = (b.u16(P + 4)? as u32, b.u16(P + 6)? as u32);
    super::check_size(width, height)?;
    ensure!(
        count > 0 && count < 1_000_000,
        "the file claims {count} layers"
    );
    let size = [b.f32(P + 10)?, b.f32(P + 14)?, b.f32(P + 18)?];
    let mut s = base_settings();
    s.resin = resin;
    s.anti_alias = anti_alias(aa as u32);
    s.layer_mm = b.f32(P + 22)?;
    s.exposure_s = b.f32(P + 26)?;
    let wait_mode = b.bytes.u8(P + 30)? == 1;
    let light_off = b.f32(P + 31)?;
    let before_lift = b.f32(P + 47)?;
    let after_lift = b.f32(P + 51)?;
    let after_retract = b.f32(P + 55)?;
    s.bottom_exposure_s = b.f32(P + 59)?;
    s.bottom_layers = b.u32(P + 63)?;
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
    let advanced = b.bytes.u8(P + 135)? != 0;
    let first = b.u32(P + 160)? as usize;
    s.transition_layers = b.u16(P + 165).unwrap_or(0) as u32;

    let mut at = if first > 0 { first } else { goo::HEADER };
    let mut steps = Vec::with_capacity(count);
    let mut sources = Vec::with_capacity(count);
    let tables = if v5 { Some(Tables::at(b)?) } else { None };
    for i in 0..count {
        let len = match tables {
            Some(tables) => {
                at = tables.layer(b, i)?;
                0
            }
            None => b.u32(at + 66)? as usize,
        };
        let motion = if advanced {
            Move::from_stages(
                [
                    (b.f32(at + 30)?, b.f32(at + 34)? / 60.0),
                    (b.f32(at + 38)?, b.f32(at + 42)? / 60.0),
                ],
                [
                    (b.f32(at + 46)?, b.f32(at + 50)? / 60.0),
                    (b.f32(at + 54)?, b.f32(at + 58)? / 60.0),
                ],
            )
        } else {
            s.layer_move(i as u32)
        };
        steps.push(Step {
            z_top_mm: b.f32(at + 6)?,
            exposure_s: b.f32(at + 10)?,
            motion,
        });
        if let Some(tables) = tables {
            sources.push(tables.halves(b, i)?);
            continue;
        }
        sources.push([(at + LAYER_DEF, len), (0, 0)]);
        at = at
            .checked_add(LAYER_DEF + len + 2)
            .context("layer address overflows")?;
    }
    let pixels = width as usize * height as usize;
    let decoded = decode_all(&sources, |_, &[(at, len), right]| {
        let left = b.bytes.get(at, len)?;
        if v5 {
            let right = b.bytes.get(right.0, right.1)?;
            return halves([left, right], width as usize / 2, pixels);
        }
        layer(left, pixels)
    })?;
    let words = |at: usize, side: usize| -> Option<Vec<u16>> {
        let bytes = b.bytes.get(at, side * side * 2).ok()?;
        let pixel = |c: &[u8]| {
            if v5 {
                u16::from_le_bytes([c[0], c[1]])
            } else {
                u16::from_be_bytes([c[0], c[1]])
            }
        };
        Some(bytes.chunks_exact(2).map(pixel).collect())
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
        version: if v5 { 51 } else { 0 },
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
