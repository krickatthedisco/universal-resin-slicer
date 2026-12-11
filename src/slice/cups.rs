//! Suction cups: pockets of resin that a layer closes all round and that
//! reach no open resin through the layers below. While such a pocket is
//! open toward the film, every lift pulls against the resin sealed in it,
//! like a suction cup, until a vent near its floor lets resin in.
//!
//! Each layer's pockets are linked to the pockets of the layer below that
//! they overlap. A pocket that overlaps open resin below, or that open
//! resin in the layer above reaches, vents everything linked to it. A
//! pocket still unvented when its layer is cured is a suction cup at that
//! layer; the bed closes the pockets of the first layer.

use super::{Image, RowSpans, find_root, from_px, join_rows};
use crate::printer::Machine;
use std::collections::HashMap;

/// Pockets smaller than this at their widest are left out of the report.
const LEAST_MM2: f32 = 10.0;
/// So are pockets open toward the film for fewer layers than this.
const LEAST_LAYERS: u32 = 3;

/// A pocket open toward the film and closed everywhere else, while it was.
#[derive(Clone, Debug, PartialEq)]
pub struct Cup {
    /// First and last layers it is open toward the film, by index.
    pub first_layer: u32,
    pub last_layer: u32,
    /// Its widest opening toward the film, mm².
    pub area_mm2: f32,
    /// The middle of its floor, where a vent lets resin in.
    pub x_mm: f32,
    pub y_mm: f32,
    pub z_mm: f32,
    /// The top of the last layer it is open toward the film.
    pub top_mm: f32,
}

/// A dark area one layer closes all round.
#[derive(Clone, Default)]
pub(super) struct Pocket {
    pub area: u32,
    pub sum_x: i64,
    pub sum_y: i64,
    /// `(y, x0, x1)` in plate pixels, by row.
    runs: Vec<(i32, i32, i32)>,
}

impl Pocket {
    /// A point inside it near its middle, in plate pixels: the centroid
    /// when that lies in it, else the middle of the nearest run, centred
    /// down its column, for a pocket that wraps round something.
    pub fn centre(&self) -> (i32, i32) {
        let area = i64::from(self.area.max(1));
        let (cx, cy) = ((self.sum_x / area) as i32, (self.sum_y / area) as i32);
        let has = |x: i32, y: i32| {
            self.runs
                .iter()
                .any(|&(ry, x0, x1)| ry == y && (x0..x1).contains(&x))
        };
        if self.runs.is_empty() || has(cx, cy) {
            return (cx, cy);
        }
        let mut best = (i64::MAX, (cx, cy));
        for &(y, x0, x1) in &self.runs {
            let mid = (x0 + (x1 - 1)) / 2;
            let d = i64::from(mid - cx).pow(2) + i64::from(y - cy).pow(2);
            if d < best.0 {
                best = (d, (mid, y));
            }
        }
        let (x, y) = best.1;
        let (mut lo, mut hi) = (y, y);
        while has(x, lo - 1) {
            lo -= 1;
        }
        while has(x, hi + 1) {
            hi += 1;
        }
        (x, (lo + hi) / 2)
    }
}

/// The pockets of a layer: dark areas that touch no edge of its box.
pub(super) fn pockets(img: &Image, spans: &RowSpans) -> Vec<Pocket> {
    if img.width <= 0 || img.height <= 0 {
        return Vec::new();
    }
    let (w, h) = (img.width as u32, img.height as usize);
    let mut gaps: Vec<(u32, u32)> = Vec::new();
    let mut starts = Vec::with_capacity(h + 1);
    for y in 0..h {
        starts.push(gaps.len());
        let mut x = 0u32;
        for &(x0, x1) in spans.row(y as i32) {
            if x0 > x {
                gaps.push((x, x0));
            }
            x = x1;
        }
        if x < w {
            gaps.push((x, w));
        }
    }
    starts.push(gaps.len());
    let rows: Vec<&[(u32, u32)]> = (0..h).map(|y| &gaps[starts[y]..starts[y + 1]]).collect();
    let mut parent: Vec<u32> = (0..gaps.len() as u32).collect();
    join_rows(&rows, &starts, &mut parent);
    // Dark that reaches the edge of the box is open to the outside.
    let mut open = vec![false; gaps.len()];
    for (y, row) in rows.iter().enumerate() {
        for (k, &(x0, x1)) in row.iter().enumerate() {
            if y == 0 || y == h - 1 || x0 == 0 || x1 == w {
                let root = find_root(&mut parent, (starts[y] + k) as u32);
                open[root as usize] = true;
            }
        }
    }
    let mut slot = vec![u32::MAX; gaps.len()];
    let mut out: Vec<Pocket> = Vec::new();
    for (y, row) in rows.iter().enumerate() {
        for (k, &(x0, x1)) in row.iter().enumerate() {
            let root = find_root(&mut parent, (starts[y] + k) as u32) as usize;
            if open[root] {
                continue;
            }
            if slot[root] == u32::MAX {
                slot[root] = out.len() as u32;
                out.push(Pocket::default());
            }
            let pocket = &mut out[slot[root] as usize];
            let (gx0, gx1, gy) = (img.x0 + x0 as i32, img.x0 + x1 as i32, img.y0 + y as i32);
            let len = i64::from(x1 - x0);
            pocket.area += x1 - x0;
            pocket.sum_x += len * i64::from(gx0) + len * (len - 1) / 2;
            pocket.sum_y += len * i64::from(gy);
            pocket.runs.push((gy, gx0, gx1));
        }
    }
    out
}

#[derive(Clone)]
enum Kind {
    /// Under the first layer: nothing is dark.
    Bed,
    /// A layer with nothing cured: all of it is open resin.
    Empty,
    Layer,
}

/// A layer as the check reads it: what is cured and where its pockets are.
#[derive(Clone)]
pub(super) struct DarkMap {
    kind: Kind,
    x0: i32,
    y0: i32,
    height: i32,
    spans: Option<RowSpans>,
    pockets: Vec<Pocket>,
    /// `(y, x0, x1, pocket)` in plate pixels, sorted.
    runs: Vec<(i32, i32, i32, u32)>,
}

impl DarkMap {
    pub fn bed() -> Self {
        Self::of(Kind::Bed)
    }

    pub fn empty() -> Self {
        Self::of(Kind::Empty)
    }

    fn of(kind: Kind) -> Self {
        Self {
            kind,
            x0: 0,
            y0: 0,
            height: 0,
            spans: None,
            pockets: Vec::new(),
            runs: Vec::new(),
        }
    }

    pub fn layer(img: &Image, spans: RowSpans, pockets: Vec<Pocket>) -> Self {
        if img.width <= 0 || img.height <= 0 {
            return Self::empty();
        }
        let mut runs: Vec<(i32, i32, i32, u32)> = pockets
            .iter()
            .enumerate()
            .flat_map(|(i, p)| p.runs.iter().map(move |&(y, x0, x1)| (y, x0, x1, i as u32)))
            .collect();
        runs.sort_unstable();
        Self {
            kind: Kind::Layer,
            x0: img.x0,
            y0: img.y0,
            height: img.height,
            spans: Some(spans),
            pockets,
            runs,
        }
    }

    /// Whether `x0..x1` of plate row `y` holds dark that this layer leaves
    /// open to the outside. Calls `pocket` with each of its pockets there.
    fn open_in(&self, y: i32, x0: i32, x1: i32, mut pocket: impl FnMut(u32)) -> bool {
        if x1 <= x0 {
            return false;
        }
        let spans = match self.kind {
            Kind::Bed => return false,
            Kind::Empty => return true,
            Kind::Layer => self.spans.as_ref(),
        };
        let mut lit = 0;
        if let Some(spans) = spans
            && y >= self.y0
            && y < self.y0 + self.height
        {
            for &(a, b) in spans.row(y - self.y0) {
                let (a, b) = (self.x0 + a as i32, self.x0 + b as i32);
                lit += (b.min(x1) - a.max(x0)).max(0);
            }
        }
        let dark = x1 - x0 - lit;
        if dark <= 0 {
            return false;
        }
        // Runs of one row do not overlap, so their ends rise with their starts.
        let first = self
            .runs
            .partition_point(|r| r.0 < y || (r.0 == y && r.2 <= x0));
        let mut in_pockets = 0;
        for &(ry, a, b, index) in &self.runs[first..] {
            if ry != y || a >= x1 {
                break;
            }
            in_pockets += b.min(x1) - a.max(x0);
            pocket(index);
        }
        dark > in_pockets
    }
}

/// One pocket of a layer and how it meets the layer below.
#[derive(Clone, Debug, Default)]
pub(super) struct Link {
    area: u32,
    centre: (i32, i32),
    /// Pockets of the layer below it overlaps.
    below: Vec<u32>,
    /// Open resin of the layer below lies under it.
    open_below: bool,
}

/// How a layer's pockets meet the layer below.
#[derive(Clone, Debug, Default)]
pub(super) struct Links {
    pockets: Vec<Link>,
    /// Pockets of the layer below that this layer's open resin reaches.
    vents: Vec<u32>,
}

/// Links the pockets of `here` with those of `below`, the layer under it.
pub(super) fn link(below: &DarkMap, here: &DarkMap) -> Links {
    let pockets = here
        .pockets
        .iter()
        .map(|p| {
            let mut under = Vec::new();
            let mut open_below = false;
            for &(y, x0, x1) in &p.runs {
                open_below |= below.open_in(y, x0, x1, |j| under.push(j));
            }
            under.sort_unstable();
            under.dedup();
            Link {
                area: p.area,
                centre: p.centre(),
                below: under,
                open_below,
            }
        })
        .collect();
    let vents = below
        .pockets
        .iter()
        .enumerate()
        .filter(|(_, q)| {
            q.runs
                .iter()
                .any(|&(y, x0, x1)| here.open_in(y, x0, x1, |_| {}))
        })
        .map(|(j, _)| j as u32)
        .collect();
    Links { pockets, vents }
}

#[derive(Clone, Copy)]
struct Stats {
    first: u32,
    last: u32,
    widest_px: u32,
    floor: (i32, i32),
}

impl Stats {
    fn merge(self, other: Self) -> Self {
        Self {
            first: self.first.min(other.first),
            last: self.last.max(other.last),
            widest_px: self.widest_px.max(other.widest_px),
            floor: if other.first < self.first {
                other.floor
            } else {
                self.floor
            },
        }
    }
}

/// The suction cups of a print, from each layer's links in order, and how
/// many hollows a layer closes over while nothing vents them. `z` gives a
/// layer's bottom and top, and `pixel_mm2` the area of one pixel.
pub(super) fn find(
    layers: &[Links],
    z: impl Fn(usize) -> (f32, f32),
    pixel_mm2: f32,
    machine: Machine,
) -> (Vec<Cup>, usize) {
    let mut parent: Vec<u32> = Vec::new();
    let mut vented: Vec<bool> = Vec::new();
    let mut stats: HashMap<u32, Stats> = HashMap::new();
    let mut base_below = 0usize;
    for (k, links) in layers.iter().enumerate() {
        let base = parent.len();
        for link in &links.pockets {
            parent.push(parent.len() as u32);
            vented.push(link.open_below);
        }
        for (i, link) in links.pockets.iter().enumerate() {
            for &j in &link.below {
                let a = find_root(&mut parent, (base + i) as u32);
                let b = find_root(&mut parent, (base_below + j as usize) as u32);
                if a != b {
                    let (lo, hi) = (a.min(b), a.max(b));
                    parent[hi as usize] = lo;
                    vented[lo as usize] |= vented[hi as usize];
                    if let Some(gone) = stats.remove(&hi) {
                        let kept = stats.get(&lo).map_or(gone, |s| s.merge(gone));
                        stats.insert(lo, kept);
                    }
                }
            }
        }
        for &j in &links.vents {
            let root = find_root(&mut parent, (base_below + j as usize) as u32);
            vented[root as usize] = true;
        }
        // Every pocket still closed below is a cup at this layer; pockets
        // joined below it open as one.
        let mut open_here: HashMap<u32, (u32, (i32, i32), u32)> = HashMap::new();
        for (i, link) in links.pockets.iter().enumerate() {
            let root = find_root(&mut parent, (base + i) as u32);
            if vented[root as usize] {
                continue;
            }
            let entry = open_here.entry(root).or_insert((0, link.centre, 0));
            entry.0 += link.area;
            if link.area > entry.2 {
                entry.1 = link.centre;
                entry.2 = link.area;
            }
        }
        for (root, (area, centre, _)) in open_here {
            let now = Stats {
                first: k as u32,
                last: k as u32,
                widest_px: area,
                floor: centre,
            };
            let kept = stats.get(&root).map_or(now, |s| s.merge(now));
            stats.insert(root, kept);
        }
        base_below = base;
    }
    // A pocket that stops before the print does was closed over; one still
    // unvented then is sealed all round.
    let top = layers.len().saturating_sub(1) as u32;
    let sealed = stats
        .iter()
        .filter(|(_, s)| s.last < top && s.widest_px as f32 * pixel_mm2 >= LEAST_MM2)
        .filter(|&(&root, _)| !vented[find_root(&mut parent, root) as usize])
        .count();
    let mut cups: Vec<Cup> = stats
        .into_values()
        .filter(|s| {
            s.widest_px as f32 * pixel_mm2 >= LEAST_MM2 && s.last + 1 - s.first >= LEAST_LAYERS
        })
        .map(|s| {
            let [x_mm, y_mm] = from_px(s.floor.0 as f32 + 0.5, s.floor.1 as f32 + 0.5, machine);
            Cup {
                first_layer: s.first,
                last_layer: s.last,
                area_mm2: s.widest_px as f32 * pixel_mm2,
                x_mm,
                y_mm,
                z_mm: z(s.first as usize).0,
                top_mm: z(s.last as usize).1,
            }
        })
        .collect();
    cups.sort_by_key(|cup| (cup.first_layer, cup.last_layer));
    (cups, sealed)
}

/// The warning for a print with suction cups, or `None` without.
pub(super) fn warning(cups: &[Cup]) -> Option<String> {
    let widest = cups
        .iter()
        .max_by(|a, b| a.area_mm2.total_cmp(&b.area_mm2))?;
    let span = format!("{:.2} to {:.2} mm", widest.z_mm, widest.top_mm);
    Some(if cups.len() == 1 {
        format!(
            "Suction cup from {span} · {:.0} mm² open toward the film and closed below · a vent near its floor lets resin in",
            widest.area_mm2
        )
    } else {
        format!(
            "{} suction cups · the widest {:.0} mm², from {span} · open toward the film and closed below · a vent near each floor lets resin in",
            cups.len(),
            widest.area_mm2
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pocket of the pixels `keep` picks in a square of half-width `r`.
    fn pocket(r: i32, keep: impl Fn(i32, i32) -> bool) -> Pocket {
        let mut p = Pocket::default();
        for y in -r..=r {
            let mut x = -r;
            while x <= r {
                if !keep(x, y) {
                    x += 1;
                    continue;
                }
                let x0 = x;
                while x <= r && keep(x, y) {
                    x += 1;
                }
                let len = i64::from(x - x0);
                p.area += (x - x0) as u32;
                p.sum_x += len * i64::from(x0) + len * (len - 1) / 2;
                p.sum_y += len * i64::from(y);
                p.runs.push((y, x0, x));
            }
        }
        p
    }

    #[test]
    fn a_pockets_centre_lies_in_it() {
        let disc = pocket(10, |x, y| x * x + y * y <= 100);
        assert_eq!(disc.centre(), (0, 0));
        // A ring's centroid is in its hole: the vent goes in the ring,
        // halfway across it.
        let ring = pocket(20, |x, y| (100..=400).contains(&(x * x + y * y)));
        let (x, y) = ring.centre();
        let d2 = x * x + y * y;
        assert!((144..=324).contains(&d2), "({x}, {y})");
    }
}
