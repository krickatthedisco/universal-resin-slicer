//! FlashForge `.svgx` (Hunter, Explorer MAX, Foto and Focus series, and the
//! Voxelab Proxima 6 on its SVGX firmware).
//!
//! A 28-byte header ("DLP-II 1.1\n" in 16 bytes, then the offsets of two
//! previews and of the document), a 128×128 and a 200×240 preview stored
//! as bottom-up 24-bit BMP files, then an SVG document: the print
//! parameters, then one group per layer whose paths outline the lit area
//! in millimetres from the middle of the screen, filled even-odd. Each
//! path is one connected lit region: its outline, then its holes.
//!
//! The format holds no gray, so a pixel prints when it is at least half
//! lit. Outlines follow the pixel edges a quarter pixel inside the lit
//! area, so the printer lights exactly the sliced pixels whether it
//! samples pixel centres or rounds corners down to the pixel they fall in.
//!
//! Layout as documented by UVtools; the outlines are traced here.

use crate::archive::num;
use crate::printer::{Machine, PrintSettings};
use crate::slice::{Slice, rle_runs};
use crate::thumbs;
use rayon::prelude::*;
use std::fmt::Write as _;
use std::io::{self, BufWriter, Write};
use std::path::Path;

const MAGIC: &[u8] = b"DLP-II 1.1\n";
const HEADER: usize = 28;
const PREVIEWS: [(u32, u32); 2] = [(128, 128), (200, 240)];
const BMP_HEADER: usize = 54;
/// The gray from which a pixel prints.
const LIT: u8 = 128;
/// How far outlines sit inside the lit pixels, in pixels.
const INSET: f64 = 0.25;

pub fn write_svgx(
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

pub fn encode_svgx(
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    encode_into(&mut out, slice, machine, settings)?;
    Ok(out)
}

/// A preview as a BMP file: bottom-up rows of blue, green, red.
fn bmp(slice: &Slice, w: u32, h: u32) -> Vec<u8> {
    let pixels = thumbs::fit_rgb(&slice.thumbnail, 224, 168, w, h);
    let stride = (w as usize * 3).next_multiple_of(4);
    let size = stride * h as usize;
    let mut out = Vec::with_capacity(BMP_HEADER + size);
    out.extend_from_slice(b"BM");
    for v in [
        (BMP_HEADER + size) as u32,
        0,
        BMP_HEADER as u32,
        40,
        w,
        h,
        0x18_0001, // one plane, 24 bits
        0,
        size as u32,
        3780, // 96 dpi
        3780,
        0,
        0,
    ] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for row in pixels.chunks_exact(w as usize).rev() {
        let start = out.len();
        for &[r, g, b] in row {
            out.extend_from_slice(&[b, g, r]);
        }
        out.resize(start + stride, 0);
    }
    out
}

/// A lit stretch `[x0, x1)` of row `y`.
#[derive(Clone, Copy, Debug)]
struct Span {
    y: u32,
    x0: u32,
    x1: u32,
}

/// A layer's printing pixels: the lit spans of every row, and a bit per
/// pixel for lookups while tracing.
struct Mask {
    width: usize,
    height: usize,
    spans: Vec<Span>,
    /// Index of each row's first span; one more entry than rows.
    rows: Vec<u32>,
    bits: Vec<u64>,
}

impl Mask {
    fn new(rle: &[u8], width: u32, height: u32) -> Mask {
        let (w, h) = (width as usize, height as usize);
        let n = w * h;
        let mut spans: Vec<Span> = Vec::new();
        let mut bits = vec![0u64; n.div_ceil(64)];
        let mut p = 0usize;
        for (gray, len) in rle_runs(rle) {
            let end = (p + len).min(n);
            if gray >= LIT && end > p {
                set_bits(&mut bits, p, end);
                let mut q = p;
                while q < end {
                    let y = q / w;
                    let stop = ((y + 1) * w).min(end);
                    let (x0, x1) = ((q - y * w) as u32, (stop - y * w) as u32);
                    match spans.last_mut() {
                        Some(s) if s.y == y as u32 && s.x1 == x0 => s.x1 = x1,
                        _ => spans.push(Span {
                            y: y as u32,
                            x0,
                            x1,
                        }),
                    }
                    q = stop;
                }
            }
            p = end;
        }
        let mut rows = vec![0u32; h + 1];
        for s in &spans {
            rows[s.y as usize + 1] += 1;
        }
        for y in 0..h {
            rows[y + 1] += rows[y];
        }
        Mask {
            width: w,
            height: h,
            spans,
            rows,
            bits,
        }
    }

    fn lit(&self, x: i64, y: i64) -> bool {
        if x < 0 || y < 0 || x >= self.width as i64 || y >= self.height as i64 {
            return false;
        }
        let i = y as usize * self.width + x as usize;
        (self.bits[i >> 6] >> (i & 63)) & 1 != 0
    }

    /// The span that starts at pixel `(x, y)`.
    fn span_at(&self, x: u32, y: u32) -> usize {
        let (a, b) = (
            self.rows[y as usize] as usize,
            self.rows[y as usize + 1] as usize,
        );
        a + self.spans[a..b].partition_point(|s| s.x0 < x)
    }

    /// Each span's connected region (four-way), as the index of its first
    /// span in raster order.
    fn regions(&self) -> Vec<u32> {
        fn find(parent: &mut [u32], mut i: u32) -> u32 {
            while parent[i as usize] != i {
                let up = parent[parent[i as usize] as usize];
                parent[i as usize] = up;
                i = up;
            }
            i
        }
        let mut parent: Vec<u32> = (0..self.spans.len() as u32).collect();
        for y in 1..self.height {
            let (mut a, a_end) = (self.rows[y - 1] as usize, self.rows[y] as usize);
            let (mut b, b_end) = (self.rows[y] as usize, self.rows[y + 1] as usize);
            while a < a_end && b < b_end {
                let (sa, sb) = (self.spans[a], self.spans[b]);
                if sa.x0 < sb.x1 && sb.x0 < sa.x1 {
                    let (ra, rb) = (find(&mut parent, a as u32), find(&mut parent, b as u32));
                    parent[ra.max(rb) as usize] = ra.min(rb);
                }
                if sa.x1 < sb.x1 {
                    a += 1;
                } else {
                    b += 1;
                }
            }
        }
        (0..self.spans.len() as u32)
            .map(|i| find(&mut parent, i))
            .collect()
    }
}

/// Set bits `[from, to)`.
fn set_bits(bits: &mut [u64], from: usize, to: usize) {
    let (first, last) = (from >> 6, (to - 1) >> 6);
    let low = !0u64 << (from & 63);
    let high = !0u64 >> (63 - ((to - 1) & 63));
    if first == last {
        bits[first] |= low & high;
        return;
    }
    bits[first] |= low;
    bits[first + 1..last].fill(!0);
    bits[last] |= high;
}

/// The corners of one closed outline, in pixel-corner coordinates (y
/// down), walked with the lit pixels on the right. Lit pixels that only
/// touch at a corner get separate outlines. Spans whose left edge the walk
/// passes are marked in `seen`.
fn trace(mask: &Mask, start: Span, seen: &mut [bool]) -> Vec<(i64, i64)> {
    let right = |(dx, dy): (i64, i64)| (-dy, dx);
    // The pixel in quadrant `q` (±1 on each axis) of corner `c`.
    let pixel = |c: (i64, i64), q: (i64, i64)| (c.0 + (q.0 - 1) / 2, c.1 + (q.1 - 1) / 2);
    let first = (start.x0 as i64, start.y as i64);
    let (mut at, mut dir) = (first, (0i64, -1i64));
    let mut corners = Vec::new();
    loop {
        let r = right(dir);
        let (ahead_right, ahead_left) = (
            pixel(at, (dir.0 + r.0, dir.1 + r.1)),
            pixel(at, (dir.0 - r.0, dir.1 - r.1)),
        );
        let turn = if !mask.lit(ahead_right.0, ahead_right.1) {
            r
        } else if !mask.lit(ahead_left.0, ahead_left.1) {
            dir
        } else {
            (-r.0, -r.1)
        };
        if turn != dir {
            corners.push(at);
            dir = turn;
        }
        at = (at.0 + dir.0, at.1 + dir.1);
        if dir == (0, -1) {
            // Up the left edge of the lit pixel whose corner this is.
            if at == first {
                return corners;
            }
            seen[mask.span_at(at.0 as u32, at.1 as u32)] = true;
        }
    }
}

/// Twice the outline's signed area: positive around lit regions, negative
/// around holes.
fn twice_area(corners: &[(i64, i64)]) -> i64 {
    let n = corners.len();
    (0..n)
        .map(|i| {
            let (a, b) = (corners[i], corners[(i + 1) % n]);
            a.0 * b.1 - b.0 * a.1
        })
        .sum()
}

/// Where outline corners land on the screen.
#[derive(Clone, Copy)]
struct Screen {
    pixel_x: f64,
    pixel_y: f64,
    half_x: f64,
    half_y: f64,
}

impl Screen {
    fn new(machine: Machine, width: u32, height: u32) -> Screen {
        let (pixel_x, pixel_y) = (machine.pixel_mm() as f64, machine.pixel_mm_y() as f64);
        Screen {
            pixel_x,
            pixel_y,
            half_x: width as f64 * pixel_x / 2.0,
            half_y: height as f64 * pixel_y / 2.0,
        }
    }
}

/// A number to three decimals, as a string.
fn fixed3(v: f64) -> String {
    let mut t = String::new();
    push_mm(&mut t, v);
    t
}

/// Millimetres to three decimals, never `-0`.
fn push_mm(out: &mut String, v: f64) {
    let micro = (v * 1000.0).round() as i64;
    if micro < 0 {
        out.push('-');
    }
    let a = micro.unsigned_abs();
    let (whole, frac) = (a / 1000, a % 1000);
    let _ = write!(out, "{whole}");
    if frac != 0 {
        let digits = [frac / 100, frac / 10 % 10, frac % 10];
        let keep = if frac % 100 == 0 {
            1
        } else if frac % 10 == 0 {
            2
        } else {
            3
        };
        out.push('.');
        for d in &digits[..keep] {
            out.push(char::from(b'0' + *d as u8));
        }
    }
}

/// One outline as path data, each corner moved a quarter pixel into the
/// lit side of both its edges.
fn push_outline(out: &mut String, corners: &[(i64, i64)], screen: Screen) {
    let n = corners.len();
    let step = |a: (i64, i64), b: (i64, i64)| ((b.0 - a.0).signum(), (b.1 - a.1).signum());
    for i in 0..n {
        let c = corners[i];
        let into = step(corners[(i + n - 1) % n], c);
        let out_of = step(c, corners[(i + 1) % n]);
        // The lit side of a walk is on its right.
        let x = c.0 as f64 + INSET * (-into.1 - out_of.1) as f64;
        let y = c.1 as f64 + INSET * (into.0 + out_of.0) as f64;
        out.push_str(match i {
            0 => "M ",
            1 => " L ",
            _ => " ",
        });
        push_mm(out, x * screen.pixel_x - screen.half_x);
        out.push(' ');
        push_mm(out, y * screen.pixel_y - screen.half_y);
    }
    out.push_str(" Z");
}

/// A layer's paths: one per connected lit region, its outline first and
/// its holes after.
struct Outlines {
    paths: Vec<Vec<Vec<(i64, i64)>>>,
    lit_px: u64,
    /// Outline length along x and along y, in pixels.
    edges: (u64, u64),
}

fn outlines(rle: &[u8], width: u32, height: u32) -> Outlines {
    let mask = Mask::new(rle, width, height);
    let region = mask.regions();
    let mut seen = vec![false; mask.spans.len()];
    // The path of each region, by its first span.
    let mut path_of = vec![u32::MAX; mask.spans.len()];
    let mut paths: Vec<Vec<Vec<(i64, i64)>>> = Vec::new();
    let mut edges = (0u64, 0u64);
    for (i, &span) in mask.spans.iter().enumerate() {
        if seen[i] {
            continue;
        }
        seen[i] = true;
        let corners = trace(&mask, span, &mut seen);
        for (k, a) in corners.iter().enumerate() {
            let b = corners[(k + 1) % corners.len()];
            edges.0 += a.0.abs_diff(b.0);
            edges.1 += a.1.abs_diff(b.1);
        }
        let root = region[i] as usize;
        // A region's first span starts its outline, so the outline comes
        // before any of its holes.
        if path_of[root] == u32::MAX {
            debug_assert!(twice_area(&corners) > 0);
            path_of[root] = paths.len() as u32;
            paths.push(vec![corners]);
        } else {
            debug_assert!(twice_area(&corners) < 0);
            paths[path_of[root] as usize].push(corners);
        }
    }
    let lit_px = mask.spans.iter().map(|s| (s.x1 - s.x0) as u64).sum();
    Outlines {
        paths,
        lit_px,
        edges,
    }
}

/// One layer's group.
fn layer_group(index: usize, rle: &[u8], width: u32, height: u32, screen: Screen) -> String {
    let o = outlines(rle, width, height);
    let area = o.lit_px as f64 * screen.pixel_x * screen.pixel_y;
    let perimeter = o.edges.0 as f64 * screen.pixel_x + o.edges.1 as f64 * screen.pixel_y;
    let mut g = String::new();
    let _ = writeln!(
        g,
        r#"<g id="layer-{index}" area="{}" perimeter="{}">"#,
        fixed3(area),
        fixed3(perimeter)
    );
    for path in &o.paths {
        g.push_str(r#"<path d=""#);
        for (k, corners) in path.iter().enumerate() {
            if k > 0 {
                g.push(' ');
            }
            push_outline(&mut g, corners, screen);
        }
        g.push_str("\" style=\"fill:white\" fill-rule=\"evenodd\" />\n");
    }
    g.push_str("</g>\n");
    g
}

/// The lit pixels' bounds `[x0, y0, x1, y1]`, inclusive.
fn lit_bounds(rle: &[u8], width: u32, height: u32) -> Option<[u32; 4]> {
    let w = width as usize;
    let n = w * height as usize;
    let mut bounds: Option<[u32; 4]> = None;
    let mut p = 0usize;
    for (gray, len) in rle_runs(rle) {
        let end = (p + len).min(n);
        if gray >= LIT && end > p {
            let (y0, y1) = (p / w, (end - 1) / w);
            let (x0, x1) = if y0 == y1 {
                (p % w, (end - 1) % w)
            } else {
                (0, w - 1)
            };
            let b = [x0 as u32, y0 as u32, x1 as u32, y1 as u32];
            bounds = Some(match bounds {
                None => b,
                Some(o) => [
                    o[0].min(b[0]),
                    o[1].min(b[1]),
                    o[2].max(b[2]),
                    o[3].max(b[3]),
                ],
            });
        }
        p = end;
    }
    bounds
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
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
    let s = settings.sanitized();
    let (width, height) = (slice.width, slice.height);
    let screen = Screen::new(machine, width, height);

    let previews: Vec<Vec<u8>> = PREVIEWS
        .iter()
        .map(|&(pw, ph)| bmp(slice, pw, ph))
        .collect();
    let mut header = MAGIC.to_vec();
    header.resize(16, 0);
    let mut at = HEADER;
    for p in &previews {
        header.extend_from_slice(&(at as u32).to_le_bytes());
        at += p.len();
    }
    header.extend_from_slice(&(at as u32).to_le_bytes());
    debug_assert_eq!(header.len(), HEADER);
    w.write_all(&header)?;
    for p in &previews {
        w.write_all(p)?;
    }

    let bounds = slice
        .layers
        .par_iter()
        .filter_map(|l| lit_bounds(&l.rle, width, height))
        .reduce_with(|a, b| {
            [
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[2].max(b[2]),
                a[3].max(b[3]),
            ]
        });
    let mm = |px: f64, pixel: f64, half: f64| fixed3(px * pixel - half);
    let range = match bounds {
        Some([x0, y0, x1, y1]) => [
            mm(x0 as f64 + INSET, screen.pixel_x, screen.half_x),
            mm(y0 as f64 + INSET, screen.pixel_y, screen.half_y),
            mm(x1 as f64 + 1.0 - INSET, screen.pixel_x, screen.half_x),
            mm(y1 as f64 + 1.0 - INSET, screen.pixel_y, screen.half_y),
        ],
        None => [
            "0".to_string(),
            "0".to_string(),
            "0".to_string(),
            "0".to_string(),
        ],
    };
    let top = slice.layers.last().map_or(0.0, |l| l.z_top_mm);

    let mut doc = String::new();
    doc.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    doc.push_str("<svg version=\"1.1\" xmlns=\"http://www.w3.org/2000/svg\">\n");
    let _ = writeln!(
        doc,
        r#"<printparams machinename="{}" materialname="{}" layerheight="{}" volume="{}" layercount="{n}" lightintensity="1" resolutionx="{width}" resolutiony="{height}" displaywidth="{}" displayheight="{}" machinez="{}">"#,
        xml_escape(machine.name),
        xml_escape(&s.resin),
        num(s.layer_mm, 4),
        num(slice.cured_ml, 3),
        num((screen.half_x * 2.0) as f32, 3),
        num((screen.half_y * 2.0) as f32, 3),
        num(machine.size_z, 2),
    );
    let _ = writeln!(
        doc,
        r#"<projectiontime attachlayer="{}" buildinlayer="{}" attachtime="{}" basetime="{}" />"#,
        s.bottom_layers,
        s.transition_layers,
        num(s.bottom_exposure_s, 2),
        num(s.exposure_s, 2),
    );
    doc.push_str("<projectionadjust x=\"100\" y=\"100\" />\n");
    let _ = writeln!(
        doc,
        r#"<printrange minx="{}" miny="{}" minz="0" maxx="{}" maxy="{}" maxz="{}" />"#,
        range[0],
        range[1],
        range[2],
        range[3],
        num(top, 4),
    );
    doc.push_str("</printparams>\n<g id=\"background\">\n</g>\n");
    w.write_all(doc.as_bytes())?;

    let batch = (rayon::current_num_threads() * 4).max(8);
    for start in (0..n).step_by(batch) {
        let end = (start + batch).min(n);
        let groups: Vec<String> = slice.layers[start..end]
            .par_iter()
            .enumerate()
            .map(|(k, layer)| layer_group(start + k, &layer.rle, width, height, screen))
            .collect();
        for g in groups {
            w.write_all(g.as_bytes())?;
        }
    }
    w.write_all(b"</svg>\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctb::tests::{pw0, sample_slice};

    /// Even-odd fill of one path's outlines, sampled at pixel centres.
    fn fill(path: &[Vec<(f64, f64)>], w: usize, h: usize, out: &mut [bool]) {
        for y in 0..h {
            let cy = y as f64 + 0.5;
            let mut xs = Vec::new();
            for outline in path {
                for k in 0..outline.len() {
                    let (a, b) = (outline[k], outline[(k + 1) % outline.len()]);
                    if (a.1 <= cy) != (b.1 <= cy) {
                        xs.push(a.0 + (cy - a.1) * (b.0 - a.0) / (b.1 - a.1));
                    }
                }
            }
            xs.sort_by(f64::total_cmp);
            for pair in xs.chunks(2) {
                for x in 0..w {
                    let cx = x as f64 + 0.5;
                    if pair[0] < cx && cx < pair[1] {
                        out[y * w + x] ^= true;
                    }
                }
            }
        }
    }

    /// The SVG's layer groups, parsed back into pixel coordinates.
    /// Outlines of each path, in pixel coordinates.
    type Paths = Vec<Vec<Vec<(f64, f64)>>>;

    fn layers_of(doc: &str, pixel: f64, w: usize, h: usize) -> Vec<Paths> {
        let (half_x, half_y) = (w as f64 * pixel / 2.0, h as f64 * pixel / 2.0);
        let mut layers = Vec::new();
        for group in doc.split("<g id=\"layer-").skip(1) {
            let body = &group[..group.find("</g>").unwrap()];
            let mut paths = Vec::new();
            for p in body.split("<path d=\"").skip(1) {
                let d = &p[..p.find('"').unwrap()];
                let mut outlines = Vec::new();
                for sub in d.split('M').skip(1) {
                    let sub = sub.trim().trim_end_matches('Z').replace('L', " ");
                    let v: Vec<f64> = sub.split_whitespace().map(|t| t.parse().unwrap()).collect();
                    assert_eq!(v.len() % 2, 0);
                    outlines.push(
                        v.chunks(2)
                            .map(|c| ((c[0] + half_x) / pixel, (c[1] + half_y) / pixel))
                            .collect::<Vec<_>>(),
                    );
                }
                paths.push(outlines);
            }
            layers.push(paths);
        }
        layers
    }

    fn check_image(img: &[u8], w: usize, h: usize) {
        let mut m = Machine::from_profile(crate::catalog::find("flashforge-hunter").unwrap());
        m.res_x = w as u32;
        m.res_y = h as u32;
        let rle = pw0(img);
        let screen = Screen::new(m, w as u32, h as u32);
        let g = layer_group(0, &rle, w as u32, h as u32, screen);
        let layers = layers_of(&g, m.pixel_mm() as f64, w, h);
        let mut got = vec![false; w * h];
        for path in &layers[0] {
            let mut own = vec![false; w * h];
            fill(path, w, h, &mut own);
            for (g, o) in got.iter_mut().zip(own) {
                assert!(!(*g && o), "paths overlap");
                *g |= o;
            }
            for outline in path {
                for &(x, y) in outline {
                    // Rounded down, every corner lands on a lit pixel.
                    let (px, py) = (x.floor() as usize, y.floor() as usize);
                    assert!(
                        img[py * w + px] >= LIT,
                        "corner ({x}, {y}) off the lit pixels"
                    );
                }
            }
        }
        let want: Vec<bool> = img.iter().map(|&g| g >= LIT).collect();
        for y in 0..h {
            for x in 0..w {
                assert_eq!(got[y * w + x], want[y * w + x], "pixel ({x}, {y})");
            }
        }
    }

    #[test]
    fn outlines_print_exactly_the_lit_pixels() {
        let (_, images) = sample_slice();
        for img in &images {
            check_image(img, 64, 40);
        }
        let (w, h) = (24usize, 20usize);
        // Checkerboard: every pixel touches its lit neighbours only at corners.
        let checker: Vec<u8> = (0..w * h)
            .map(|i| u8::from((i % w + i / w) % 2 == 0) * 255)
            .collect();
        check_image(&checker, w, h);
        // A ring with an island in its hole, and a hole with a notch.
        let mut ring = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                let (dx, dy) = (x as i32 - 10, y as i32 - 10);
                let d = dx.abs().max(dy.abs());
                if d == 8 || d == 7 || d <= 2 || (x > 18 && y % 3 == 0) {
                    ring[y * w + x] = 255;
                }
            }
        }
        check_image(&ring, w, h);
        // Pseudo-random noise, half lit, with gray that must split at 128.
        let mut seed = 0x2545_F491u32;
        let noise: Vec<u8> = (0..w * h)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                ((seed >> 24) as u8 >> 4) * 17
            })
            .collect();
        check_image(&noise, w, h);
        // All lit, and all dark.
        check_image(&vec![255; w * h], w, h);
        check_image(&vec![0; w * h], w, h);
    }

    #[test]
    fn holes_share_their_region_path() {
        let (w, h) = (12usize, 12usize);
        let mut img = vec![0u8; w * h];
        for y in 1..11 {
            for x in 1..11 {
                let d = (x as i32 - 5).abs().max((y as i32 - 5).abs());
                if d != 2 {
                    img[y * w + x] = 255;
                }
            }
        }
        let o = outlines(&pw0(&img), w as u32, h as u32);
        // The square with its moat, and the island in the middle.
        assert_eq!(o.paths.len(), 2);
        assert_eq!(o.paths[0].len(), 2);
        assert_eq!(o.paths[1].len(), 1);
        assert!(twice_area(&o.paths[0][0]) > 0);
        assert!(twice_area(&o.paths[0][1]) < 0);
        assert_eq!(o.lit_px, 100 - 16);
    }

    #[test]
    fn file_holds_previews_and_every_layer() {
        let (slice, images) = sample_slice();
        let mut m = Machine::from_profile(crate::catalog::find("flashforge-foto-8-9").unwrap());
        m.res_x = 64;
        m.res_y = 40;
        let bytes = encode_svgx(&slice, m, &PrintSettings::default()).unwrap();
        assert_eq!(&bytes[..11], MAGIC);
        assert_eq!(&bytes[11..16], &[0; 5]);
        let rd = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        let (p1, p2, doc) = (rd(16), rd(20), rd(24));
        assert_eq!(p1, HEADER);
        for (at, (pw, ph)) in [(p1, PREVIEWS[0]), (p2, PREVIEWS[1])] {
            assert_eq!(&bytes[at..at + 2], b"BM");
            assert_eq!(rd(at + 2), BMP_HEADER + (pw * ph * 3) as usize);
            assert_eq!((rd(at + 18), rd(at + 22)), (pw as usize, ph as usize));
        }
        assert_eq!(p2, p1 + rd(p1 + 2));
        assert_eq!(doc, p2 + rd(p2 + 2));
        let text = std::str::from_utf8(&bytes[doc..]).unwrap();
        assert!(text.starts_with("<?xml"));
        assert!(text.ends_with("</svg>\n"));
        assert!(text.contains(r#"layercount="3""#));
        assert!(text.contains("<g id=\"background\">\n</g>\n"));
        let layers = layers_of(text, m.pixel_mm() as f64, 64, 40);
        assert_eq!(layers.len(), images.len());
        for (paths, img) in layers.iter().zip(&images) {
            let mut got = vec![false; 64 * 40];
            for path in paths {
                fill(path, 64, 40, &mut got);
            }
            let want: Vec<bool> = img.iter().map(|&g| g >= LIT).collect();
            assert_eq!(got, want);
        }
    }

    #[test]
    fn millimetres_print_like_the_slicer_writes_them() {
        assert_eq!(fixed3(-12.3456), "-12.346");
        assert_eq!(fixed3(0.1), "0.1");
        assert_eq!(fixed3(-0.0002), "0");
        assert_eq!(fixed3(60.25), "60.25");
        assert_eq!(fixed3(96.0), "96");
    }
}
