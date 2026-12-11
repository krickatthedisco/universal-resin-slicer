//! FlashForge `.svgx`: a 28-byte header, two BMP previews, then an SVG
//! document with the print's parameters and one group of paths per layer.
//! The paths outline the lit area in millimetres from the middle of the
//! screen, each filled even-odd; a pixel is lit when its centre falls
//! inside. The format holds no gray and no lifts.

use super::{Bytes, Parts, Pixels, Runs, base_settings, decode_all, picture_file};
use crate::printer::PrintFormat;
use anyhow::{Context, Result, ensure};

const MAGIC: &[u8] = b"DLP-II";

pub(super) fn recognizes(data: &[u8]) -> bool {
    data.starts_with(MAGIC)
}

/// An attribute of the first `<element ...>`, its entities undone.
fn attribute(xml: &str, element: &str, name: &str) -> Option<String> {
    let start = xml.find(&format!("<{element} "))?;
    let tag = &xml[start..start + xml[start..].find('>')?];
    let key = format!(" {name}=\"");
    let from = tag.find(&key)? + key.len();
    let value = &tag[from..from + tag[from..].find('"')?];
    Some(
        value
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&"),
    )
}

pub(super) fn read(data: &[u8]) -> Result<Parts> {
    let b = Bytes(data);
    let (small, large, doc_at) = (
        b.u32(16)? as usize,
        b.u32(20)? as usize,
        b.u32(24)? as usize,
    );
    ensure!(
        doc_at >= 28 && doc_at < data.len(),
        "the document starts at byte {doc_at}"
    );
    let preview = [large, small]
        .into_iter()
        .filter(|&at| at >= 28 && at < doc_at)
        .find_map(|at| {
            let end = if at == small && large > small {
                large.min(doc_at)
            } else {
                doc_at
            };
            picture_file(&data[at..end])
        });
    let doc = String::from_utf8_lossy(&data[doc_at..]);
    let num = |element: &str, name: &str| {
        attribute(&doc, element, name)
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
    };
    let width = num("printparams", "resolutionx").unwrap_or(0.0) as u32;
    let height = num("printparams", "resolutiony").unwrap_or(0.0) as u32;
    super::chitu::check_screen(width, height, 1)?;
    let size = [
        num("printparams", "displaywidth").unwrap_or(0.0),
        num("printparams", "displayheight").unwrap_or(0.0),
        num("printparams", "machinez").unwrap_or(0.0),
    ];
    ensure!(
        size[0] > 0.0 && size[1] > 0.0,
        "the file gives no screen size"
    );
    let mut s = base_settings();
    s.layer_mm = num("printparams", "layerheight").unwrap_or(s.layer_mm);
    s.bottom_layers = num("projectiontime", "attachlayer").unwrap_or(1.0).max(0.0) as u32;
    s.transition_layers = num("projectiontime", "buildinlayer")
        .unwrap_or(0.0)
        .max(0.0) as u32;
    s.bottom_exposure_s = num("projectiontime", "attachtime").unwrap_or(s.bottom_exposure_s);
    s.exposure_s = num("projectiontime", "basetime").unwrap_or(s.exposure_s);
    s.resin = attribute(&doc, "printparams", "materialname").unwrap_or_default();
    let printer = attribute(&doc, "printparams", "machinename").unwrap_or_default();

    // Each layer's group, in order.
    let groups: Vec<&str> = doc
        .split("<g id=\"layer-")
        .skip(1)
        .map(|g| &g[..g.find("</g>").unwrap_or(g.len())])
        .collect();
    ensure!(!groups.is_empty(), "the document holds no layers");
    let screen = Screen {
        width,
        height,
        pixel_x: size[0] as f64 / width as f64,
        pixel_y: size[1] as f64 / height as f64,
    };
    let pixels = decode_all(&groups, |_, group| layer(group, screen))?;
    let count = pixels.len();
    Ok(Parts {
        format: PrintFormat::Svgx,
        kind: "SVGX".into(),
        printer,
        size_mm: size,
        version: 0,
        settings: s.clone(),
        width,
        height,
        steps: super::steps_from_settings(&s, count),
        pixels,
        preview,
    })
}

#[derive(Clone, Copy)]
struct Screen {
    width: u32,
    height: u32,
    pixel_x: f64,
    pixel_y: f64,
}

/// One layer's paths filled into pixels.
fn layer(group: &str, screen: Screen) -> Result<Pixels> {
    let (w, h) = (screen.width as usize, screen.height as usize);
    let mut img = vec![0u8; w * h];
    let (half_x, half_y) = (
        w as f64 * screen.pixel_x / 2.0,
        h as f64 * screen.pixel_y / 2.0,
    );
    for part in group.split("<path").skip(1) {
        let Some(start) = part.find(" d=\"") else {
            continue;
        };
        let d = &part[start + 4..];
        let d = &d[..d.find('"').context("a path's outline is not closed")?];
        let outlines: Vec<Vec<(f64, f64)>> = path_outlines(d)
            .into_iter()
            .map(|outline| {
                outline
                    .into_iter()
                    .map(|(x, y)| ((x + half_x) / screen.pixel_x, (y + half_y) / screen.pixel_y))
                    .collect()
            })
            .collect();
        fill_even_odd(&outlines, w, h, &mut img);
    }
    let mut runs = Runs::new(w * h);
    runs.push_image(&img);
    Ok(runs.finish())
}

/// The closed outlines of SVG path data, as their corners. Lines are
/// followed exactly; a curve is taken as a line to its end.
fn path_outlines(d: &str) -> Vec<Vec<(f64, f64)>> {
    fn close(current: &mut Vec<(f64, f64)>, outlines: &mut Vec<Vec<(f64, f64)>>) {
        if current.len() >= 3 {
            outlines.push(std::mem::take(current));
        }
        current.clear();
    }
    let mut t = Tokens { rest: d };
    let mut outlines = Vec::new();
    let mut current: Vec<(f64, f64)> = Vec::new();
    let (mut at, mut start) = ((0.0f64, 0.0f64), (0.0f64, 0.0f64));
    let mut command = 'M';
    while let Some(next) = t.peek() {
        if next.is_ascii_alphabetic() && !matches!(next, 'e' | 'E') {
            t.bump();
            command = next;
            if matches!(next, 'Z' | 'z') {
                close(&mut current, &mut outlines);
                at = start;
            }
            continue;
        }
        // Numbers: the arguments of the command before them, repeated.
        let upper = command.to_ascii_uppercase();
        let count = match upper {
            'M' | 'L' | 'T' => 2,
            'H' | 'V' => 1,
            'C' => 6,
            'S' | 'Q' => 4,
            'A' => 7,
            _ => break,
        };
        let mut v = [0.0f64; 7];
        for slot in v.iter_mut().take(count) {
            match t.number() {
                Some(n) => *slot = n,
                None => {
                    close(&mut current, &mut outlines);
                    return outlines;
                }
            }
        }
        let base = if command.is_ascii_lowercase() {
            at
        } else {
            (0.0, 0.0)
        };
        let point = match upper {
            'M' | 'L' | 'T' => (v[0] + base.0, v[1] + base.1),
            'H' => (v[0] + base.0, at.1),
            'V' => (at.0, v[0] + base.1),
            'C' => (v[4] + base.0, v[5] + base.1),
            'S' | 'Q' => (v[2] + base.0, v[3] + base.1),
            _ => (v[5] + base.0, v[6] + base.1),
        };
        if upper == 'M' {
            close(&mut current, &mut outlines);
            start = point;
            // Pairs after a move's first point are lines.
            command = if command == 'm' { 'l' } else { 'L' };
        }
        current.push(point);
        at = point;
    }
    close(&mut current, &mut outlines);
    outlines
}

/// Path data read a command letter or a number at a time.
struct Tokens<'a> {
    rest: &'a str,
}

impl Tokens<'_> {
    fn skip(&mut self) {
        self.rest = self
            .rest
            .trim_start_matches(|c: char| c.is_whitespace() || c == ',');
    }

    fn peek(&mut self) -> Option<char> {
        self.skip();
        self.rest.chars().next()
    }

    fn bump(&mut self) {
        let len = self.rest.chars().next().map_or(0, char::len_utf8);
        self.rest = &self.rest[len..];
    }

    /// The next number, if a number comes next.
    fn number(&mut self) -> Option<f64> {
        self.skip();
        let bytes = self.rest.as_bytes();
        let (mut end, mut dot, mut exp) = (0usize, false, false);
        while let Some(&c) = bytes.get(end) {
            let ok = c.is_ascii_digit()
                || ((c == b'-' || c == b'+')
                    && (end == 0 || matches!(bytes[end - 1], b'e' | b'E')))
                || (c == b'.' && !dot && !exp)
                || ((c == b'e' || c == b'E') && !exp && end > 0);
            if !ok {
                break;
            }
            dot |= c == b'.';
            exp |= c == b'e' || c == b'E';
            end += 1;
        }
        let value = self.rest[..end].parse::<f64>().ok()?;
        self.rest = &self.rest[end..];
        Some(value)
    }
}

/// Light the pixels whose centres lie inside `outlines`, even-odd.
fn fill_even_odd(outlines: &[Vec<(f64, f64)>], w: usize, h: usize, img: &mut [u8]) {
    // Edges by the first row whose centre they cross: rows y with
    // y_min <= y + 0.5 < y_max.
    let mut edges: Vec<(usize, usize, f64, f64, f64)> = Vec::new();
    for outline in outlines {
        for k in 0..outline.len() {
            let (a, b) = (outline[k], outline[(k + 1) % outline.len()]);
            if a.1 == b.1 {
                continue;
            }
            let (top, bottom) = if a.1 < b.1 { (a, b) } else { (b, a) };
            let first = (top.1 - 0.5).ceil().max(0.0);
            let end = ((bottom.1 - 0.5).ceil()).min(h as f64);
            if first >= end {
                continue;
            }
            let slope = (bottom.0 - top.0) / (bottom.1 - top.1);
            edges.push((first as usize, end as usize, top.0, top.1, slope));
        }
    }
    edges.sort_by_key(|e| e.0);
    let mut active: Vec<usize> = Vec::new();
    let mut next = 0;
    let mut xs: Vec<f64> = Vec::new();
    let Some(first_row) = edges.first().map(|e| e.0) else {
        return;
    };
    let last_row = edges.iter().map(|e| e.1).max().unwrap_or(0);
    for y in first_row..last_row {
        while next < edges.len() && edges[next].0 == y {
            active.push(next);
            next += 1;
        }
        active.retain(|&e| edges[e].1 > y);
        let cy = y as f64 + 0.5;
        xs.clear();
        xs.extend(active.iter().map(|&e| {
            let (_, _, x0, y0, slope) = edges[e];
            x0 + (cy - y0) * slope
        }));
        xs.sort_by(f64::total_cmp);
        let row = &mut img[y * w..(y + 1) * w];
        for pair in xs.chunks_exact(2) {
            // Centres strictly between the crossings.
            let from = ((pair[0] - 0.5).floor() + 1.0).max(0.0) as usize;
            let to = ((pair[1] - 0.5).ceil()).clamp(0.0, w as f64) as usize;
            if from < to {
                for px in &mut row[from..to] {
                    *px ^= 255;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_data_in_any_spelling() {
        let square = vec![(0.0, 0.0), (2.0, 0.0), (2.0, 2.0), (0.0, 2.0)];
        for d in [
            "M 0 0 L 2 0 2 2 0 2 Z",
            "M0,0 L2,0 L2,2 L0,2 z",
            "M0 0 H2 V2 H0 Z",
            "m0 0 l2 0 0 2 -2 0 z",
            "M0 0 2 0 2 2 0 2Z",
        ] {
            assert_eq!(path_outlines(d), vec![square.clone()], "{d}");
        }
        let two = path_outlines("M 0 0 L 4 0 4 4 0 4 Z M 1 1 L 1 3 3 3 3 1 Z");
        assert_eq!(two.len(), 2);
        assert_eq!(two[1][0], (1.0, 1.0));
    }

    #[test]
    fn holes_stay_dark() {
        let (w, h) = (6usize, 6usize);
        let mut img = vec![0u8; w * h];
        let outer = vec![(0.25, 0.25), (5.75, 0.25), (5.75, 5.75), (0.25, 5.75)];
        let hole = vec![(2.25, 2.25), (2.25, 3.75), (3.75, 3.75), (3.75, 2.25)];
        fill_even_odd(&[outer, hole], w, h, &mut img);
        for y in 0..h {
            for x in 0..w {
                let inside_hole = (2..4).contains(&x) && (2..4).contains(&y);
                assert_eq!(img[y * w + x] == 255, !inside_hole, "({x}, {y})");
            }
        }
    }
}
