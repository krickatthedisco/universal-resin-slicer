//! Drawing on a print's layers a pixel at a time: brush dabs, strokes,
//! boxes and fills, on one layer or on a run of them. Marks are placed in
//! plate pixels, the way Preview shows a layer, whichever way round the
//! printer keeps its images. A layer's lit area, the print's volume and
//! the islands follow each change, and every change can be put back.

use crate::open::{Pixels, Runs};
use crate::printer::Machine;
use crate::slice::{self, Island, Slice};
use rayon::prelude::*;
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicBool, Ordering};

/// The gray a pixel ends up with: layers keep sixteen levels.
pub fn kept_gray(gray: u8) -> u8 {
    ((gray as u32 * 15 + 127) / 255 * 17) as u8
}

/// What a stroke is drawn with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Brush {
    /// Pixels across.
    pub size: u32,
    /// Square instead of round.
    pub square: bool,
    /// How much taller than wide a pixel is. A round brush stays round on
    /// the screen, so on tall pixels it spans fewer rows than columns.
    pub aspect: f32,
    /// The gray laid down; 0 darkens.
    pub gray: u8,
}

impl Brush {
    /// Rows the brush spans.
    pub fn rows(&self) -> u32 {
        let aspect = if self.aspect.is_finite() && self.aspect > 0.0 {
            self.aspect
        } else {
            1.0
        };
        ((self.size.max(1) as f32 / aspect).round() as u32).max(1)
    }

    /// Where a dab near `at` is centred: on a pixel's middle when it spans
    /// an odd number of pixels, on a corner when even, so it covers
    /// exactly its size.
    pub fn snap(&self, at: [f32; 2]) -> [f32; 2] {
        fn snap(v: f32, n: u32) -> f32 {
            if n % 2 == 1 {
                v.floor() + 0.5
            } else {
                v.round()
            }
        }
        [snap(at[0], self.size.max(1)), snap(at[1], self.rows())]
    }
}

/// One mark of a stroke, in plate pixels: x to the right and y down, as
/// Preview shows a layer. Dabs snap to the pixel grid.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mark {
    /// One dab of the brush.
    Dab([f32; 2]),
    /// Dabs all the way from one point to another.
    Line([f32; 2], [f32; 2]),
    /// Every pixel from one corner pixel to the other, both included.
    Box([i32; 2], [i32; 2]),
    /// The connected lit area that holds a pixel, or the dark one, joined
    /// side to side.
    Fill([i32; 2]),
}

/// A layer's pixels seen in plate pixels: the printer may keep the image
/// running right to left or bottom to top.
pub struct Canvas<'a> {
    pixels: &'a mut [u8],
    width: usize,
    height: usize,
    flip_x: bool,
    flip_y: bool,
}

impl<'a> Canvas<'a> {
    /// `pixels` laid out as Preview shows them.
    pub fn plate(pixels: &'a mut [u8], width: u32, height: u32) -> Self {
        Self::flipped(pixels, width, height, false, false)
    }

    /// `pixels` laid out as `machine`'s files keep them.
    pub fn kept(pixels: &'a mut [u8], width: u32, height: u32, machine: Machine) -> Self {
        let (flip_x, flip_y) = slice::plate_axis_flips(machine);
        Self::flipped(pixels, width, height, flip_x, flip_y)
    }

    fn flipped(pixels: &'a mut [u8], width: u32, height: u32, flip_x: bool, flip_y: bool) -> Self {
        let (width, height) = (width as usize, height as usize);
        assert!(
            pixels.len() >= width * height,
            "a canvas larger than its pixels"
        );
        Self {
            pixels,
            width,
            height,
            flip_x,
            flip_y,
        }
    }

    /// The gray of plate pixel `(x, y)`, or None off the layer.
    pub fn get(&self, x: i32, y: i32) -> Option<u8> {
        if x < 0 || y < 0 || x as usize >= self.width || y as usize >= self.height {
            return None;
        }
        let (x, y) = self.kept_at(x as usize, y as usize);
        Some(self.pixels[y * self.width + x])
    }

    fn kept_at(&self, x: usize, y: usize) -> (usize, usize) {
        (
            if self.flip_x { self.width - 1 - x } else { x },
            if self.flip_y { self.height - 1 - y } else { y },
        )
    }

    /// Plate pixels `x0..x1` of row `y` set to `gray`; true if one changed.
    fn set_run(&mut self, x0: usize, x1: usize, y: usize, gray: u8) -> bool {
        let x1 = x1.min(self.width);
        if x0 >= x1 || y >= self.height {
            return false;
        }
        let (a, b) = if self.flip_x {
            (self.width - x1, self.width - x0)
        } else {
            (x0, x1)
        };
        let row = self.kept_at(0, y).1 * self.width;
        let run = &mut self.pixels[row + a..row + b];
        if run.iter().all(|&p| p == gray) {
            return false;
        }
        run.fill(gray);
        true
    }

    /// Lay `mark` down with `brush`; true if any pixel changed.
    pub fn draw(&mut self, brush: Brush, mark: Mark) -> bool {
        match mark {
            Mark::Dab(at) => self.dab(brush, brush.snap(at)),
            Mark::Line(from, to) => self.line(brush, from, to),
            Mark::Box(a, b) => self.fill_box(a, b, brush.gray),
            Mark::Fill(at) => self.flood(at, brush.gray),
        }
    }

    /// One dab centred on the snapped point `c`: the pixels whose middles
    /// fall inside the brush.
    fn dab(&mut self, brush: Brush, c: [f32; 2]) -> bool {
        let rx = brush.size.max(1) as f32 * 0.5;
        let ry = brush.rows() as f32 * 0.5;
        let (w, h) = (self.width as i64, self.height as i64);
        let y0 = ((c[1] - ry - 0.5).ceil() as i64).max(0);
        let y1 = ((c[1] + ry - 0.5).floor() as i64).min(h - 1);
        let mut changed = false;
        for y in y0..=y1 {
            let half = if brush.square {
                rx
            } else {
                let dy = (y as f32 + 0.5 - c[1]) / ry;
                if dy.abs() > 1.0 {
                    continue;
                }
                rx * (1.0 - dy * dy).sqrt()
            };
            let x0 = ((c[0] - half - 0.5).ceil() as i64).max(0);
            let x1 = ((c[0] + half - 0.5).floor() as i64).min(w - 1);
            if x0 <= x1 {
                changed |= self.set_run(x0 as usize, x1 as usize + 1, y as usize, brush.gray);
            }
        }
        changed
    }

    /// Dabs half a pixel apart from `from` to `to`, so none is skipped.
    fn line(&mut self, brush: Brush, from: [f32; 2], to: [f32; 2]) -> bool {
        let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
        let steps = (dx.abs().max(dy.abs()) * 2.0).ceil();
        let steps = if steps.is_finite() {
            (steps as usize).clamp(1, 1 << 20)
        } else {
            1
        };
        let mut changed = false;
        let mut last = None;
        for k in 0..=steps {
            let t = k as f32 / steps as f32;
            let at = brush.snap([from[0] + dx * t, from[1] + dy * t]);
            if last != Some(at) {
                changed |= self.dab(brush, at);
                last = Some(at);
            }
        }
        changed
    }

    fn fill_box(&mut self, a: [i32; 2], b: [i32; 2], gray: u8) -> bool {
        let (w, h) = (self.width as i32, self.height as i32);
        let (x0, x1) = (a[0].min(b[0]).max(0), a[0].max(b[0]).min(w - 1));
        let (y0, y1) = (a[1].min(b[1]).max(0), a[1].max(b[1]).min(h - 1));
        let mut changed = false;
        if x0 <= x1 {
            for y in y0..=y1 {
                changed |= self.set_run(x0 as usize, x1 as usize + 1, y as usize, gray);
            }
        }
        changed
    }

    /// The area joined side to side to plate pixel `at` that is lit, or
    /// dark, as that pixel is, set to `gray`.
    fn flood(&mut self, at: [i32; 2], gray: u8) -> bool {
        if self.get(at[0], at[1]).is_none() {
            return false;
        }
        // Joined pixels stay joined however the image is flipped, so the
        // fill runs on the pixels as they are kept.
        let (x, y) = self.kept_at(at[0] as usize, at[1] as usize);
        let w = self.width;
        let lit = self.pixels[y * w + x] > 0;
        let inside = |p: u8| (p > 0) == lit;
        let mut seen = vec![0u64; (w * self.height).div_ceil(64)];
        let is_seen = |seen: &[u64], i: usize| (seen[i >> 6] >> (i & 63)) & 1 != 0;
        let mut stack = vec![(x, y)];
        let mut changed = false;
        while let Some((x, y)) = stack.pop() {
            let row = y * w;
            if is_seen(&seen, row + x) || !inside(self.pixels[row + x]) {
                continue;
            }
            // The whole run of the area through this pixel.
            let (mut l, mut r) = (x, x + 1);
            while l > 0 && !is_seen(&seen, row + l - 1) && inside(self.pixels[row + l - 1]) {
                l -= 1;
            }
            while r < w && !is_seen(&seen, row + r) && inside(self.pixels[row + r]) {
                r += 1;
            }
            for i in row + l..row + r {
                seen[i >> 6] |= 1 << (i & 63);
            }
            let run = &mut self.pixels[row + l..row + r];
            if run.iter().any(|&p| p != gray) {
                run.fill(gray);
                changed = true;
            }
            // One seed for each stretch of the area in the rows either side.
            for ny in [y.wrapping_sub(1), y + 1] {
                if ny >= self.height {
                    continue;
                }
                let next = ny * w;
                let mut nx = l;
                while nx < r {
                    let open =
                        |nx: usize| !is_seen(&seen, next + nx) && inside(self.pixels[next + nx]);
                    if open(nx) {
                        stack.push((nx, ny));
                        while nx < r && open(nx) {
                            nx += 1;
                        }
                    } else {
                        nx += 1;
                    }
                }
            }
        }
        changed
    }
}

/// A layer's pixels and what follows from them, kept to put back.
#[derive(Clone, Debug)]
struct Drawn {
    rle: Vec<u8>,
    nonzero: u32,
    coverage: f64,
    islands: Vec<Island>,
}

/// A change to some of a print's layers. It holds each layer it touched as
/// it was before, and once put back, as it was after, so the same call
/// undoes and redoes it.
#[derive(Clone, Debug)]
pub struct Edit {
    layers: Vec<(usize, Drawn)>,
    /// The change in the print's resin, in millilitres.
    ml: f32,
    /// Layers whose pixels changed, lowest first.
    pub drawn: Vec<usize>,
    /// Pixels lit less pixels darkened, over the layers drawn.
    pub lit: i64,
}

impl Edit {
    /// Memory the edit holds on to, in bytes.
    pub fn bytes(&self) -> usize {
        self.layers
            .iter()
            .map(|(_, d)| {
                d.rle.len()
                    + d.islands.len() * std::mem::size_of::<Island>()
                    + std::mem::size_of::<Drawn>()
            })
            .sum()
    }

    /// Swap the layers back to how the edit holds them: undoes the edit,
    /// and called again, does it again.
    pub fn swap(&mut self, slice: &mut Slice) {
        for (index, kept) in &mut self.layers {
            if let Some(layer) = slice.layers.get_mut(*index) {
                std::mem::swap(&mut layer.rle, &mut kept.rle);
                std::mem::swap(&mut layer.nonzero, &mut kept.nonzero);
                std::mem::swap(&mut layer.coverage, &mut kept.coverage);
                std::mem::swap(&mut layer.islands, &mut kept.islands);
            }
        }
        slice.cured_ml -= self.ml;
        self.ml = -self.ml;
        self.lit = -self.lit;
    }
}

/// New pixels for some layers, and the islands that follow from them,
/// worked out apart from the slice so the window can go on meanwhile.
pub struct Redrawn {
    /// Layers whose pixels change, lowest first.
    pixels: Vec<(usize, Pixels)>,
    /// The islands of those layers and of the layers just above them.
    islands: Vec<(usize, Vec<Island>)>,
}

impl Redrawn {
    /// How many layers' pixels change.
    pub fn layers(&self) -> usize {
        self.pixels.len()
    }
}

/// Work out `marks` laid down with `brush` on the layers `range` of
/// `slice`, which are kept the way `machine`'s files keep them, and the
/// islands of the layers drawn and of the layers just above them. None if
/// no pixel changes.
pub fn redraw(
    slice: &Slice,
    machine: Machine,
    range: RangeInclusive<usize>,
    brush: Brush,
    marks: &[Mark],
) -> Result<Option<Redrawn>, String> {
    let n = slice.layers.len();
    if n == 0 || marks.is_empty() {
        return Ok(None);
    }
    let (first, last) = (*range.start(), (*range.end()).min(n - 1));
    if first > last {
        return Ok(None);
    }
    let (w, h) = (slice.width, slice.height);
    let total = w as usize * h as usize;
    let layers = &slice.layers;
    let pixels: Vec<(usize, Pixels)> = (first..=last)
        .into_par_iter()
        .map(|i| -> Result<Option<(usize, Pixels)>, String> {
            let mut img = slice::decode_rle(&layers[i].rle, w, h)?;
            let mut canvas = Canvas::kept(&mut img, w, h, machine);
            let mut changed = false;
            for &mark in marks {
                changed |= canvas.draw(brush, mark);
            }
            if !changed {
                return Ok(None);
            }
            let mut runs = Runs::new(total);
            runs.push_image(&img);
            Ok(Some((i, runs.finish())))
        })
        .collect::<Result<Vec<_>, String>>()?
        .into_iter()
        .flatten()
        .collect();
    if pixels.is_empty() {
        return Ok(None);
    }
    // An island leans on the layer below it, so the layer above each one
    // drawn is looked at again too.
    let mut touched: Vec<usize> = pixels
        .iter()
        .flat_map(|&(i, _)| [i, i + 1])
        .filter(|&i| i < n)
        .collect();
    touched.dedup();
    let runs_of = |i: usize| -> &[u8] {
        match pixels.binary_search_by_key(&i, |(j, _)| *j) {
            Ok(k) => &pixels[k].1.rle,
            Err(_) => &layers[i].rle,
        }
    };
    let islands = touched
        .par_iter()
        .map(|&i| {
            if i == 0 {
                return Ok((i, Vec::new()));
            }
            let layer = &layers[i];
            let z = layer.z_top_mm - layer.thickness_mm * 0.5;
            slice::islands_in(runs_of(i), runs_of(i - 1), w, h, machine, z).map(|found| (i, found))
        })
        .collect::<Result<_, String>>()?;
    Ok(Some(Redrawn { pixels, islands }))
}

/// Put `redrawn` into `slice`, whose layers `machine` keeps. The edit it
/// returns puts the layers back.
pub fn apply(slice: &mut Slice, machine: Machine, redrawn: Redrawn) -> Edit {
    let n = slice.layers.len();
    let before: Vec<(usize, Drawn)> = redrawn
        .islands
        .iter()
        .filter(|(i, _)| *i < n)
        .map(|&(i, _)| {
            let l = &slice.layers[i];
            (
                i,
                Drawn {
                    rle: l.rle.clone(),
                    nonzero: l.nonzero,
                    coverage: l.coverage,
                    islands: l.islands.clone(),
                },
            )
        })
        .collect();
    let pixel_mm2 = machine.pixel_mm() as f64 * machine.pixel_mm_y() as f64;
    let (mut mm3, mut lit) = (0.0f64, 0i64);
    let mut drawn = Vec::with_capacity(redrawn.pixels.len());
    for (i, px) in redrawn.pixels {
        let Some(layer) = slice.layers.get_mut(i) else {
            continue;
        };
        mm3 += (px.coverage - layer.coverage) * pixel_mm2 * layer.thickness_mm as f64;
        lit += px.nonzero as i64 - layer.nonzero as i64;
        layer.rle = px.rle;
        layer.nonzero = px.nonzero;
        layer.coverage = px.coverage;
        drawn.push(i);
    }
    for (i, found) in redrawn.islands {
        if let Some(layer) = slice.layers.get_mut(i) {
            layer.islands = found;
        }
    }
    let ml = (mm3 / 1000.0) as f32;
    slice.cured_ml += ml;
    Edit {
        layers: before,
        ml,
        drawn,
        lit,
    }
}

/// Lay `marks` down with `brush` on the layers `range` of `slice` at once:
/// [`redraw`], then [`apply`].
pub fn draw(
    slice: &mut Slice,
    machine: Machine,
    range: RangeInclusive<usize>,
    brush: Brush,
    marks: &[Mark],
) -> Result<Option<Edit>, String> {
    Ok(redraw(slice, machine, range, brush, marks)?.map(|r| apply(slice, machine, r)))
}

/// Every layer's islands, as slicing marks them, for layers that came
/// from a print file. Stops early with an error once `cancel` is set.
pub fn find_islands(
    slice: &Slice,
    machine: Machine,
    cancel: &AtomicBool,
) -> Result<Vec<Vec<Island>>, String> {
    let layers = &slice.layers;
    (0..layers.len())
        .into_par_iter()
        .map(|i| {
            if cancel.load(Ordering::Relaxed) {
                return Err("stopped".to_string());
            }
            if i == 0 {
                return Ok(Vec::new());
            }
            let layer = &layers[i];
            let z = layer.z_top_mm - layer.thickness_mm * 0.5;
            slice::islands_in(
                &layer.rle,
                &layers[i - 1].rle,
                slice.width,
                slice.height,
                machine,
                z,
            )
        })
        .collect()
}

/// Darken every unsupported island (or only tiny ones up to `max_area_px`)
/// across all layers of `slice`, returning a single undoable [`Redrawn`].
pub fn erase_islands(
    slice: &Slice,
    machine: Machine,
    max_area_px: Option<u32>,
) -> Result<Option<Redrawn>, String> {
    let n = slice.layers.len();
    if n < 2 {
        return Ok(None);
    }
    let (w, h) = (slice.width, slice.height);
    let (wi, hi) = (w as usize, h as usize);
    let total = wi * hi;
    let layers = &slice.layers;
    let targets: Vec<usize> = (1..n)
        .filter(|&i| {
            layers[i]
                .islands
                .iter()
                .any(|isl| max_area_px.is_none_or(|m| isl.area_px <= m))
        })
        .collect();
    if targets.is_empty() {
        return Ok(None);
    }
    let pixels: Vec<(usize, Pixels)> = targets
        .into_par_iter()
        .map(|i| -> Result<Option<(usize, Pixels)>, String> {
            let mut img = slice::decode_rle(&layers[i].rle, w, h)?;
            let prev = slice::decode_rle(&layers[i - 1].rle, w, h)?;
            let mut visited = vec![false; total];
            let mut queue: Vec<usize> = Vec::new();
            let mut comp: Vec<usize> = Vec::new();
            let mut changed = false;
            for isl in &layers[i].islands {
                if max_area_px.is_some_and(|m| isl.area_px > m) {
                    continue;
                }
                let x0 = isl.bbox[0].clamp(0, w as i32 - 1) as usize;
                let y0 = isl.bbox[1].clamp(0, h as i32 - 1) as usize;
                let x1 = isl.bbox[2].clamp(0, w as i32 - 1) as usize;
                let y1 = isl.bbox[3].clamp(0, h as i32 - 1) as usize;
                for y in y0..=y1 {
                    for x in x0..=x1 {
                        let idx = y * wi + x;
                        if img[idx] == 0 || visited[idx] {
                            continue;
                        }
                        visited[idx] = true;
                        queue.clear();
                        comp.clear();
                        queue.push(idx);
                        let mut supported = false;
                        let mut qi = 0;
                        while qi < queue.len() {
                            let cur = queue[qi];
                            qi += 1;
                            comp.push(cur);
                            if prev[cur] != 0 {
                                supported = true;
                            }
                            let cx = cur % wi;
                            let cy = cur / wi;
                            if cx > 0 {
                                let nb = cur - 1;
                                if img[nb] != 0 && !visited[nb] {
                                    visited[nb] = true;
                                    queue.push(nb);
                                }
                            }
                            if cx + 1 < wi {
                                let nb = cur + 1;
                                if img[nb] != 0 && !visited[nb] {
                                    visited[nb] = true;
                                    queue.push(nb);
                                }
                            }
                            if cy > 0 {
                                let nb = cur - wi;
                                if img[nb] != 0 && !visited[nb] {
                                    visited[nb] = true;
                                    queue.push(nb);
                                }
                            }
                            if cy + 1 < hi {
                                let nb = cur + wi;
                                if img[nb] != 0 && !visited[nb] {
                                    visited[nb] = true;
                                    queue.push(nb);
                                }
                            }
                        }
                        if !supported && max_area_px.is_none_or(|m| comp.len() as u32 <= m) {
                            for &p in &comp {
                                img[p] = 0;
                            }
                            changed = true;
                        }
                    }
                }
            }
            if !changed {
                return Ok(None);
            }
            let mut runs = Runs::new(total);
            runs.push_image(&img);
            Ok(Some((i, runs.finish())))
        })
        .collect::<Result<Vec<_>, String>>()?
        .into_iter()
        .flatten()
        .collect();
    if pixels.is_empty() {
        return Ok(None);
    }
    let mut touched: Vec<usize> = pixels
        .iter()
        .flat_map(|&(i, _)| [i, i + 1])
        .filter(|&i| i < n)
        .collect();
    touched.sort_unstable();
    touched.dedup();
    let runs_of = |i: usize| -> &[u8] {
        match pixels.binary_search_by_key(&i, |(j, _)| *j) {
            Ok(k) => &pixels[k].1.rle,
            Err(_) => &layers[i].rle,
        }
    };
    let islands = touched
        .par_iter()
        .map(|&i| {
            if i == 0 {
                return Ok((i, Vec::new()));
            }
            let layer = &layers[i];
            let z = layer.z_top_mm - layer.thickness_mm * 0.5;
            slice::islands_in(runs_of(i), runs_of(i - 1), w, h, machine, z).map(|found| (i, found))
        })
        .collect::<Result<_, String>>()?;
    Ok(Some(Redrawn { pixels, islands }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::printer::PrintSettings;
    use crate::slice::Layer;

    fn brush(size: u32, square: bool) -> Brush {
        Brush {
            size,
            square,
            aspect: 1.0,
            gray: 255,
        }
    }

    fn lit(img: &[u8]) -> usize {
        img.iter().filter(|&&p| p > 0).count()
    }

    /// Lit pixels in a picture, a row a line, for failure messages.
    fn picture(img: &[u8], w: usize) -> String {
        img.chunks(w)
            .map(|row| {
                row.iter()
                    .map(|&p| if p > 0 { '#' } else { '.' })
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn dabs_cover_their_size() {
        let (w, h) = (20u32, 20u32);
        for (size, square, want) in [
            (1, false, 1),
            (2, false, 4),
            (3, false, 9),
            (4, false, 12),
            (4, true, 16),
            (5, false, 21),
        ] {
            let mut img = vec![0u8; (w * h) as usize];
            let mut canvas = Canvas::plate(&mut img, w, h);
            assert!(canvas.draw(brush(size, square), Mark::Dab([9.7, 9.2])));
            assert_eq!(
                lit(&img),
                want,
                "size {size}\n{}",
                picture(&img, w as usize)
            );
        }
        // Pixels a quarter taller than wide: a round dab spans fewer rows.
        let mut img = vec![0u8; (w * h) as usize];
        let tall = Brush {
            aspect: 1.25,
            ..brush(5, true)
        };
        Canvas::plate(&mut img, w, h).draw(tall, Mark::Dab([10.0, 10.0]));
        assert_eq!(lit(&img), 5 * 4);
        // A dab at the edge stays on the layer.
        let mut img = vec![0u8; (w * h) as usize];
        Canvas::plate(&mut img, w, h).draw(brush(5, true), Mark::Dab([0.2, 19.9]));
        assert_eq!(lit(&img), 3 * 3);
    }

    #[test]
    fn a_line_leaves_no_gaps() {
        let (w, h) = (40u32, 12u32);
        let mut img = vec![0u8; (w * h) as usize];
        Canvas::plate(&mut img, w, h).draw(brush(1, false), Mark::Line([2.5, 3.5], [37.5, 8.5]));
        let wu = w as usize;
        // Every column from 2 to 37 has a lit pixel, and only one or two.
        for x in 2..=37 {
            let column = (0..h as usize).filter(|&y| img[y * wu + x] > 0).count();
            assert!(
                (1..=2).contains(&column),
                "column {x}\n{}",
                picture(&img, wu)
            );
        }
        assert_eq!(img[3 * wu + 2], 255);
        assert_eq!(img[8 * wu + 37], 255);
    }

    #[test]
    fn marks_land_alike_however_the_printer_keeps_layers() {
        let (w, h) = (23u32, 17u32);
        let mut base = vec![0u8; (w * h) as usize];
        // A ring with a hole, and a dot off to one side.
        Canvas::plate(&mut base, w, h).draw(brush(9, false), Mark::Dab([8.0, 8.0]));
        Canvas::plate(&mut base, w, h).draw(
            Brush {
                gray: 0,
                ..brush(3, false)
            },
            Mark::Dab([8.0, 8.0]),
        );
        Canvas::plate(&mut base, w, h).draw(brush(2, true), Mark::Dab([19.0, 3.0]));
        let marks = [
            (brush(3, false), Mark::Line([1.0, 15.0], [21.0, 12.0])),
            (brush(1, true), Mark::Box([12, 2], [15, 6])),
            (brush(1, true), Mark::Fill([8, 8])),
            (
                Brush {
                    gray: 0,
                    ..brush(1, true)
                },
                Mark::Fill([19, 3]),
            ),
        ];
        let mut plate = base.clone();
        for &(b, m) in &marks {
            Canvas::plate(&mut plate, w, h).draw(b, m);
        }
        for (flip_x, flip_y) in [(true, false), (false, true), (true, true)] {
            let wu = w as usize;
            let flip = |img: &[u8]| -> Vec<u8> {
                let mut out = vec![0u8; img.len()];
                for y in 0..h as usize {
                    for x in 0..wu {
                        let (fx, fy) = (
                            if flip_x { wu - 1 - x } else { x },
                            if flip_y { h as usize - 1 - y } else { y },
                        );
                        out[fy * wu + fx] = img[y * wu + x];
                    }
                }
                out
            };
            let mut kept = flip(&base);
            for &(b, m) in &marks {
                Canvas::flipped(&mut kept, w, h, flip_x, flip_y).draw(b, m);
            }
            assert_eq!(flip(&kept), plate, "flips {flip_x} {flip_y}");
        }
    }

    #[test]
    fn a_fill_takes_one_area_and_no_more() {
        let (w, h) = (16u32, 8u32);
        let wu = w as usize;
        let mut img = vec![0u8; (w * h) as usize];
        // A block with a hole in it, a second block touching it only at a
        // corner, and a gray pixel on the first one's edge.
        let mut canvas = Canvas::plate(&mut img, w, h);
        canvas.draw(brush(1, true), Mark::Box([1, 1], [5, 4]));
        canvas.draw(brush(1, true), Mark::Box([6, 5], [9, 7]));
        let dark = Brush {
            gray: 0,
            ..brush(1, true)
        };
        canvas.draw(dark, Mark::Dab([3.5, 2.5]));
        img[wu + 6] = 136;
        assert_eq!(lit(&img), 32, "\n{}", picture(&img, wu));
        let mut a = img.clone();
        assert!(Canvas::plate(&mut a, w, h).draw(dark, Mark::Fill([2, 2])));
        assert_eq!(lit(&a), 12, "\n{}", picture(&a, wu));
        // Lighting the dark round them leaves the hole dark.
        let mut b = img.clone();
        Canvas::plate(&mut b, w, h).draw(brush(1, true), Mark::Fill([15, 0]));
        assert_eq!(lit(&b), wu * h as usize - 1, "\n{}", picture(&b, wu));
        assert_eq!(b[2 * wu + 3], 0);
        // Lighting the hole lights it alone.
        let mut c = img.clone();
        Canvas::plate(&mut c, w, h).draw(brush(1, true), Mark::Fill([3, 2]));
        assert_eq!(lit(&c), 33, "\n{}", picture(&c, wu));
        // Filling with what is there already, or off the layer, changes nothing.
        let mut d = img.clone();
        assert!(!Canvas::plate(&mut d, w, h).draw(dark, Mark::Fill([15, 0])));
        assert!(!Canvas::plate(&mut d, w, h).draw(dark, Mark::Fill([99, 0])));
        assert_eq!(d, img);
    }

    fn machine(w: u32, h: u32) -> Machine {
        let mut m = Machine::from_profile(crate::catalog::find("elegoo-saturn-3-ultra").unwrap());
        m.res_x = w;
        m.res_y = h;
        m
    }

    fn slice_of(images: &[Vec<u8>], w: u32, h: u32) -> Slice {
        let s = PrintSettings::default();
        let layers = images
            .iter()
            .enumerate()
            .map(|(i, img)| {
                let mut runs = Runs::new(img.len());
                runs.push_image(img);
                let px = runs.finish();
                Layer {
                    index: i as u32,
                    z_top_mm: 0.05 * (i + 1) as f32,
                    thickness_mm: 0.05,
                    exposure_s: 2.0,
                    motion: s.layer_move(i as u32),
                    rle: px.rle,
                    nonzero: px.nonzero,
                    coverage: px.coverage,
                    islands: Vec::new(),
                    seals_cavity_px: 0,
                }
            })
            .collect();
        Slice {
            width: w,
            height: h,
            layers,
            cured_ml: 1.0,
            weight_g: 1.1,
            seconds: 100,
            warnings: Vec::new(),
            thumbnail: crate::thumbs::Picture::filled(4, 4, [0, 0, 0, 255]),
            cavity_ml: 0.0,
            sealed_layers: 0,
            cups: Vec::new(),
        }
    }

    #[test]
    fn drawing_on_layers_can_be_put_back() {
        let (w, h) = (32u32, 24u32);
        let m = machine(w, h);
        let mut block = vec![0u8; (w * h) as usize];
        // This printer keeps its layers turned half round.
        assert_eq!(slice::plate_axis_flips(m), (true, true));
        Canvas::kept(&mut block, w, h, m).draw(brush(1, true), Mark::Box([4, 4], [12, 12]));
        let mut slice = slice_of(&[block.clone(), block.clone(), block.clone()], w, h);
        let original = slice.clone();
        // A dot far from the block on the middle layer and the top one: an
        // island on the middle layer only.
        let dot = brush(4, true);
        let mut edit = draw(&mut slice, m, 1..=5, dot, &[Mark::Dab([24.0, 18.0])])
            .unwrap()
            .expect("pixels changed");
        assert_eq!(edit.drawn, vec![1, 2]);
        assert_eq!(edit.lit, 32);
        for i in 1..=2 {
            assert_eq!(slice.layers[i].nonzero, 81 + 16);
        }
        assert_eq!(slice.layers[1].islands.len(), 1);
        assert!(slice.layers[2].islands.is_empty());
        assert_eq!(slice.layers[1].islands[0].area_px, 16);
        let pixel_mm2 = m.pixel_mm() as f64 * m.pixel_mm_y() as f64;
        let want_ml = (32.0 * pixel_mm2 * 0.05 / 1000.0) as f32;
        assert!((slice.cured_ml - 1.0 - want_ml).abs() < 1e-6);
        let after = slice.clone();
        edit.swap(&mut slice);
        for (a, b) in slice.layers.iter().zip(&original.layers) {
            assert_eq!(a.rle, b.rle);
            assert_eq!((a.nonzero, a.islands.len()), (b.nonzero, b.islands.len()));
        }
        assert!((slice.cured_ml - original.cured_ml).abs() < 1e-6);
        edit.swap(&mut slice);
        for (a, b) in slice.layers.iter().zip(&after.layers) {
            assert_eq!(a.rle, b.rle);
            assert_eq!(a.islands.len(), b.islands.len());
        }
        assert!((slice.cured_ml - after.cured_ml).abs() < 1e-6);
        // Darkening the dot again on the middle layer clears its island.
        let erase = Brush { gray: 0, ..dot };
        draw(&mut slice, m, 1..=1, erase, &[Mark::Fill([24, 18])])
            .unwrap()
            .expect("pixels changed");
        assert!(slice.layers[1].islands.is_empty());
        // The top layer's dot now stands on nothing.
        assert_eq!(slice.layers[2].islands.len(), 1);
        // Marks off every layer change nothing.
        assert!(
            draw(&mut slice, m, 0..=2, dot, &[Mark::Dab([-40.0, -40.0])])
                .unwrap()
                .is_none()
        );
        assert!(
            draw(&mut slice, m, 7..=9, dot, &[Mark::Dab([5.0, 5.0])])
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn islands_are_found_on_every_layer() {
        let (w, h) = (32u32, 24u32);
        let m = machine(w, h);
        let mut block = vec![0u8; (w * h) as usize];
        Canvas::kept(&mut block, w, h, m).draw(brush(1, true), Mark::Box([4, 4], [12, 12]));
        let mut floating = block.clone();
        Canvas::kept(&mut floating, w, h, m).draw(brush(4, true), Mark::Dab([24.0, 18.0]));
        let slice = slice_of(&[floating.clone(), block.clone(), floating], w, h);
        let found = find_islands(&slice, m, &AtomicBool::new(false)).unwrap();
        assert_eq!(found.len(), 3);
        // The first layer stands on the plate; the dot on the top layer
        // has nothing under it.
        assert!(found[0].is_empty() && found[1].is_empty());
        assert_eq!(found[2].len(), 1);
        assert_eq!(found[2][0].area_px, 16);
        assert!(find_islands(&slice, m, &AtomicBool::new(true)).is_err());
    }

    #[test]
    fn layers_keep_sixteen_grays() {
        assert_eq!(kept_gray(255), 255);
        assert_eq!(kept_gray(0), 0);
        assert_eq!(kept_gray(128), 136);
        for g in 0..=255u8 {
            let k = kept_gray(g);
            assert_eq!(k % 17, 0);
            assert!((k as i32 - g as i32).abs() <= 9, "{g} → {k}");
        }
    }
}
