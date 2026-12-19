//! Peopoly `.osf` (Phenom Forge, Phenom XXL V2), version 4.
//!
//! Big-endian throughout: a 7-byte header whose length field covers the
//! previews and settings, four RGB565 previews (148×80, 300×140, 208×116,
//! 404×240) each behind a 24-bit length, a 126-byte settings block, then
//! every layer as a marker, a run count, its first lit row and the runs.
//! A run byte is the gray with its lowest bit marking a length that
//! follows (1 to 4 bytes, the top bits saying how many). Runs start at the
//! first lit row and end with the row of the last lit pixel.
//!
//! Layout as documented by UVtools.

use crate::printer::{Machine, PrintSettings};
use crate::slice::{Slice, rle_bounds, rle_runs};
use crate::thumbs;
use rayon::prelude::*;
use std::io::{self, BufWriter, Write};
use std::path::Path;

const VERSION: u16 = 4;
const SETTINGS: usize = 126;
const PREVIEWS: [(u32, u32); 4] = [(148, 80), (300, 140), (208, 116), (404, 240)];
const LAYER_MARK: u16 = 0x0D0A;

pub fn write_osf(
    path: &Path,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
) -> io::Result<()> {
    let file = std::fs::File::create(path)?;
    let mut out = BufWriter::with_capacity(1 << 20, file);
    encode_into(&mut out, slice, machine, settings)?;
    out.flush()
}

pub fn encode_osf(
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    encode_into(&mut out, slice, machine, settings)?;
    Ok(out)
}

/// Big-endian field writer.
struct Be(Vec<u8>);

impl Be {
    fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }
    fn u16(&mut self, v: u16) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    fn u24(&mut self, v: u32) -> &mut Self {
        self.0
            .extend_from_slice(&v.min(0xFF_FFFF).to_be_bytes()[1..]);
        self
    }
    fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
}

fn hundredths(seconds: f32) -> u32 {
    (seconds.max(0.0) * 100.0).round() as u32
}

fn thousandths(mm: f32) -> u32 {
    (mm.max(0.0) * 1000.0).round() as u32
}

fn per_minute(mm_s: f32) -> u16 {
    (mm_s.max(0.0) * 60.0).round().min(u16::MAX as f32) as u16
}

fn push_run(out: &mut Vec<u8>, gray: u8, n: usize) -> u32 {
    if n == 0 {
        return 0;
    }
    if n == 1 {
        out.push(gray & 0xFE);
        return 1;
    }
    out.push(gray | 0x01);
    let n = n as u32;
    if n <= 0x7F {
        out.push(n as u8);
    } else if n <= 0x3FFF {
        out.extend_from_slice(&[(n >> 8) as u8 | 0x80, n as u8]);
    } else if n <= 0x1F_FFFF {
        out.extend_from_slice(&[(n >> 16) as u8 | 0xC0, (n >> 8) as u8, n as u8]);
    } else {
        // Longer than 0x0FFF_FFFF does not fit; no screen is that large.
        let n = n.min(0x0FFF_FFFF);
        out.extend_from_slice(&[
            (n >> 24) as u8 | 0xE0,
            (n >> 16) as u8,
            (n >> 8) as u8,
            n as u8,
        ]);
    }
    1
}

/// One layer: its first lit row, run count and runs. An empty layer has no
/// runs.
pub(crate) fn encode_layer(rle: &[u8], width: u32) -> (u16, u32, Vec<u8>) {
    let w = width as usize;
    let Some([_, y0, _, _]) = rle_bounds(rle, width) else {
        return (0, 0, Vec::new());
    };
    // Last lit pixel.
    let mut last = 0usize;
    let mut p = 0usize;
    for (gray, len) in rle_runs(rle) {
        if gray != 0 {
            last = p + len - 1;
        }
        p += len;
    }
    let start = y0 as usize * w;
    let end = (last / w + 1) * w;
    let mut out = Vec::new();
    let mut lines = 0;
    let mut run: Option<(u8, usize)> = None;
    let mut p = 0usize;
    for (gray, len) in rle_runs(rle) {
        let (a, b) = (p.max(start), (p + len).min(end));
        p += len;
        if a >= b {
            if p >= end {
                break;
            }
            continue;
        }
        let take = b - a;
        run = match run {
            Some((g, n)) if g == gray => Some((g, n + take)),
            Some((g, n)) => {
                lines += push_run(&mut out, g, n);
                Some((gray, take))
            }
            None => Some((gray, take)),
        };
    }
    if let Some((g, n)) = run {
        lines += push_run(&mut out, g, n);
    }
    (y0 as u16, lines, out)
}

fn encode_into<W: Write>(
    w: &mut W,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
) -> io::Result<()> {
    let n = slice.layers.len();
    if n == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "nothing to export",
        ));
    }
    if machine.res_x > u16::MAX as u32 || machine.res_y > u16::MAX as u32 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "OSF stores the resolution in 16 bits",
        ));
    }
    let s = settings.sanitized().one_stage();
    let previews: Vec<Vec<u8>> = PREVIEWS
        .iter()
        .map(|&(pw, ph)| {
            slice
                .thumbnail
                .fit(pw, ph)
                .into_iter()
                .flat_map(|px| thumbs::rgb565(px).to_le_bytes())
                .collect()
        })
        .collect();
    let header_len =
        7 + SETTINGS + 3 * PREVIEWS.len() + previews.iter().map(Vec::len).sum::<usize>();

    let mut head = Be(Vec::new());
    head.u32(header_len as u32).u16(VERSION).u8(2);
    for p in &previews {
        head.u24(p.len() as u32);
        head.0.extend_from_slice(p);
    }
    w.write_all(&head.0)?;

    let pixel_um = machine.pixel_mm().max(machine.pixel_mm_y()) * 1000.0;
    let mirror = match (machine.mirror_x, machine.mirror_y) {
        (false, false) => 0,
        (true, false) => 1,
        (false, true) => 2,
        (true, true) => 3,
    };
    let before_cure = hundredths(s.light_off_s + s.rest_before_s);
    let after_lift = hundredths(s.rest_after_lift_s);
    let transition_step = if s.transition_layers > 0 {
        hundredths(
            ((s.bottom_exposure_s - s.exposure_s) / (s.transition_layers as f32 + 1.0)).max(0.0),
        )
    } else {
        0
    };
    let mut set = Be(Vec::with_capacity(SETTINGS));
    set.u16(machine.res_x as u16)
        .u16(machine.res_y as u16)
        .u16((pixel_um * 100.0).round().min(u16::MAX as f32) as u16)
        .u8(mirror)
        .u8(s.light_pwm(true) as u8)
        .u8(s.light_pwm(false) as u8)
        .u8(u8::from(s.anti_alias > 1))
        .u8(0)
        .u8(0)
        .u32(n as u32)
        .u16(1)
        .u32(n as u32 - 1)
        .u24((s.layer_mm * 100_000.0).round() as u32)
        .u8(s.bottom_layers.min(255) as u8)
        .u24(hundredths(s.exposure_s))
        .u24(hundredths(s.bottom_exposure_s))
        .u24(50)
        .u24(50)
        .u8(s.transition_layers.min(255) as u8)
        .u8(0)
        .u24(transition_step)
        .u24(0)
        .u24(after_lift)
        .u24(before_cure)
        // Lift and retract in one stage each: the slow part is the whole
        // lift, nothing is left for the fast part, and the retract is all
        // fast.
        .u24(thousandths(s.bottom_lift_mm))
        .u24(thousandths(s.bottom_lift_mm))
        .u24(thousandths(s.lift_mm))
        .u24(thousandths(s.lift_mm))
        .u24(0)
        .u24(thousandths(s.bottom_lift_mm))
        .u24(0)
        .u24(thousandths(s.lift_mm))
        .u8(0);
    for (start, slow, fast) in [
        (
            80,
            per_minute(s.bottom_lift_speed),
            per_minute(s.bottom_lift_speed),
        ),
        (80, per_minute(s.lift_speed), per_minute(s.lift_speed)),
        (
            80,
            per_minute(s.bottom_retract_speed),
            per_minute(s.bottom_retract_speed),
        ),
        (80, per_minute(s.retract_speed), per_minute(s.retract_speed)),
    ] {
        set.u16(start).u16(slow).u16(fast).u8(5);
    }
    for _ in 0..4 {
        set.u16(7).u8(5);
    }
    set.u16(0)
        .u16(after_lift.min(u16::MAX as u32) as u16)
        .u16(before_cure.min(u16::MAX as u32) as u16)
        .u16(0)
        .u8(0);
    debug_assert_eq!(set.0.len(), SETTINGS);
    w.write_all(&set.0)?;

    let batch = (rayon::current_num_threads() * 4).max(8);
    for start in (0..n).step_by(batch) {
        let end = (start + batch).min(n);
        let encoded: Vec<(u16, u32, Vec<u8>)> = slice.layers[start..end]
            .par_iter()
            .map(|layer| encode_layer(&layer.rle, slice.width))
            .collect();
        for (start_y, lines, data) in encoded {
            let mut def = Be(Vec::with_capacity(8));
            def.u16(LAYER_MARK).u32(lines).u16(start_y);
            w.write_all(&def.0)?;
            w.write_all(&data)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctb::tests::sample_slice;

    /// Reader for one layer, after UVtools' decoder.
    fn decode(data: &[u8], lines: u32, start_y: u16, w: usize, h: usize) -> Vec<u8> {
        let mut out = vec![0u8; w * h];
        let mut p = start_y as usize * w;
        let mut i = 0;
        let mut runs = 0;
        while i < data.len() {
            let mut code = data[i];
            i += 1;
            let mut len = 1usize;
            if code & 1 == 1 {
                code &= 0xFE;
                let b = data[i] as usize;
                i += 1;
                len = if b & 0x80 == 0 {
                    b
                } else if b & 0xC0 == 0x80 {
                    i += 1;
                    ((b & 0x3F) << 8) | data[i - 1] as usize
                } else if b & 0xE0 == 0xC0 {
                    i += 2;
                    ((b & 0x1F) << 16) | (data[i - 2] as usize) << 8 | data[i - 1] as usize
                } else {
                    i += 3;
                    ((b & 0x0F) << 24)
                        | (data[i - 3] as usize) << 16
                        | (data[i - 2] as usize) << 8
                        | data[i - 1] as usize
                };
            }
            let gray = if code != 0 { code | 1 } else { 0 };
            out[p..p + len].fill(gray);
            p += len;
            runs += 1;
        }
        assert_eq!(runs, lines);
        assert_eq!(p % w, 0, "runs end at a row end");
        out
    }

    #[test]
    fn light_power_goes_in_the_settings() {
        let (slice, _) = sample_slice();
        let mut m = Machine::from_profile(crate::catalog::find("peopoly-phenom-forge").unwrap());
        m.res_x = 64;
        m.res_y = 40;
        let s = PrintSettings {
            bottom_layers: 1,
            light_off_s: 0.5,
            rest_before_s: 1.0,
            bottom_rest_before_s: 20.0,
            bottom_rest_height_mm: 0.0,
            light_pwm_pct: 75,
            bottom_light_pwm_pct: 60,
            ..PrintSettings::default()
        };
        let bytes = encode_osf(&slice, m, &s).unwrap();
        let header_len = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
        let set = header_len - SETTINGS;
        assert_eq!(u16::from_be_bytes([bytes[set], bytes[set + 1]]), 64);
        // Bottom, then normal, one byte each after the mirror byte.
        assert_eq!((bytes[set + 7], bytes[set + 8]), (153, 191));
    }

    #[test]
    fn layers_round_trip_through_the_reader() {
        let (slice, images) = sample_slice();
        let mut m = Machine::from_profile(crate::catalog::find("peopoly-phenom-forge").unwrap());
        m.res_x = 64;
        m.res_y = 40;
        let bytes = encode_osf(&slice, m, &PrintSettings::default()).unwrap();
        let header_len = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
        assert_eq!(
            header_len,
            7 + SETTINGS + 12 + 2 * (148 * 80 + 300 * 140 + 208 * 116 + 404 * 240)
        );
        assert_eq!(u16::from_be_bytes([bytes[4], bytes[5]]), 4);
        let mut at = header_len;
        let settings = &bytes[at - SETTINGS..at];
        assert_eq!(u16::from_be_bytes([settings[0], settings[1]]), 64);
        assert_eq!(u32::from_be_bytes(settings[12..16].try_into().unwrap()), 3);
        for img in &images {
            assert_eq!(u16::from_be_bytes([bytes[at], bytes[at + 1]]), LAYER_MARK);
            let lines = u32::from_be_bytes(bytes[at + 2..at + 6].try_into().unwrap());
            let start_y = u16::from_be_bytes([bytes[at + 6], bytes[at + 7]]);
            at += 8;
            // Find this layer's end by decoding run headers.
            let mut i = at;
            for _ in 0..lines {
                let code = bytes[i];
                i += 1;
                if code & 1 == 1 {
                    let b = bytes[i];
                    i += 1 + match b {
                        b if b & 0x80 == 0 => 0,
                        b if b & 0xC0 == 0x80 => 1,
                        b if b & 0xE0 == 0xC0 => 2,
                        _ => 3,
                    };
                }
            }
            let got = decode(&bytes[at..i], lines, start_y, 64, 40);
            let want: Vec<u8> = img
                .iter()
                .map(|&g| if g & 0xFE != 0 { g | 1 } else { 0 })
                .collect();
            assert_eq!(got, want);
            at = i;
        }
        assert_eq!(at, bytes.len());
    }

    #[test]
    fn long_runs_use_longer_lengths() {
        for (n, bytes) in [
            (2usize, 2usize),
            (0x7F, 2),
            (0x80, 3),
            (0x3FFF, 3),
            (0x4000, 4),
            (0x20_0000, 5),
        ] {
            let mut out = Vec::new();
            push_run(&mut out, 0xFF, n);
            assert_eq!(out.len(), bytes, "{n}");
        }
        let mut out = Vec::new();
        push_run(&mut out, 0xFF, 1);
        assert_eq!(out, [0xFE]);
    }
}
