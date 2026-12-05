//! Anet N4 (`.n4`) and N7 (`.n7`) files, version 3.
//!
//! Big-endian: the version, job name and description as UTF-16 strings
//! behind their byte lengths, the pixel size and layer height as doubles,
//! whole-second exposures and whole-millimetre lift, a 260×140 preview as
//! a 16-bit BMP, the resin volume in microlitres, the print time and the
//! layer count. Then every layer: its lit pixel count, bounds and bit
//! count, and its bits: width and height in 16 bits each, the first
//! pixel's colour, then runs of alternating colour, each a 5-bit width `k`
//! and the length in `k + 1` bits. Bits fill each byte from its lowest
//! bit; each field is written from its highest bit. The file ends with a
//! zero support count. The format holds no gray, so a pixel prints when it
//! is at least half lit.
//!
//! Layout as documented by UVtools.

use crate::printer::{Machine, PrintSettings};
use crate::slice::{Slice, rle_bounds_from, rle_runs};
use crate::thumbs;
use rayon::prelude::*;
use std::io::{self, BufWriter, Write};
use std::path::Path;

pub const EXTENSIONS: [&str; 2] = ["n4", "n7"];
const VERSION: &str = "3";
const PREVIEW: (u32, u32) = (260, 140);
/// The 16-bit BMP header (5-6-5 bit fields) the printer's own slicer
/// writes in front of the preview pixels, size fields and all.
const BMP_HEADER: [u8; 66] = [
    66, 77, 162, 4, 0, 0, 0, 0, 0, 0, 66, 0, 0, 0, 40, 0, 0, 0, 4, 1, 0, 0, 140, 0, 0, 0, 1, 0, 16,
    0, 3, 0, 0, 0, 96, 4, 0, 0, 18, 11, 0, 0, 18, 11, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 248, 0, 0,
    224, 7, 0, 0, 31, 0, 0, 0,
];
/// The gray from which a pixel prints.
const LIT: u8 = 128;

pub fn write_anet(
    path: &Path,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
) -> io::Result<()> {
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Amber")
        .to_string();
    let file = std::fs::File::create(path)?;
    let mut out = BufWriter::with_capacity(1 << 20, file);
    encode_into(&mut out, slice, machine, settings, &name)?;
    out.flush()
}

pub fn encode_anet(
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    name: &str,
) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    encode_into(&mut out, slice, machine, settings, name)?;
    Ok(out)
}

/// A bit stream filling each byte from its lowest bit.
#[derive(Default)]
struct Bits {
    out: Vec<u8>,
    acc: u64,
    pending: u32,
    total: u64,
}

impl Bits {
    /// The low `count` bits of `value`, highest first.
    fn put(&mut self, value: u32, count: u32) {
        debug_assert!((1..=32).contains(&count));
        let mirrored = (value.reverse_bits() >> (32 - count)) as u64;
        self.acc |= mirrored << self.pending;
        self.pending += count;
        self.total += count as u64;
        while self.pending >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.pending -= 8;
        }
    }

    fn finish(mut self) -> (Vec<u8>, u64) {
        if self.pending > 0 {
            self.out.push(self.acc as u8);
        }
        (self.out, self.total)
    }
}

/// A run: the width of its length less one, then the length in one bit
/// more than that.
fn put_run(bits: &mut Bits, len: usize) {
    let k = if len <= 1 {
        0
    } else {
        usize::BITS - (len - 1).leading_zeros()
    };
    bits.put(k, 5);
    bits.put(len as u32, k + 1);
}

/// One layer's bits, their count, and how many pixels print.
pub(crate) fn encode_layer(rle: &[u8], width: u32, height: u32) -> (Vec<u8>, u64, u32) {
    let n = width as usize * height as usize;
    let mut bits = Bits::default();
    bits.put(width, 16);
    bits.put(height, 16);
    let mut run: Option<(bool, usize)> = None;
    let mut lit = 0usize;
    let mut p = 0usize;
    let pixels = rle_runs(rle)
        .map(|(gray, len)| (gray >= LIT, len))
        .chain(std::iter::once((false, usize::MAX)));
    for (on, len) in pixels {
        // Pad a short layer with dark pixels; drop anything past the end.
        let len = len.min(n - p);
        if len == 0 {
            continue;
        }
        p += len;
        if on {
            lit += len;
        }
        run = match run {
            Some((c, l)) if c == on => Some((c, l + len)),
            Some((_, l)) => {
                put_run(&mut bits, l);
                Some((on, len))
            }
            None => {
                bits.put(on as u32, 1);
                Some((on, len))
            }
        };
    }
    if let Some((_, l)) = run {
        put_run(&mut bits, l);
    }
    let (data, total) = bits.finish();
    (data, total, lit as u32)
}

/// The preview as the printer's 16-bit BMP: top row first, blue in the
/// high bits.
fn preview(slice: &Slice) -> Vec<u8> {
    let (w, h) = PREVIEW;
    let mut out = BMP_HEADER.to_vec();
    for [r, g, b] in thumbs::fit_rgb(&slice.thumbnail, 224, 168, w, h) {
        let v = ((b as u16 >> 3) << 11) | ((g as u16 >> 2) << 5) | (r as u16 >> 3);
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

fn utf16(h: &mut Vec<u8>, s: &str) {
    let units: Vec<u16> = s.encode_utf16().collect();
    h.extend_from_slice(&(units.len() as i32 * 2).to_be_bytes());
    for u in units {
        h.extend_from_slice(&u.to_be_bytes());
    }
}

fn encode_into<W: Write>(
    w: &mut W,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    name: &str,
) -> io::Result<()> {
    let n = slice.layers.len();
    if n == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "nothing to export",
        ));
    }
    let s = settings.sanitized();
    let round = |v: f64, places: i32| {
        let k = 10f64.powi(places);
        (v * k).round() / k
    };
    let whole = |v: f32| v.round().max(1.0) as u32;

    let mut h = Vec::new();
    utf16(&mut h, VERSION);
    utf16(&mut h, name);
    // Firmware 1.65 crashes on a description.
    utf16(&mut h, "");
    h.extend_from_slice(&round(machine.pixel_mm() as f64, 5).to_be_bytes());
    h.extend_from_slice(&round(s.layer_mm as f64, 4).to_be_bytes());
    let preview = preview(slice);
    for v in [
        0, // extra base layers: unused
        0,
        whole(s.exposure_s),
        whole(s.bottom_exposure_s),
        s.bottom_layers,
        whole(s.lift_speed),
        whole(s.lift_mm),
        PREVIEW.0,
        PREVIEW.1,
        preview.len() as u32,
    ] {
        h.extend_from_slice(&v.to_be_bytes());
    }
    h.extend_from_slice(&preview);
    h.extend_from_slice(&round(slice.cured_ml as f64 * 1000.0, 3).to_be_bytes());
    h.extend_from_slice(&slice.seconds.to_be_bytes());
    h.extend_from_slice(&(n as u32).to_be_bytes());
    w.write_all(&h)?;

    let (width, height) = (slice.width, slice.height);
    let batch = (rayon::current_num_threads() * 4).max(8);
    for start in (0..n).step_by(batch) {
        let end = (start + batch).min(n);
        let layers: Vec<_> = slice.layers[start..end]
            .par_iter()
            .map(|layer| {
                let (data, bit_count, lit) = encode_layer(&layer.rle, width, height);
                let bounds = rle_bounds_from(&layer.rle, width, LIT).unwrap_or([0; 4]);
                (data, bit_count, lit, bounds)
            })
            .collect();
        for (data, bit_count, lit, bounds) in layers {
            let bit_count = u32::try_from(bit_count).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "layer too large for the format")
            })?;
            let mut def = Vec::with_capacity(24);
            def.extend_from_slice(&lit.to_be_bytes());
            for v in bounds {
                def.extend_from_slice(&(v as i32).to_be_bytes());
            }
            def.extend_from_slice(&bit_count.to_be_bytes());
            w.write_all(&def)?;
            w.write_all(&data)?;
        }
    }
    // No supports.
    w.write_all(&[0; 4])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctb::tests::{pw0, sample_slice};

    /// The reader's side: bits from each byte's lowest, fields highest first.
    fn decode(data: &[u8], bit_count: u64) -> (u32, u32, Vec<bool>) {
        let get = |pos: u64, count: u64| -> u32 {
            assert!(pos + count <= bit_count);
            (pos..pos + count).fold(0, |v, i| {
                (v << 1) | ((data[(i >> 3) as usize] >> (i & 7)) & 1) as u32
            })
        };
        let (w, h) = (get(0, 16), get(16, 16));
        let mut on = get(32, 1) == 1;
        let mut pos = 33;
        let mut out = Vec::new();
        while out.len() < (w * h) as usize {
            let k = get(pos, 5) as u64;
            let len = get(pos + 5, k + 1) as usize;
            assert!(len > 0);
            pos += k + 6;
            out.extend(std::iter::repeat_n(on, len));
            on = !on;
        }
        assert_eq!(pos, bit_count);
        assert_eq!(data.len() as u64, bit_count.div_ceil(8));
        (w, h, out)
    }

    #[test]
    fn layers_round_trip_through_the_reader() {
        let (slice, images) = sample_slice();
        let mut m = Machine::from_profile(crate::catalog::find("anet-n4").unwrap());
        m.res_x = 64;
        m.res_y = 40;
        let bytes = encode_anet(&slice, m, &PrintSettings::default(), "Benchy").unwrap();
        let be32 = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
        assert_eq!(be32(0), 2);
        assert_eq!(&bytes[4..6], &[0, b'3']);
        assert_eq!(be32(6), 12);
        assert_eq!(&bytes[10..12], &[0, b'B']);
        let mut at = 10 + 12;
        assert_eq!(be32(at), 0);
        at += 4;
        let pixel = f64::from_be_bytes(bytes[at..at + 8].try_into().unwrap());
        assert_eq!(pixel, 0.04725);
        at += 16 + 7 * 4;
        assert_eq!(
            (be32(at), be32(at + 4), be32(at + 8)),
            (260, 140, 66 + 260 * 140 * 2)
        );
        at += 12;
        assert_eq!(&bytes[at..at + 2], b"BM");
        at += 66 + 260 * 140 * 2 + 8 + 4;
        assert_eq!(be32(at) as usize, images.len());
        at += 4;
        for img in &images {
            let lit = be32(at);
            let bounds: Vec<u32> = (0..4).map(|k| be32(at + 4 + 4 * k)).collect();
            let bit_count = be32(at + 20) as u64;
            at += 24;
            let size = bit_count.div_ceil(8) as usize;
            let (w, h, got) = decode(&bytes[at..at + size], bit_count);
            assert_eq!((w, h), (64, 40));
            let want: Vec<bool> = img.iter().map(|&g| g >= LIT).collect();
            assert_eq!(got, want);
            assert_eq!(lit as usize, want.iter().filter(|&&b| b).count());
            let xs = (0..64 * 40).filter(|&i| want[i]).map(|i| (i % 64) as u32);
            assert_eq!(bounds[0], xs.clone().min().unwrap());
            assert_eq!(bounds[2], xs.max().unwrap());
            at += size;
        }
        assert_eq!(&bytes[at..], &[0; 4]);
    }

    #[test]
    fn run_lengths_take_one_bit_more_than_their_width() {
        let mut bits = Bits::default();
        for len in [1usize, 2, 3, 4, 5, 1 << 20] {
            put_run(&mut bits, len);
        }
        let (data, total) = bits.finish();
        // 6 bits for 1; 7 for 2; 8 for 3 and 4; 9 for 5; 26 for 2^20.
        assert_eq!(total, 6 + 7 + 8 + 8 + 9 + 26);
        // The first run: width 0, then a single 1 bit.
        assert_eq!(data[0] & 0x3F, 0b10_0000);
        let full = vec![255u8; 3 * 2];
        let (data, total, lit) = encode_layer(&pw0(&full), 3, 2);
        assert_eq!(lit, 6);
        assert_eq!(total, 33 + 5 + 4);
        let _ = data;
    }
}
