//! Emake3D Galaxy 1 `.qdt`.
//!
//! A text file of CRLF lines. The header
//! `JieHe,{layer µm},{rows},{columns},2,019,0,FA`; then for each layer its
//! number from 1, a preview at a tenth of the size, `FB`, the layer itself
//! and `FC`; then `FD` and the layer count.
//!
//! Both images are vertical runs of lit pixels, column by column from the
//! left and each column from the top, as `x,y,flag` lines:
//! - the first run: `x,top,0` then `x,length,1`;
//! - a run lower in the same column: `x,gap,0` then `x,length,1`, the gap
//!   counted from the last row of the run above;
//! - the first run of a later column: `x,top,0` of the run before it, then
//!   `x,top,0` and `x,length,1`;
//! - after the last run, `x,bottom,0`.
//!
//! A run covers rows `top` to `top + length`, both lit, so a single pixel
//! has length 0. Every second layer is stored mirrored left to right, as
//! column `columns + 1 - x`, so the printer reads it from the other side.
//!
//! The format holds no gray, so a pixel prints when it is at least half
//! lit. Exposure and motion are set on the printer; the file only carries
//! the images and the layer height.
//!
//! Layout as documented by UVtools; the runs are traced here.

use crate::printer::PrintSettings;
use crate::slice::{Slice, rle_runs};
use rayon::prelude::*;
use std::io::{self, BufWriter, Write};
use std::path::Path;

/// The gray from which a pixel prints.
const LIT: u8 = 128;
/// Screen pixels per preview pixel, along each axis.
const PREVIEW: u32 = 10;
const EOL: &[u8] = b"\r\n";

pub fn write_qdt(path: &Path, slice: &Slice, settings: &PrintSettings) -> io::Result<()> {
    let file = std::fs::File::create(path)?;
    let mut out = BufWriter::with_capacity(1 << 20, file);
    encode_into(&mut out, slice, settings)?;
    out.flush()
}

pub fn encode_qdt(slice: &Slice, settings: &PrintSettings) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    encode_into(&mut out, slice, settings)?;
    Ok(out)
}

fn encode_into<W: Write>(w: &mut W, slice: &Slice, settings: &PrintSettings) -> io::Result<()> {
    let n = slice.layers.len();
    if n == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "nothing to export",
        ));
    }
    let (width, height) = (slice.width, slice.height);
    // The printer reads coordinates as 16-bit numbers, mirrored columns up to `width + 1`.
    if width == 0 || height == 0 || width >= u16::MAX as u32 || height > u16::MAX as u32 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("a {width}×{height} screen does not fit a QDT file"),
        ));
    }
    let s = settings.sanitized().one_stage();
    let micron = (s.layer_mm * 1000.0).round() as u32;
    write!(w, "JieHe,{micron},{height},{width},2,019,0,FA\r\n")?;
    let batch = (rayon::current_num_threads() * 4).max(8);
    for start in (0..n).step_by(batch) {
        let end = (start + batch).min(n);
        let texts: Vec<Vec<u8>> = slice.layers[start..end]
            .par_iter()
            .enumerate()
            .map(|(k, layer)| layer_text(start + k, &layer.rle, width, height))
            .collect();
        for t in texts {
            w.write_all(&t)?;
        }
    }
    write!(w, "FD\r\n{n}\r\n")
}

/// One vertical run of lit pixels: rows `top..=bottom` of column `x`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Run {
    x: u32,
    top: u32,
    bottom: u32,
}

/// Layer `index` (from 0): its number, preview, image and end marks.
fn layer_text(index: usize, rle: &[u8], width: u32, height: u32) -> Vec<u8> {
    let mut runs = column_runs(rle, width, height);
    if index % 2 == 1 {
        for r in &mut runs {
            r.x = width + 1 - r.x;
        }
    }
    runs.sort_unstable_by_key(|r| (u64::from(r.x) << 32) | u64::from(r.top));
    let preview = preview_runs(rle, width, height);
    let mut out = Vec::with_capacity(16 + (runs.len() + preview.len()) * 26);
    push_num(&mut out, index as u32 + 1);
    out.extend_from_slice(EOL);
    push_runs(&mut out, &preview);
    out.extend_from_slice(b"FB\r\n");
    push_runs(&mut out, &runs);
    out.extend_from_slice(b"FC\r\n");
    out
}

/// The runs as coordinate lines, in the order given.
fn push_runs(out: &mut Vec<u8>, runs: &[Run]) {
    let (Some(first), Some(last)) = (runs.first(), runs.last()) else {
        return;
    };
    push_line(out, first.x, first.top, 0);
    push_line(out, first.x, first.bottom - first.top, 1);
    for pair in runs.windows(2) {
        let (before, run) = (pair[0], pair[1]);
        if run.x == before.x {
            push_line(out, run.x, run.top - before.bottom, 0);
        } else {
            push_line(out, before.x, before.top, 0);
            push_line(out, run.x, run.top, 0);
        }
        push_line(out, run.x, run.bottom - run.top, 1);
    }
    push_line(out, last.x, last.bottom, 0);
}

fn push_line(out: &mut Vec<u8>, x: u32, y: u32, flag: u8) {
    push_num(out, x);
    out.push(b',');
    push_num(out, y);
    out.extend_from_slice(&[b',', b'0' + flag, b'\r', b'\n']);
}

fn push_num(out: &mut Vec<u8>, mut v: u32) {
    let mut digits = [0u8; 10];
    let mut i = digits.len();
    loop {
        i -= 1;
        digits[i] = b'0' + (v % 10) as u8;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    out.extend_from_slice(&digits[i..]);
}

/// Every vertical run of printing pixels, in no particular order.
///
/// Rows are compared with the row above as lit spans, so the work follows
/// the outlines rather than the area.
fn column_runs(rle: &[u8], width: u32, height: u32) -> Vec<Run> {
    let w = width as usize;
    let n = w * height as usize;
    let mut sweep = Sweep {
        top: vec![0; w],
        above: Vec::new(),
        runs: Vec::new(),
    };
    let mut row: Vec<(u32, u32)> = Vec::new();
    let mut y = 0u32;
    let mut p = 0usize;
    for (gray, len) in rle_runs(rle) {
        let end = (p + len).min(n);
        if gray >= LIT {
            let mut q = p;
            while q < end {
                let at = (q / w) as u32;
                let row_end = ((at as usize + 1) * w).min(end);
                if at != y {
                    sweep.row(y, &mut row);
                    if at > y + 1 {
                        // A dark row closes every run.
                        sweep.row(y + 1, &mut row);
                    }
                    y = at;
                }
                let start = at as usize * w;
                let (x0, x1) = ((q - start) as u32, (row_end - start) as u32);
                match row.last_mut() {
                    Some(span) if span.1 == x0 => span.1 = x1,
                    _ => row.push((x0, x1)),
                }
                q = row_end;
            }
        }
        p = end;
        if p >= n {
            break;
        }
    }
    sweep.row(y, &mut row);
    sweep.row(y + 1, &mut row);
    sweep.runs
}

struct Sweep {
    /// The row each column's open run started on.
    top: Vec<u32>,
    /// Lit spans `[x0, x1)` of the row above, left to right.
    above: Vec<(u32, u32)>,
    runs: Vec<Run>,
}

impl Sweep {
    /// Row `y`, whose lit spans are `spans`: open the runs that start on it
    /// and close the ones that ended on the row above. Leaves `spans` empty.
    fn row(&mut self, y: u32, spans: &mut Vec<(u32, u32)>) {
        let top = &mut self.top;
        subtract(spans, &self.above, |x0, x1| {
            top[x0 as usize..x1 as usize].fill(y);
        });
        let (top, runs) = (&self.top, &mut self.runs);
        subtract(&self.above, spans, |x0, x1| {
            runs.extend((x0..x1).map(|x| Run {
                x,
                top: top[x as usize],
                bottom: y - 1,
            }));
        });
        std::mem::swap(&mut self.above, spans);
        spans.clear();
    }
}

/// The parts of spans `a` outside spans `b`; both sorted and disjoint.
fn subtract(a: &[(u32, u32)], b: &[(u32, u32)], mut f: impl FnMut(u32, u32)) {
    let mut j = 0;
    for &(mut x0, x1) in a {
        while j < b.len() && b[j].1 <= x0 {
            j += 1;
        }
        let mut k = j;
        while k < b.len() && b[k].0 < x1 {
            if b[k].0 > x0 {
                f(x0, b[k].0);
            }
            x0 = x0.max(b[k].1);
            k += 1;
        }
        if x0 < x1 {
            f(x0, x1);
        }
    }
}

/// The layer at a tenth of the size: a preview pixel is lit when its
/// screen pixels are at least half lit on average. Never mirrored.
fn preview_runs(rle: &[u8], width: u32, height: u32) -> Vec<Run> {
    let (pw, ph) = (width.div_ceil(PREVIEW), height.div_ceil(PREVIEW));
    let w = width as usize;
    let n = w * height as usize;
    let mut sums = vec![0u32; pw as usize * ph as usize];
    // Cells that received any light: columns and rows, inclusive.
    let (mut c0, mut c1, mut r0, mut r1) = (u32::MAX, 0u32, u32::MAX, 0u32);
    let mut p = 0usize;
    for (gray, len) in rle_runs(rle) {
        let end = (p + len).min(n);
        if gray > 0 {
            let mut q = p;
            while q < end {
                let y = q / w;
                let row_end = ((y + 1) * w).min(end);
                let (x0, x1) = ((q - y * w) as u32, (row_end - y * w) as u32);
                let cy = y as u32 / PREVIEW;
                let row = cy as usize * pw as usize;
                for cx in x0 / PREVIEW..=(x1 - 1) / PREVIEW {
                    let covered = x1.min((cx + 1) * PREVIEW) - x0.max(cx * PREVIEW);
                    sums[row + cx as usize] += u32::from(gray) * covered;
                }
                (c0, c1) = (c0.min(x0 / PREVIEW), c1.max((x1 - 1) / PREVIEW));
                (r0, r1) = (r0.min(cy), r1.max(cy));
                q = row_end;
            }
        }
        p = end;
        if p >= n {
            break;
        }
    }
    let mut runs = Vec::new();
    if c0 > c1 {
        return runs;
    }
    let lit = |cx: u32, cy: u32| {
        let cells = (width - cx * PREVIEW).min(PREVIEW) * (height - cy * PREVIEW).min(PREVIEW);
        2 * sums[(cy * pw + cx) as usize] >= 255 * cells
    };
    for cx in c0..=c1 {
        let mut cy = r0;
        while cy <= r1 {
            if lit(cx, cy) {
                let top = cy;
                while cy < r1 && lit(cx, cy + 1) {
                    cy += 1;
                }
                runs.push(Run {
                    x: cx,
                    top,
                    bottom: cy,
                });
            }
            cy += 1;
        }
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctb::tests::pw0;
    use crate::slice::Layer;

    fn slice_of(w: u32, h: u32, images: &[Vec<u8>]) -> Slice {
        let layers = images
            .iter()
            .enumerate()
            .map(|(i, img)| Layer {
                index: i as u32,
                z_top_mm: 0.05 * (i + 1) as f32,
                thickness_mm: 0.05,
                exposure_s: 2.5,
                motion: crate::printer::PrintSettings::default().layer_move(i as u32),
                rle: pw0(img),
                nonzero: 0,
                coverage: 0.0,
                islands: Vec::new(),
                seals_cavity_px: 0,
            })
            .collect();
        Slice {
            width: w,
            height: h,
            layers,
            cured_ml: 1.0,
            weight_g: 1.1,
            seconds: 60,
            warnings: Vec::new(),
            thumbnail: crate::thumbs::Picture::default(),
            cavity_ml: 0.0,
            sealed_layers: 0,
            cups: Vec::new(),
        }
    }

    /// One layer's coordinate lines drawn the way a reader does: a line
    /// after one dark mark starts below the last run's end by its Y, after
    /// two it starts at the Y of the mark before it.
    fn draw(coords: &[(u32, u32, u8)], w: u32, h: u32, mirrored: bool) -> Vec<bool> {
        let mut img = vec![false; (w * h) as usize];
        let Some(&(x, y, flag)) = coords.first() else {
            return img;
        };
        assert_eq!(flag, 0, "the first mark is dark");
        let (mut start, mut end) = ((x, y), (x, y));
        let mut dark = 1;
        for i in 1..coords.len() {
            let (x, y, flag) = coords[i];
            if flag == 0 {
                dark += 1;
                continue;
            }
            assert!((1..=2).contains(&dark), "{dark} dark marks before a run");
            let before = coords[i - 1];
            if dark == 1 {
                if i > 1 {
                    start = (x, end.1 + before.1);
                }
            } else {
                start = (x, before.1);
            }
            end = (x, start.1 + y);
            let col = if mirrored { w + 1 - start.0 } else { start.0 };
            for row in start.1..=end.1 {
                assert!(col < w && row < h, "({col}, {row}) off the screen");
                img[(row * w + col) as usize] = true;
            }
            dark = 0;
        }
        img
    }

    /// The file read back: layer images, and previews at a tenth of the size.
    fn read(text: &str, w: u32, h: u32) -> (u32, Vec<Vec<bool>>, Vec<Vec<bool>>) {
        assert!(text.ends_with("\r\n"));
        let lines: Vec<&str> = text[..text.len() - 2].split("\r\n").collect();
        assert!(lines.iter().all(|l| !l.contains('\n') && !l.contains('\r')));
        let head: Vec<&str> = lines[0].split(',').collect();
        assert_eq!(head.len(), 8);
        assert_eq!(
            (head[0], &head[4..]),
            ("JieHe", &["2", "019", "0", "FA"][..])
        );
        assert_eq!(head[2].parse::<u32>().unwrap(), h);
        assert_eq!(head[3].parse::<u32>().unwrap(), w);
        let micron = head[1].parse().unwrap();
        let (mut layers, mut previews) = (Vec::new(), Vec::new());
        let mut i = 1;
        loop {
            if lines[i] == "FD" {
                assert_eq!(lines[i + 1].parse::<usize>().unwrap(), layers.len());
                assert_eq!(i + 2, lines.len());
                return (micron, layers, previews);
            }
            assert_eq!(lines[i].parse::<usize>().unwrap(), layers.len() + 1);
            let coords = |from: usize, stop: &str| -> (Vec<(u32, u32, u8)>, usize) {
                let mut out = Vec::new();
                let mut k = from;
                while lines[k] != stop {
                    let v: Vec<u32> = lines[k].split(',').map(|t| t.parse().unwrap()).collect();
                    assert!(v.len() == 3 && v[2] <= 1, "{}", lines[k]);
                    out.push((v[0], v[1], v[2] as u8));
                    k += 1;
                }
                (out, k + 1)
            };
            let (preview, next) = coords(i + 1, "FB");
            let (image, next) = coords(next, "FC");
            let mirrored = layers.len() % 2 == 1;
            previews.push(draw(&preview, w.div_ceil(10), h.div_ceil(10), false));
            layers.push(draw(&image, w, h, mirrored));
            i = next;
        }
    }

    fn lit(img: &[u8]) -> Vec<bool> {
        img.iter().map(|&g| g >= LIT).collect()
    }

    #[test]
    fn layers_read_back_exactly_on_both_sides() {
        let (w, h) = (57u32, 33u32);
        let mut images = Vec::new();
        // Odd shapes: runs at every edge, single pixels, gaps of one row,
        // several runs per column, and grays either side of the cut.
        let mut a = vec![0u8; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let v = (x * 7 + y * 13) % 11;
                a[(y * w + x) as usize] = match v {
                    0..=3 => 255,
                    4 => 136,
                    5 => 119,
                    _ => 0,
                };
            }
        }
        a[0] = 255;
        a[(w - 1) as usize] = 255;
        a[((h - 1) * w) as usize] = 255;
        a[(h * w - 1) as usize] = 255;
        images.push(a.clone());
        // The same shape again, so it is also stored mirrored.
        images.push(a);
        let mut ring = vec![0u8; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let (dx, dy) = (x as f32 - 28.0, y as f32 - 16.0);
                let r = (dx * dx + dy * dy).sqrt();
                if (6.0..12.0).contains(&r) || x == 0 || y == h - 1 {
                    ring[(y * w + x) as usize] = 255;
                }
            }
        }
        images.push(ring);
        images.push(vec![0u8; (w * h) as usize]);
        images.push(vec![255u8; (w * h) as usize]);
        let slice = slice_of(w, h, &images);
        let settings = PrintSettings {
            layer_mm: 0.03,
            ..Default::default()
        };
        let bytes = encode_qdt(&slice, &settings).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.starts_with("JieHe,30,33,57,2,019,0,FA\r\n1\r\n"));
        let (micron, layers, _) = read(&text, w, h);
        assert_eq!(micron, 30);
        assert_eq!(layers.len(), images.len());
        for (i, (got, img)) in layers.iter().zip(&images).enumerate() {
            assert_eq!(*got, lit(img), "layer {i}");
        }
        // An empty layer is its number and the two marks.
        assert!(text.contains("\r\n4\r\nFB\r\nFC\r\n5\r\n"));
        assert!(text.ends_with("FC\r\nFD\r\n5\r\n"));
    }

    #[test]
    fn second_layers_are_stored_mirrored() {
        let (w, h) = (20u32, 10u32);
        let mut img = vec![0u8; (w * h) as usize];
        // Column 3, rows 2 to 4; column 3 again at row 7; column 12, rows 0 to 9.
        for y in 2..=4 {
            img[(y * w + 3) as usize] = 255;
        }
        img[(7 * w + 3) as usize] = 255;
        for y in 0..h {
            img[(y * w + 12) as usize] = 255;
        }
        let slice = slice_of(w, h, &[img.clone(), img]);
        let text =
            String::from_utf8(encode_qdt(&slice, &PrintSettings::default()).unwrap()).unwrap();
        let layers: Vec<&str> = text.split("FB\r\n").skip(1).collect();
        let image = |k: usize| layers[k].split("FC").next().unwrap();
        assert_eq!(
            image(0),
            "3,2,0\r\n3,2,1\r\n3,3,0\r\n3,0,1\r\n3,7,0\r\n12,0,0\r\n12,9,1\r\n12,9,0\r\n"
        );
        // Mirrored: column 12 becomes 9 and comes first; column 3 becomes 18.
        assert_eq!(
            image(1),
            "9,0,0\r\n9,9,1\r\n9,0,0\r\n18,2,0\r\n18,2,1\r\n18,3,0\r\n18,0,1\r\n18,7,0\r\n"
        );
    }

    #[test]
    fn previews_are_a_tenth_of_the_layer() {
        let (w, h) = (100u32, 45u32);
        let mut img = vec![0u8; (w * h) as usize];
        // Fully lit cells 2..5 x 1..3, a half lit cell at (7, 0), a cell just
        // under half at (8, 0), and the partial bottom row of cells at column 0.
        for y in 10..30 {
            for x in 20..50 {
                img[(y * w + x) as usize] = 255;
            }
        }
        for y in 0..5 {
            for x in 70..80 {
                img[(y * w + x) as usize] = 255;
            }
        }
        for y in 0..10 {
            for x in 80..84 {
                img[(y * w + x) as usize] = 255;
            }
        }
        for y in 40..45 {
            for x in 0..10 {
                img[(y * w + x) as usize] = 255;
            }
        }
        let slice = slice_of(w, h, &[img]);
        let text =
            String::from_utf8(encode_qdt(&slice, &PrintSettings::default()).unwrap()).unwrap();
        let (_, _, previews) = read(&text, w, h);
        let (pw, ph) = (10u32, 5u32);
        let mut want = vec![false; (pw * ph) as usize];
        for cy in 1..3 {
            for cx in 2..5 {
                want[(cy * pw + cx) as usize] = true;
            }
        }
        want[7] = true;
        want[(4 * pw) as usize] = true;
        assert_eq!(previews[0], want);
    }

    #[test]
    fn spans_subtract() {
        let mut got = Vec::new();
        subtract(
            &[(0, 10), (12, 20), (25, 30)],
            &[(2, 4), (8, 14), (15, 16), (19, 26)],
            |a, b| got.push((a, b)),
        );
        assert_eq!(got, [(0, 2), (4, 8), (14, 15), (16, 19), (26, 30)]);
        got.clear();
        subtract(&[(5, 9)], &[], |a, b| got.push((a, b)));
        assert_eq!(got, [(5, 9)]);
        got.clear();
        subtract(&[(5, 9)], &[(0, 20)], |a, b| got.push((a, b)));
        assert!(got.is_empty());
    }

    #[test]
    fn empty_prints_and_huge_screens_are_refused() {
        let empty = slice_of(10, 10, &[]);
        assert!(encode_qdt(&empty, &PrintSettings::default()).is_err());
        let mut wide = slice_of(10, 10, &[vec![0u8; 100]]);
        wide.width = 70_000;
        assert_eq!(
            encode_qdt(&wide, &PrintSettings::default())
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }
}
