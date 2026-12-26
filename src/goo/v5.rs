//! GOO version 5.1, for the Elegoo Jupiter 2.
//!
//! The header is version 3's with its numbers little-endian, then a byte for
//! the images to a layer (2: the screen's left and right halves), where
//! three tables start, and the bits of gray to a pixel (3). The tables give
//! the place and size of each layer's settings, of each image, and of the
//! resin's entry. All settings come before all images, and an MD5 of the
//! file, in hex, ends it.
//!
//! An image's bytes: `00 nnn ggg` is `n` pixels (1 to 7) of gray `g`;
//! `01 ss llll` goes on with the last gray for `l + 1` pixels, the length's
//! higher bits in the `s` bytes after it, lowest first; `10 dddddd` is one
//! pixel `d - 32` grays up from the last.
//!
//! Layout as described by SoulCrafted's `sc-sla-formats` (Apache-2.0).

use super::{DELIMITER, Fields, HEADER, LAYER_MAGIC, header, layer_settings};
use crate::printer::{Machine, PrintSettings};
use crate::slice::{Slice, rle_runs};
use md5::{Digest, Md5};
use rayon::prelude::*;
use std::io::{self, Write};

pub(super) const VERSION: &[u8; 4] = b"V5.1";
/// What follows the common fields: the count of images, three addresses,
/// the supports' anti-aliasing and the bits of gray.
pub(crate) const TAIL: usize = 15;
/// A layer's settings, which here do not say how long its image is.
const SETTINGS: usize = 66;
const RESIN: usize = 142;
/// How each table starts.
pub(crate) const TABLES: [u8; 3] = [0xA1, 0xA2, 0xA3];

/// The program, printer and profile a file names. The Jupiter 2 turned away
/// a file with other names than those Elegoo's own slicer writes, and which
/// of them it looks at is not known.
pub(super) fn names(machine: Machine) -> [String; 3] {
    [
        "ELEGOO SatelLite".into(),
        machine.name.replacen("Elegoo", "ELEGOO", 1),
        "Normal".into(),
    ]
}

pub(super) fn encode_into<W: Write>(
    w: &mut W,
    slice: &Slice,
    machine: Machine,
    s: &PrintSettings,
) -> io::Result<()> {
    let refuse = |why: &str| Err(io::Error::new(io::ErrorKind::InvalidData, why));
    if slice.width % 2 != 0 {
        return refuse("a version 5 .goo file needs an even number of pixels across");
    }
    let half = slice.width as usize / 2;
    let rows = slice.height as usize;
    let n = slice.layers.len();
    // How long the images are has to be known before any is written.
    let sizes: Vec<[usize; 2]> = slice
        .layers
        .par_iter()
        .map(|layer| encode_halves(rle_runs(&layer.rle), half, rows).map(|h| h.len()))
        .collect();

    let tables = HEADER + TAIL;
    let layer_table = 1 + 8 * n;
    let image_table = 1 + 16 * n;
    let resin_table = 1 + 4 + 8;
    let settings_at = tables + layer_table + image_table + resin_table;
    let images_at = settings_at + SETTINGS * n;
    let resin_at = images_at + sizes.iter().flatten().sum::<usize>();
    if u32::try_from(resin_at + RESIN).is_err() {
        return refuse("too much for a .goo file, which holds 4 GB");
    }

    let mut out = Hashing {
        to: w,
        md5: Md5::new(),
    };
    let size = [slice.width as u16, slice.height as u16];
    let mut h = header(slice, machine, s, size, true);
    debug_assert_eq!(h.out.len(), HEADER);
    h.u8(2)
        .u32(tables as u32)
        .u32((tables + layer_table) as u32)
        .u32((tables + layer_table + image_table) as u32)
        .u8(0)
        .u8(3);
    h.u8(TABLES[0]);
    for i in 0..n {
        h.u32((settings_at + SETTINGS * i) as u32)
            .u32(SETTINGS as u32);
    }
    h.u8(TABLES[1]);
    let mut at = images_at;
    for size in sizes.iter().flatten() {
        h.u32(at as u32).u32(*size as u32);
        at += size;
    }
    h.u8(TABLES[2])
        .u32(1)
        .u32(resin_at as u32)
        .u32(RESIN as u32);
    out.write_all(&h.out)?;

    let mut d = Fields::new(SETTINGS * n, true);
    for layer in &slice.layers {
        layer_settings(&mut d, slice, layer, machine, s);
    }
    debug_assert_eq!(d.out.len(), SETTINGS * n);
    out.write_all(&d.out)?;

    let batch = (rayon::current_num_threads() * 4).max(8);
    for layers in slice.layers.chunks(batch) {
        let images: Vec<[Vec<u8>; 2]> = layers
            .par_iter()
            .map(|layer| encode_halves(rle_runs(&layer.rle), half, rows))
            .collect();
        for image in images.iter().flatten() {
            out.write_all(image)?;
        }
    }

    let [_, _, profile] = names(machine);
    let mut resin = Fields::new(RESIN, true);
    resin
        .u8(0x66)
        .text(&profile, 128)
        .bytes(&[0; 3])
        .f32(s.density_g_ml)
        .f32(0.0)
        .bytes(&DELIMITER);
    debug_assert_eq!(resin.out.len(), RESIN);
    out.write_all(&resin.out)?;
    let Hashing { to, md5 } = out;
    to.write_all(crate::remote::hex(&md5.finalize()).as_bytes())
}

/// Passes on what is written, and sums it up.
struct Hashing<'a, W> {
    to: &'a mut W,
    md5: Md5,
}

impl<W: Write> Write for Hashing<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = self.to.write(bytes)?;
        self.md5.update(&bytes[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.to.flush()
    }
}

/// The nearest of the eight grays.
fn level(gray: u8) -> u8 {
    ((u16::from(gray) * 7 + 127) / 255) as u8
}

/// A layer's left and right halves, each an image of its own.
fn encode_halves(
    runs: impl Iterator<Item = (u8, usize)>,
    half: usize,
    rows: usize,
) -> [Vec<u8>; 2] {
    let mut images = [Image::new(), Image::new()];
    let total = 2 * half * rows;
    let mut at = 0;
    let mut put = |gray: u8, mut len: usize| {
        // Turn about at every half row.
        while len > 0 {
            let take = len.min(half - at % half);
            images[at / half % 2].push(gray, take);
            at += take;
            len -= take;
        }
        at
    };
    let mut seen = 0;
    for (gray, len) in runs {
        seen = put(level(gray), len.min(total - seen));
    }
    put(0, total - seen);
    images.map(Image::finish)
}

struct Image {
    out: Vec<u8>,
    /// The gray of the pixel last written.
    last: u8,
    run: (u8, usize),
}

impl Image {
    fn new() -> Self {
        Self {
            out: vec![LAYER_MAGIC],
            last: 0,
            run: (0, 0),
        }
    }

    fn push(&mut self, gray: u8, len: usize) {
        if gray != self.run.0 {
            self.write_run();
            self.run = (gray, 0);
        }
        self.run.1 += len;
    }

    fn write_run(&mut self) {
        let (gray, mut len) = self.run;
        if len == 0 {
            return;
        }
        if gray != self.last {
            if (2..=7).contains(&len) {
                self.out.push((len as u8) << 3 | gray);
                len = 0;
            } else {
                self.out.push(0b1010_0000 + gray - self.last);
                len -= 1;
            }
            self.last = gray;
        }
        const MOST: usize = 1 << 28;
        while len > 0 {
            let take = len.min(MOST);
            let long = take - 1;
            let more: usize = match long {
                0..=0xF => 0,
                0x10..=0xFFF => 1,
                0x1000..=0xF_FFFF => 2,
                _ => 3,
            };
            self.out
                .push(0b0100_0000 | (more as u8) << 4 | (long & 0xF) as u8);
            self.out
                .extend_from_slice(&(long >> 4).to_le_bytes()[..more]);
            len -= take;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        self.write_run();
        let sum = self.out[1..].iter().fold(0u8, |a, &b| a.wrapping_add(b));
        self.out.push(!sum);
        self.out.extend_from_slice(&DELIMITER);
        self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctb::tests::sample_slice;

    #[test]
    fn grays_go_to_the_nearest_of_eight() {
        assert_eq!(
            [0, 18, 19, 127, 128, 236, 237, 255].map(level),
            [0, 0, 1, 3, 4, 6, 7, 7]
        );
    }

    #[test]
    fn runs_are_written_as_the_format_says() {
        // Two rows of 2 × 20 pixels: black, then five of the lightest gray
        // on the left; one gray 2 pixel and 19 more on the right.
        let runs = [(0u8, 15usize), (255, 5), (73, 20), (0, 40)];
        let [left, right] = encode_halves(runs.into_iter(), 20, 2);
        let body = [0b0100_1110, 0b0010_1111, 0b1010_0000 - 7, 0b0101_0010, 1];
        assert_eq!(left[..6], [&[0x55u8][..], &body].concat());
        let sum = body.iter().fold(0u8, |a, b| a.wrapping_add(*b));
        assert_eq!(left[6..], [!sum, 0x0D, 0x0A]);
        assert_eq!(right[1..5], [0b1010_0010, 0b0101_0010, 1, 0b1010_0000 - 2]);
    }

    #[test]
    fn the_file_is_laid_out_as_its_tables_say() {
        let (slice, _) = sample_slice();
        let mut m = Machine::from_profile(crate::catalog::find("elegoo-jupiter-2").unwrap());
        assert_eq!(m.goo_version, 51);
        (m.res_x, m.res_y) = (slice.width, slice.height);
        let b = super::super::encode_goo(&slice, m, &PrintSettings::default()).unwrap();
        let u32_at = |at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize;
        assert_eq!(&b[..4], VERSION);
        assert_eq!(&b[12..28], b"ELEGOO SatelLite");
        assert_eq!(&b[92..108], b"ELEGOO Jupiter 2");
        assert_eq!(b[HEADER], 2);
        let [layers, images, resins] = [1, 5, 9].map(|k| u32_at(HEADER + k));
        assert_eq!([layers, images, resins].map(|at| b[at]), TABLES);
        assert_eq!(images - layers, 1 + 8 * slice.layers.len());
        assert_eq!(resins - images, 1 + 16 * slice.layers.len());
        // Each part starts where the last one ends, up to the MD5.
        let mut at = resins + 13;
        for k in 0..slice.layers.len() {
            assert_eq!(
                [u32_at(layers + 1 + 8 * k), u32_at(layers + 5 + 8 * k)],
                [at, 66]
            );
            assert_eq!(b[at + 64..at + 66], DELIMITER);
            at += 66;
        }
        for k in 0..2 * slice.layers.len() {
            assert_eq!(u32_at(images + 1 + 8 * k), at);
            assert_eq!(b[at], 0x55);
            at += u32_at(images + 5 + 8 * k);
            assert_eq!(b[at - 2..at], DELIMITER);
        }
        assert_eq!([u32_at(resins + 5), u32_at(resins + 9)], [at, 142]);
        assert_eq!(b[at], 0x66);
        assert_eq!(&b[at + 1..at + 7], b"Normal");
        let end = b.len() - 32;
        assert_eq!(end, at + 142);
        assert_eq!(&b[end..], crate::remote::md5_hex(&b[..end]).as_bytes());
    }
}
