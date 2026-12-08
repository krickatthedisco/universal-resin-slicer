//! Creality HALOT files: `.cxdlp` versions 2 and 3, big-endian with layers
//! as vertical lines, and `.cxdlpv4`, little-endian tables in the style of
//! CTB. Fields sit where [`crate::cxdlp`] writes them.

use super::chitu::{preview, rle7};
use super::{Bytes, Parts, Pixels, Runs, Step, anti_alias, base_settings, decode_all, picture_565};
use crate::cxdlp;
use crate::printer::{Move, PrintFormat};
use anyhow::{Context, Result, bail, ensure};

pub(super) fn recognizes(data: &[u8]) -> bool {
    data.get(4..13) == Some(&cxdlp::MAGIC[..])
}

pub(super) fn read(data: &[u8]) -> Result<Parts> {
    let b = Bytes(data);
    let version = b.u16be(13)?;
    let name_len = b.u32be(15)? as usize;
    ensure!(name_len < 4096, "the printer name is {name_len} bytes long");
    let printer = b.text(19, name_len)?;
    let h = 19 + name_len;
    match version {
        2 | 3 => lines_file(b, version as u32, printer, h),
        4 => tables_file(b, printer, h),
        _ => bail!("CXDLP version {version} is not one Amber reads"),
    }
}

/// UTF-16 big-endian text after its byte length; returns it and the end.
fn utf16(b: Bytes, at: usize) -> Result<(String, usize)> {
    let len = b.u32be(at)? as usize;
    ensure!(len < 4096, "a text field is {len} bytes long");
    let units: Vec<u16> = b
        .get(at + 4, len)?
        .chunks_exact(2)
        .map(|c| u16::from_be_bytes([c[0], c[1]]))
        .collect();
    Ok((String::from_utf16_lossy(&units), at + 4 + len))
}

/// A length-prefixed, NUL-terminated string; returns its end.
fn skip_string(b: Bytes, at: usize) -> Result<usize> {
    let len = b.u32be(at)? as usize;
    ensure!(len < 1 << 16, "a text field is {len} bytes long");
    Ok(at + 4 + len)
}

fn lines_file(b: Bytes, version: u32, printer: String, h: usize) -> Result<Parts> {
    let count = b.u16be(h)? as usize;
    let (width, height) = (b.u16be(h + 2)? as u32, b.u16be(h + 4)? as u32);
    ensure!(
        width > 0 && height > 0,
        "the file gives a {width}×{height} screen"
    );
    ensure!(count > 0, "the file holds no layers");
    let previews = h + 6 + 64;
    let big = previews + 116 * 116 * 2 + 2;
    let mut at = big + 2 * (290 * 290 * 2 + 2);
    let (size_x, next) = utf16(b, at)?;
    let (size_y, next) = utf16(b, next)?;
    let (layer, next) = utf16(b, next)?;
    at = next;
    let mut s = base_settings();
    let parse = |t: &str| {
        t.trim()
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .unwrap_or(0.0)
    };
    s.layer_mm = parse(&layer);
    let field = |k: usize| b.u16be(at + 2 * k).map(|v| v as f32);
    s.exposure_s = field(0)? / 10.0;
    s.light_off_s = field(1)?;
    s.bottom_exposure_s = field(2)?;
    s.bottom_layers = field(3)? as u32;
    let bottom = Move::one_stage(field(4)?, field(5)?, field(8)?);
    let normal = Move::one_stage(field(6)?, field(7)?, field(8)?);
    s.set_moves(bottom, normal);
    at += 22 + 4 * count + 2;
    if version >= 3 {
        at = skip_string(b, at)?;
        let resin_len = b.u32be(at)? as usize;
        if resin_len > 1 && resin_len < 4096 {
            s.resin = b.text(at + 4, resin_len)?;
        }
        at = skip_string(b, at)?;
        // Compensation switches and values, then the anti-aliasing switch.
        s.anti_alias = if b.u8(at + 15)? != 0 { 4 } else { 1 };
        at += 22;
    }
    let mut sources = Vec::with_capacity(count);
    for _ in 0..count {
        let lines = b.u32be(at + 4)? as usize;
        sources.push((at + 8, lines));
        at = at
            .checked_add(8 + lines * 6 + 2)
            .context("layer address overflows")?;
    }
    let (w, hgt) = (width as usize, height as usize);
    let decoded = decode_all(&sources, |_, &(at, lines)| {
        let mut img = vec![0u8; w * hgt];
        for line in b.get(at, lines * 6)?.chunks_exact(6) {
            let bits = line[..5]
                .iter()
                .fold(0u64, |acc, &byte| (acc << 8) | byte as u64);
            let (y0, y1) = (
                ((bits >> 27) & 0x1FFF) as usize,
                ((bits >> 14) & 0x1FFF) as usize,
            );
            let x = (bits & 0x3FFF) as usize;
            if x >= w {
                continue;
            }
            for y in y0..=y1.min(hgt.saturating_sub(1)) {
                img[y * w + x] = line[5];
            }
        }
        let mut runs = Runs::new(w * hgt);
        runs.push_image(&img);
        Ok(runs.finish())
    })?;
    let words = |at: usize, side: usize| -> Option<Vec<u16>> {
        let bytes = b.get(at, side * side * 2).ok()?;
        Some(
            bytes
                .chunks_exact(2)
                .map(|c| u16::from_be_bytes([c[0], c[1]]))
                .collect(),
        )
    };
    let preview = words(big, 290).and_then(|w| picture_565(&w, 290, 290));
    Ok(Parts {
        format: PrintFormat::Cxdlp,
        kind: format!("CXDLP v{version}"),
        printer,
        size_mm: [parse(&size_x), parse(&size_y), 0.0],
        version,
        settings: s.clone(),
        width,
        height,
        steps: super::steps_from_settings(&s, count),
        pixels: decoded,
        preview,
    })
}

/// The lift as CTB v4 keeps it: the first and second stage, the fast way
/// down and its slow last part; mm/min.
fn trip(
    (lift, up): (f32, f32),
    (lift2, up2): (f32, f32),
    down: f32,
    (retract2, down2): (f32, f32),
) -> Move {
    let total = lift.max(0.0) + lift2.max(0.0);
    let slow = retract2.clamp(0.0, total);
    Move::from_stages(
        [(lift, up / 60.0), (lift2, up2 / 60.0)],
        [(total - slow, down / 60.0), (slow, down2 / 60.0)],
    )
}

fn tables_file(b: Bytes, printer: String, h: usize) -> Result<Parts> {
    let (width, height) = (b.u16(h)? as u32, b.u16(h + 2)? as u32);
    ensure!(
        width > 0 && height > 0,
        "the file gives a {width}×{height} screen"
    );
    let size = [b.f32(h + 4)?, b.f32(h + 8)?, b.f32(h + 12)?];
    let mut s = base_settings();
    s.layer_mm = b.f32(h + 20)?;
    s.bottom_layers = b.u32(h + 24)?;
    let small = b.u32(h + 28)? as usize;
    let defs = b.u32(h + 32)? as usize;
    let count = b.u32(h + 36)? as usize;
    ensure!(
        count > 0 && count < 1_000_000,
        "the file claims {count} layers"
    );
    let large = b.u32(h + 40)? as usize;
    let params = b.u32(h + 52)? as usize;
    s.anti_alias = anti_alias(b.u32(h + 60)?);
    let slicer = b.u32(h + 72)? as usize;

    let f = |at: usize| b.f32(at);
    s.exposure_s = f(params + 44)?;
    s.bottom_exposure_s = f(params + 48)?;
    s.light_off_s = f(params + 36)?.max(0.0);
    let down = f(params + 16)?;
    let (mut bottom, mut normal) = (
        Move::one_stage(f(params)?, f(params + 4)? / 60.0, down / 60.0),
        Move::one_stage(f(params + 8)?, f(params + 12)? / 60.0, down / 60.0),
    );
    let mut per_layer = false;
    if slicer > 0 {
        bottom = trip(
            (f(params)?, f(params + 4)?),
            (f(slicer)?, f(slicer + 4)?),
            down,
            (0.0, down),
        );
        normal = trip(
            (f(params + 8)?, f(params + 12)?),
            (f(slicer + 8)?, f(slicer + 12)?),
            down,
            (f(slicer + 16)?, f(slicer + 20)?),
        );
        s.rest_after_lift_s = f(slicer + 24)?.max(0.0);
        per_layer = b.u32(slicer + 28)? != 0;
        s.transition_layers = b.u32(slicer + 64)?.min(1000);
    }
    s.set_moves(bottom, normal);

    let pairs = width.is_multiple_of(2)
        && (cxdlp::model_code(&printer) == "HALOT-X1" || (width == 15120 && height == 6230));
    let mut steps = Vec::with_capacity(count);
    let mut sources = Vec::with_capacity(count);
    for i in 0..count {
        let at = defs + i * 40;
        let data = b.u32(at + 12)? as usize;
        let len = (b.u32(at + 16)? as usize).saturating_sub(44);
        let motion = if per_layer {
            trip(
                (f(data)?, f(data + 4)?),
                (f(data + 8)?, f(data + 12)?),
                f(data + 16)?,
                (f(data + 20)?, f(data + 24)?),
            )
        } else {
            s.layer_move(i as u32)
        };
        steps.push(Step {
            z_top_mm: f(at)?,
            exposure_s: f(at + 4)?,
            motion,
        });
        sources.push((data + 44, len));
    }
    let pixels = width as usize * height as usize;
    let decoded = decode_all(&sources, |_, &(at, len)| {
        let data = b.get(at, len)?;
        if pairs {
            pixel_pairs(data, pixels)
        } else {
            rle7(data, pixels)
        }
    })?;
    Ok(Parts {
        format: PrintFormat::CxdlpV4,
        kind: "CXDLP v4".into(),
        printer,
        size_mm: size,
        version: 4,
        settings: s,
        width,
        height,
        steps,
        pixels: decoded,
        preview: preview(b, large, 32).or_else(|| preview(b, small, 32)),
    })
}

/// Runs of pixel pairs: a byte with its top bit set holds both pixels' gray
/// in three bits each; bytes without it that follow give the repeat count
/// less one, seven bits at a time.
fn pixel_pairs(data: &[u8], pixels: usize) -> Result<Pixels> {
    let wide = |g3: u8| ((g3 as u32 * 255 + 3) / 7) as u8;
    let mut runs = Runs::new(pixels);
    let mut i = 0;
    while i < data.len() {
        let unit = data[i];
        i += 1;
        ensure!(unit & 0x80 != 0, "a pixel pair starts with {unit:#04x}");
        let mut repeat = 0usize;
        while i < data.len() && data[i] & 0x80 == 0 {
            repeat = (repeat << 7) | data[i] as usize;
            i += 1;
        }
        let (a, b) = (wide(unit & 7), wide((unit >> 3) & 7));
        if a == b {
            runs.push(a, 2 * (repeat + 1));
        } else {
            for _ in 0..=repeat {
                runs.push(a, 1);
                runs.push(b, 1);
            }
        }
    }
    Ok(runs.finish())
}
