//! Chitubox files: classic CTB (versions 2 to 5, and UniFormation's GKtwo),
//! encrypted CTB, and CBDDLP, which is also the first Anycubic Photon's
//! `.photon`. Fields sit where [`crate::ctb`] writes them.

use super::{Bytes, Parts, Pixels, Runs, Step, anti_alias, base_settings, decode_all, picture_565};
use crate::ctb;
use crate::printer::{Move, PrintFormat, PrintSettings};
use crate::thumbs::Picture;
use anyhow::{Context, Result, bail, ensure};

pub(super) fn recognizes(data: &[u8]) -> bool {
    let Some(magic) = data.get(0..4) else {
        return false;
    };
    matches!(
        u32::from_le_bytes(magic.try_into().expect("4 bytes")),
        ctb::MAGIC_CTB
            | ctb::MAGIC_CTB_V4
            | ctb::MAGIC_GKTWO
            | ctb::MAGIC_ENCRYPTED
            | ctb::MAGIC_CBDDLP
    )
}

pub(super) fn read(data: &[u8], ext: &str) -> Result<Parts> {
    let b = Bytes(data);
    match b.u32(0)? {
        ctb::MAGIC_ENCRYPTED => encrypted(b),
        ctb::MAGIC_CBDDLP => cbddlp(b, ext),
        magic => classic(b, magic == ctb::MAGIC_GKTWO),
    }
}

/// A trip as Chitu boards keep it: the first and second lift stage, the
/// fast retract speed, and the slow last part of the way down. Heights in
/// millimetres, speeds in mm/min.
#[derive(Clone, Copy, Debug, Default)]
struct Trip {
    lift: f32,
    up: f32,
    lift2: f32,
    up2: f32,
    down: f32,
    retract2: f32,
    down2: f32,
}

impl Trip {
    fn of(m: Move) -> Self {
        let [(lift, up), (lift2, up2)] = m.lift_stages();
        let [(_, down), (retract2, down2)] = m.retract_stages();
        Self {
            lift,
            up: up * 60.0,
            lift2,
            up2: up2 * 60.0,
            down: down * 60.0,
            retract2,
            down2: down2 * 60.0,
        }
    }

    fn motion(self) -> Move {
        let total = self.lift.max(0.0) + self.lift2.max(0.0);
        let slow = self.retract2.clamp(0.0, total);
        Move::from_stages(
            [(self.lift, self.up / 60.0), (self.lift2, self.up2 / 60.0)],
            [(total - slow, self.down / 60.0), (slow, self.down2 / 60.0)],
        )
    }

    /// The trip a layer record keeps from `at`, as the extended layer
    /// definition and the encrypted layer both lay it out.
    fn at(b: Bytes, at: usize, two_stage: bool) -> Result<Self> {
        let mut t = Self {
            lift: b.f32(at)?,
            up: b.f32(at + 4)?,
            down: b.f32(at + 16)?,
            ..Self::default()
        };
        if two_stage {
            t.lift2 = b.f32(at + 8)?;
            t.up2 = b.f32(at + 12)?;
            t.retract2 = b.f32(at + 20)?;
            t.down2 = b.f32(at + 24)?;
        }
        Ok(t)
    }
}

/// Light-off, or the rest before the cure and after the lift: the printer
/// uses one or the other, so the rests replace the light-off when set.
fn waits(s: &mut PrintSettings, light_off: f32, before_cure: f32, after_lift: f32) {
    if before_cure > 0.0 || after_lift > 0.0 {
        s.light_off_s = 0.0;
        s.rest_before_s = before_cure.max(0.0);
        s.rest_after_lift_s = after_lift.max(0.0);
    } else {
        s.light_off_s = light_off.max(0.0);
    }
}

/// The header fields every Chitu container shares, from `0x08` on.
struct Common {
    size: [f32; 3],
    width: u32,
    height: u32,
    large_preview: usize,
    table: usize,
    count: usize,
    small_preview: usize,
    params: usize,
    params_len: usize,
    level: u32,
    key: u32,
    slicer: usize,
    slicer_len: usize,
}

fn common(b: Bytes, s: &mut PrintSettings) -> Result<Common> {
    s.layer_mm = b.f32(0x20)?;
    s.exposure_s = b.f32(0x24)?;
    s.bottom_exposure_s = b.f32(0x28)?;
    s.light_off_s = b.f32(0x2C)?.max(0.0);
    s.bottom_layers = b.u32(0x30)?;
    let c = Common {
        size: [b.f32(0x08)?, b.f32(0x0C)?, b.f32(0x10)?],
        width: b.u32(0x34)?,
        height: b.u32(0x38)?,
        large_preview: b.u32(0x3C)? as usize,
        table: b.u32(0x40)? as usize,
        count: b.u32(0x44)? as usize,
        small_preview: b.u32(0x48)? as usize,
        params: b.u32(0x54)? as usize,
        params_len: b.u32(0x58)? as usize,
        level: b.u32(0x5C)?,
        key: b.u32(0x64).unwrap_or(0),
        slicer: b.u32(0x68).unwrap_or(0) as usize,
        slicer_len: b.u32(0x6C).unwrap_or(0) as usize,
    };
    check_screen(c.width, c.height, c.count)?;
    Ok(c)
}

pub(super) fn check_screen(width: u32, height: u32, count: usize) -> Result<()> {
    ensure!(
        width > 0 && height > 0 && width <= 1 << 16 && height <= 1 << 16,
        "the file gives a {width}×{height} screen"
    );
    ensure!(count > 0, "the file holds no layers");
    ensure!(count < 1_000_000, "the file claims {count} layers");
    Ok(())
}

/// The first lift stages, retract speed and bottom count of the print
/// parameters block.
fn print_params(b: Bytes, at: usize, s: &mut PrintSettings) -> Result<(Trip, Trip)> {
    let normal = Trip {
        lift: b.f32(at + 8)?,
        up: b.f32(at + 12)?,
        down: b.f32(at + 16)?,
        ..Trip::default()
    };
    let bottom = Trip {
        lift: b.f32(at)?,
        up: b.f32(at + 4)?,
        down: normal.down,
        ..Trip::default()
    };
    let bottom_layers = b.u32(at + 40)?;
    if bottom_layers > 0 {
        s.bottom_layers = bottom_layers;
    }
    Ok((bottom, normal))
}

/// Address of a layer's data: an offset within a 4 GiB page.
pub(super) fn address(low: u32, page: u32) -> usize {
    (page as u64 * (1u64 << 32) + low as u64) as usize
}

fn classic(b: Bytes, gktwo: bool) -> Result<Parts> {
    let version = b.u32(4)?;
    let mut s = base_settings();
    let c = common(b, &mut s)?;
    let defaults = Trip::of(s.layer_move(0));
    let (mut bottom, mut normal) = if c.params > 0 && c.params_len >= 44 {
        print_params(b, c.params, &mut s)?
    } else {
        (defaults, Trip::of(s.layer_move(s.bottom_layers)))
    };
    let mut printer = String::new();
    let mut per_layer = false;
    let mut level = c.level;
    let (mut before_cure, mut after_lift) = (0.0, 0.0);
    if c.slicer > 0 && c.slicer_len >= 64 {
        let q = c.slicer;
        if version >= 4 {
            bottom.lift2 = b.f32(q)?;
            bottom.up2 = b.f32(q + 4)?;
            normal.lift2 = b.f32(q + 8)?;
            normal.up2 = b.f32(q + 12)?;
            normal.retract2 = b.f32(q + 16)?;
            normal.down2 = b.f32(q + 20)?;
            after_lift = b.f32(q + 24)?;
            before_cure = b.f32(q + 52)?;
            after_lift = after_lift.max(b.f32(q + 56)?);
        }
        let (name_at, name_len) = (b.u32(q + 28)? as usize, b.u32(q + 32)? as usize);
        if name_at > 0 && name_len > 0 && name_len < 4096 {
            printer = b.text(name_at, name_len).unwrap_or_default();
        }
        per_layer = version >= 3 && b.u8(q + 39)? != 0;
        let aa = b.u32(q + 44)?;
        if aa > 0 {
            level = aa;
        }
        s.transition_layers = b.u32(q + 60)?.min(1000);
        if version >= 4 && c.slicer_len >= 68 {
            let v4 = b.u32(q + 64)? as usize;
            if v4 > 0 {
                bottom.down = b.f32(v4)?;
                bottom.down2 = b.f32(v4 + 4)?;
                bottom.retract2 = b.f32(v4 + 36)?;
                before_cure = before_cure.max(b.f32(v4 + 24)?);
                after_lift = after_lift.max(b.f32(v4 + 28)?);
                if version >= 5 {
                    let resin_at = b.u32(v4 + 80).unwrap_or(0) as usize;
                    if resin_at > 0 {
                        resin(b, resin_at, &mut s);
                    }
                }
            }
        }
    }
    if bottom.down <= 0.0 {
        bottom.down = normal.down;
    }
    let light_off = s.light_off_s;
    waits(&mut s, light_off, before_cure, after_lift);
    s.set_moves(bottom.motion(), normal.motion());
    s.anti_alias = anti_alias(level);

    // Each layer's place, time and data; from version 3 an extended record
    // with its own trip sits just before the data.
    let mut steps = Vec::with_capacity(c.count);
    let mut sources = Vec::with_capacity(c.count);
    for i in 0..c.count {
        let at = c
            .table
            .checked_add(i * 36)
            .context("layer table address overflows")?;
        let data = address(b.u32(at + 12)?, b.u32(at + 20)?);
        let len = b.u32(at + 16)? as usize;
        let mut motion = s.layer_move(i as u32);
        if per_layer && data >= 84 {
            let ex = data - 84;
            motion = Trip::at(b, ex + 40, version >= 4)?.motion();
        }
        steps.push(Step {
            z_top_mm: b.f32(at)?,
            exposure_s: b.f32(at + 4)?,
            motion,
        });
        sources.push((data, len));
    }
    let pixels = c.width as usize * c.height as usize;
    let decoded = decode_all(&sources, |i, &(at, len)| {
        let mut bytes = b.get(at, len)?.to_vec();
        ctb::xor_layer(c.key, i as u32, &mut bytes);
        rle7(&bytes, pixels)
    })?;
    let kind = if gktwo {
        "CTB v4 (GKtwo)".to_string()
    } else {
        format!("CTB v{version}")
    };
    Ok(Parts {
        format: PrintFormat::Ctb,
        kind,
        printer,
        size_mm: c.size,
        version: if gktwo { 4 } else { version.clamp(2, 5) },
        settings: s,
        width: c.width,
        height: c.height,
        steps,
        pixels: decoded,
        preview: preview(b, c.large_preview, 16).or_else(|| preview(b, c.small_preview, 16)),
    })
}

/// The resin block of version 5: its name and density.
fn resin(b: Bytes, at: usize, s: &mut PrintSettings) {
    let name_len = b.u32(at + 20).unwrap_or(0) as usize;
    let name_at = b.u32(at + 24).unwrap_or(0) as usize;
    if name_at > 0 && name_len > 0 && name_len < 4096 {
        s.resin = b.text(name_at, name_len).unwrap_or_default();
    }
    let density = b.f32(at + 32).unwrap_or(0.0);
    if (0.5..=3.0).contains(&density) {
        s.density_g_ml = density;
    }
}

fn encrypted(b: Bytes) -> Result<Parts> {
    let set_len = b.u32(4)? as usize;
    let set_at = b.u32(8)? as usize;
    let version = b.u32(16)?;
    ensure!(
        set_len >= ctb::ENC_SETTINGS && set_len.is_multiple_of(16) && set_len < 1 << 16,
        "the settings block is {set_len} bytes"
    );
    let mut plain = b.get(set_at, set_len)?.to_vec();
    ctb::cbc_decrypt(&mut plain);
    let p = Bytes(&plain);
    let mut s = base_settings();
    s.layer_mm = p.f32(36)?;
    s.exposure_s = p.f32(40)?;
    s.bottom_exposure_s = p.f32(44)?;
    let light_off = p.f32(48)?;
    s.bottom_layers = p.u32(52)?;
    let (width, height, count) = (p.u32(56)?, p.u32(60)?, p.u32(64)? as usize);
    check_screen(width, height, count)?;
    let size = [p.f32(12)?, p.f32(16)?, p.f32(20)?];
    let mut bottom = Trip {
        lift: p.f32(84)?,
        up: p.f32(88)?,
        lift2: p.f32(132)?,
        up2: p.f32(136)?,
        down: p.f32(192)?,
        retract2: p.f32(228)?,
        down2: p.f32(196)?,
    };
    let normal = Trip {
        lift: p.f32(92)?,
        up: p.f32(96)?,
        lift2: p.f32(140)?,
        up2: p.f32(144)?,
        down: p.f32(100)?,
        retract2: p.f32(148)?,
        down2: p.f32(152)?,
    };
    if bottom.down <= 0.0 {
        bottom.down = normal.down;
    }
    let key = p.u32(128)?;
    let after_lift = p.f32(156)?.max(p.f32(184)?).max(p.f32(220)?);
    let before_cure = p.f32(180)?.max(p.f32(216)?);
    waits(&mut s, light_off, before_cure, after_lift);
    s.set_moves(bottom.motion(), normal.motion());
    let (name_at, name_len) = (p.u32(160)? as usize, p.u32(164)? as usize);
    let printer = if name_at > 0 && name_len > 0 && name_len < 4096 {
        b.text(name_at, name_len).unwrap_or_default()
    } else {
        String::new()
    };
    let per_layer = p.u8(171)? != 0;
    s.anti_alias = anti_alias(p.u32(176)?);
    s.transition_layers = p.u32(188)?.min(1000);
    if version >= 5 && set_len >= 280 {
        let resin_at = p.u32(276)? as usize;
        if resin_at > 0 {
            resin(b, resin_at, &mut s);
        }
    }

    let pointers = p.u32(8)? as usize;
    let mut steps = Vec::with_capacity(count);
    let mut sources = Vec::with_capacity(count);
    for i in 0..count {
        let at = pointers
            .checked_add(i * 16)
            .context("layer pointer address overflows")?;
        let def = address(b.u32(at)?, b.u32(at + 4)?);
        let data = address(b.u32(def + 16)?, b.u32(def + 20)?);
        let len = b.u32(def + 24)? as usize;
        let motion = if per_layer {
            Trip::at(b, def + 40, true)?.motion()
        } else {
            s.layer_move(i as u32)
        };
        steps.push(Step {
            z_top_mm: b.f32(def + 4)?,
            exposure_s: b.f32(def + 8)?,
            motion,
        });
        sources.push((data, len));
    }
    let pixels = width as usize * height as usize;
    let decoded = decode_all(&sources, |i, &(at, len)| {
        let mut bytes = b.get(at, len)?.to_vec();
        ctb::xor_layer(key, i as u32, &mut bytes);
        rle7(&bytes, pixels)
    })?;
    let large = p.u32(68)? as usize;
    let small = p.u32(72)? as usize;
    Ok(Parts {
        format: PrintFormat::CtbEncrypted,
        kind: format!("encrypted CTB v{version}"),
        printer,
        size_mm: size,
        version: version.clamp(4, 5),
        settings: s,
        width,
        height,
        steps,
        pixels: decoded,
        preview: preview(b, large, 16).or_else(|| preview(b, small, 16)),
    })
}

fn cbddlp(b: Bytes, ext: &str) -> Result<Parts> {
    let version = b.u32(4)?;
    let mut s = base_settings();
    let c = common(b, &mut s)?;
    if version >= 2 && c.params > 0 && c.params_len >= 44 {
        let (bottom, normal) = print_params(b, c.params, &mut s)?;
        s.set_moves(bottom.motion(), normal.motion());
    }
    let planes = c.level.clamp(1, 16) as usize;
    s.anti_alias = anti_alias(planes as u32);
    let n = c.count;
    let mut steps = Vec::with_capacity(n);
    for i in 0..n {
        let at = c.table + i * 36;
        steps.push(Step {
            z_top_mm: b.f32(at)?,
            exposure_s: b.f32(at + 4)?,
            motion: s.layer_move(i as u32),
        });
    }
    // One table per bit plane, plane after plane.
    let layers: Vec<usize> = (0..n).collect();
    let (w, h) = (c.width as usize, c.height as usize);
    let decoded = decode_all(&layers, |_, &i| {
        let mut counts = vec![0u8; w * h];
        for plane in 0..planes {
            let at = c.table + (plane * n + i) * 36;
            let data = address(b.u32(at + 12)?, b.u32(at + 20)?);
            let len = b.u32(at + 16)? as usize;
            let mut p = 0usize;
            for &byte in b.get(data, len)? {
                let run = (byte & 0x7F) as usize;
                let end = (p + run).min(counts.len());
                if byte & 0x80 != 0 {
                    counts[p..end].iter_mut().for_each(|c| *c += 1);
                }
                p = end;
            }
        }
        let mut runs = Runs::new(w * h);
        let gray: Vec<u8> = counts
            .iter()
            .map(|&k| ((k as usize * 255 + planes / 2) / planes) as u8)
            .collect();
        runs.push_image(&gray);
        Ok(runs.finish())
    })?;
    let photon = ext == "photon";
    Ok(Parts {
        format: PrintFormat::Cbddlp,
        kind: if photon {
            format!("Photon (CBDDLP v{version})")
        } else {
            format!("CBDDLP v{version}")
        },
        printer: if photon {
            "Anycubic Photon".into()
        } else {
            String::new()
        },
        size_mm: c.size,
        version: version.clamp(1, 2),
        settings: s,
        width: c.width,
        height: c.height,
        steps,
        pixels: decoded,
        preview: preview(b, c.large_preview, 16).or_else(|| preview(b, c.small_preview, 16)),
    })
}

/// A layer of 7-bit gray runs. A byte with its top bit set is followed by
/// the run length in one to four bytes, the top bits of the first saying
/// how many.
pub(super) fn rle7(data: &[u8], pixels: usize) -> Result<Pixels> {
    let mut runs = Runs::new(pixels);
    let mut i = 0;
    let next = |i: &mut usize| -> Result<usize> {
        let v = *data.get(*i).context("a run ends early")?;
        *i += 1;
        Ok(v as usize)
    };
    while i < data.len() {
        let code = next(&mut i)? as u8;
        let v = code & 0x7F;
        let gray = if v == 0 { 0 } else { (v << 1) | (v & 1) };
        let len = if code & 0x80 == 0 {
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
        runs.push(gray, len);
    }
    Ok(runs.finish())
}

/// A preview record: width, height, data address and size, then 5-5-5
/// color runs. A color with bit 5 set repeats the count in the next word.
pub(super) fn preview(b: Bytes, at: usize, _record: usize) -> Option<Picture> {
    if at == 0 {
        return None;
    }
    let (w, h) = (b.u32(at).ok()?, b.u32(at + 4).ok()?);
    let (data_at, len) = (b.u32(at + 8).ok()? as usize, b.u32(at + 12).ok()? as usize);
    if w == 0 || h == 0 || w > 4096 || h > 4096 {
        return None;
    }
    let data = b.get(data_at, len).ok()?;
    let n = w as usize * h as usize;
    let mut words = Vec::with_capacity(n);
    let mut i = 0;
    while i + 1 < data.len() && words.len() < n {
        let v = u16::from_le_bytes([data[i], data[i + 1]]);
        i += 2;
        let mut count = 1;
        if v & 0x20 != 0 && i + 1 < data.len() {
            count += (u16::from_le_bytes([data[i], data[i + 1]]) & 0x0FFF) as usize;
            i += 2;
        }
        let color = v & !0x20;
        words.extend(std::iter::repeat_n(color, count.min(n - words.len())));
    }
    picture_565(&words, w, h)
}
