//! Rafts under the pillars that reach the bed, with a flared lip a scraper
//! can get under. A skate is a pad under each pillar, joined where they sit
//! close together; a solid raft is one plate under each group of pillars;
//! a grid raft is that plate's rim with crossed bars inside, open squares
//! between them, and a pad under each pillar tied to the nearest bars.
//!
//! Every pad, join, plate and bar is a convex shape, so the footprint is a
//! union of convex shapes. The raft is meshed from the signed distance to
//! that footprint, sampled on a fine grid: the bed contact ends where the
//! distance is zero and the lip ends where the distance reaches the flare.
//! Both edges are cut as smooth contours, so there are no stair steps, and
//! the top and underside share their outer edge, so any layout gives one
//! closed shell. With no flare the sides are straight walls instead.

use crate::mesh::Mesh;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Grid step in millimetres. Very wide rafts use a coarser one.
const CELL_MM: f32 = 0.25;
/// Most cells one raft's grid may hold.
const MAX_CELLS: f32 = 2.0e6;
/// Most cells along one side of the grid.
const MAX_SIDE: f32 = 8000.0;
/// Below this flare the walls are drawn straight.
const MIN_FLARE_MM: f32 = 0.02;
/// Distances this close to an edge of the raft count as just inside it,
/// so no grid corner sits exactly on a contour.
const SNAP_MM: f32 = 1e-3;

/// Pillars whose pads come closer than this share a solid or grid raft.
const GROUP_GAP_MM: f32 = 30.0;
/// The open squares of a grid raft, between its bars.
const GRID_HOLE_MM: f32 = 4.0;
/// Narrower gaps between a grid raft's bars and pads are filled.
const MIN_HOLE_MM: f32 = 1.0;

/// Every corner on the bed.
const FLAT: u8 = 0;
/// Every corner past the lip.
const OUT: u8 = 1;
/// The raft's edge crosses this cell.
const EDGE: u8 = 2;

/// What a raft is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RaftKind {
    /// A pad under each pillar, nearby pads joined.
    #[default]
    Skate,
    /// One plate under each group of pillars.
    Solid,
    /// The plate's rim and crossed bars, with open squares between.
    Grid,
}

impl RaftKind {
    pub const ALL: [RaftKind; 3] = [RaftKind::Skate, RaftKind::Solid, RaftKind::Grid];

    pub fn label(self) -> &'static str {
        match self {
            RaftKind::Skate => "Skate",
            RaftKind::Solid => "Solid",
            RaftKind::Grid => "Grid",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            RaftKind::Skate => {
                "Pads under each foot, nearby pads joined · least resin, easiest to remove"
            }
            RaftKind::Solid => "One plate under all supports · best hold, most resin",
            RaftKind::Grid => {
                "Crossed bars with a pad under each foot · nearly as strong as solid, less resin, drains"
            }
        }
    }

    /// The kind called `name`, in any case.
    pub fn from_name(name: &str) -> Option<RaftKind> {
        RaftKind::ALL
            .into_iter()
            .find(|k| k.label().eq_ignore_ascii_case(name.trim()))
    }
}

/// Skate under the supports that reach the bed. Each pillar gets a square pad.
/// Pads that sit near each other are joined, so the outline follows the
/// supports instead of the whole part. `oversize` grows each square.
/// `angle_deg` is the wall measured from vertical. The top is wider than the
/// bed contact, so the lip overhangs and a scraper can get under it.
pub fn support_raft(
    bed_points: &[(f32, f32)],
    foot_diam_mm: f32,
    thickness: f32,
    oversize: f32,
    angle_deg: f32,
) -> Option<Mesh> {
    raft(
        RaftKind::Skate,
        bed_points,
        foot_diam_mm,
        thickness,
        oversize,
        angle_deg,
    )
}

/// A raft of `kind` under the pillars that reach the bed at `bed_points`,
/// `thickness` thick. Each pillar's pad is a square `oversize` wider than
/// its foot on every side. `angle_deg` is the wall measured from vertical.
pub fn raft(
    kind: RaftKind,
    bed_points: &[(f32, f32)],
    foot_diam_mm: f32,
    thickness: f32,
    oversize: f32,
    angle_deg: f32,
) -> Option<Mesh> {
    let finite = |v: f32, fallback: f32| if v.is_finite() { v } else { fallback };
    let thickness = finite(thickness, 1.0).clamp(0.2, 5.0);
    let oversize = finite(oversize, 0.0).clamp(0.0, 30.0);
    let angle = finite(angle_deg, 0.0).clamp(0.0, 70.0);
    let mut flare = thickness * angle.to_radians().tan();
    if flare < MIN_FLARE_MM {
        flare = 0.0;
    }
    let foot = finite(foot_diam_mm, 0.8).max(0.8) * 0.5;
    let half = (foot + oversize).clamp(1.0, 40.0);
    let pillars: Vec<(f32, f32)> = bed_points
        .iter()
        .copied()
        .filter(|(x, y)| x.is_finite() && y.is_finite())
        .collect();
    let groups = if kind == RaftKind::Skate {
        Vec::new()
    } else {
        groups(&pillars, 2.0 * half + GROUP_GAP_MM)
    };
    let plates: Vec<Shape> = groups
        .iter()
        .map(|group| Shape::hull(pad_corners(group, half)))
        .collect();
    let (shapes, clip) = match kind {
        RaftKind::Skate => (skate(&pillars, half), Vec::new()),
        RaftKind::Solid => (plates, Vec::new()),
        RaftKind::Grid => (grid(&plates, &groups, half, foot), plates),
    };
    let corners: Vec<(f32, f32)> = shapes
        .iter()
        .flat_map(|s| s.outline.iter().map(|p| (p[0], p[1])))
        .collect();
    let grid = Grid::around(&corners, flare)?;
    let field = grid.field(&shapes, &clip, flare, kind == RaftKind::Grid);
    let mesh = Builder::new(&grid, field, thickness, flare).build();
    (mesh.triangle_count() > 0).then_some(mesh)
}

/// A pad under each pillar and a band to each nearby pillar.
/// Deduplicates nearly-coincident pillars and links each pillar to its closest
/// neighbour in up to 6 angular sectors within `link`, keeping shape count O(N)
/// instead of O(N^2) on large, densely supported models.
fn skate(pillars: &[(f32, f32)], half: f32) -> Vec<Shape> {
    if pillars.is_empty() {
        return Vec::new();
    }
    // Deduplicate pillars closer than 30% of pad half-width; their pads overlap almost identically.
    let dedup_r = (half * 0.3).max(0.25);
    let dedup_r2 = dedup_r * dedup_r;
    let mut dedup_grid: HashMap<(i32, i32), Vec<(f32, f32)>> = HashMap::new();
    let mut unique: Vec<(f32, f32)> = Vec::with_capacity(pillars.len());
    for &p in pillars {
        let cx = (p.0 / dedup_r).floor() as i32;
        let cy = (p.1 / dedup_r).floor() as i32;
        let mut near = false;
        'chk: for dx in -1..=1 {
            for dy in -1..=1 {
                if let Some(bucket) = dedup_grid.get(&(cx + dx, cy + dy)) {
                    for &q in bucket {
                        let ex = q.0 - p.0;
                        let ey = q.1 - p.1;
                        if ex * ex + ey * ey < dedup_r2 {
                            near = true;
                            break 'chk;
                        }
                    }
                }
            }
        }
        if !near {
            dedup_grid.entry((cx, cy)).or_default().push(p);
            unique.push(p);
        }
    }

    let mut shapes: Vec<Shape> = unique.iter().map(|&p| Shape::swept(p, p, half)).collect();
    let link = half * 3.2;
    let link2 = link * link;
    let mut grid: HashMap<(i32, i32), Vec<usize>> = HashMap::with_capacity(unique.len());
    for (i, &p) in unique.iter().enumerate() {
        let k = ((p.0 / link).floor() as i32, (p.1 / link).floor() as i32);
        grid.entry(k).or_default().push(i);
    }

    let mut linked: std::collections::HashSet<(usize, usize)> = std::collections::HashSet::new();
    for (i, &a) in unique.iter().enumerate() {
        let cx = (a.0 / link).floor() as i32;
        let cy = (a.1 / link).floor() as i32;
        // Closest neighbour in each of 6 sixty-degree sectors around `a`.
        let mut best: [Option<(f32, usize)>; 6] = [None; 6];
        for dx in -1..=1 {
            for dy in -1..=1 {
                let Some(bucket) = grid.get(&(cx + dx, cy + dy)) else {
                    continue;
                };
                for &j in bucket {
                    if j == i {
                        continue;
                    }
                    let b = unique[j];
                    let vx = b.0 - a.0;
                    let vy = b.1 - a.1;
                    let d2 = vx * vx + vy * vy;
                    if d2 < 0.04 || d2 > link2 {
                        continue;
                    }
                    let ang = vy.atan2(vx) + std::f32::consts::PI; // [0, 2pi]
                    let sec = ((ang / (std::f32::consts::TAU / 6.0)) as usize).min(5);
                    if best[sec].is_none_or(|(bd2, _)| d2 < bd2) {
                        best[sec] = Some((d2, j));
                    }
                }
            }
        }
        for (_, j) in best.into_iter().flatten() {
            let edge = (i.min(j), i.max(j));
            if linked.insert(edge) {
                shapes.push(Shape::swept(unique[edge.0], unique[edge.1], half));
            }
        }
    }
    shapes
}

/// The corners of every pillar's pad.
fn pad_corners(pillars: &[(f32, f32)], half: f32) -> Vec<[f32; 2]> {
    pillars
        .iter()
        .flat_map(|&(x, y)| {
            [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)]
                .map(|(sx, sy)| [x + sx * half, y + sy * half])
        })
        .collect()
}

/// Pillars in groups: two closer than `link` share a group, and so do
/// their neighbours in turn. Groups and the pillars in them keep the order
/// the pillars came in.
fn groups(pillars: &[(f32, f32)], link: f32) -> Vec<Vec<(f32, f32)>> {
    fn root(parent: &mut [usize], mut i: usize) -> usize {
        while parent[i] != i {
            parent[i] = parent[parent[i]];
            i = parent[i];
        }
        i
    }
    let n = pillars.len();
    let mut parent: Vec<usize> = (0..n).collect();
    let mut by_x: Vec<usize> = (0..n).collect();
    by_x.sort_by(|&a, &b| pillars[a].0.total_cmp(&pillars[b].0).then(a.cmp(&b)));
    for (k, &i) in by_x.iter().enumerate() {
        for &j in &by_x[k + 1..] {
            let (a, b) = (pillars[i], pillars[j]);
            if b.0 - a.0 > link {
                break;
            }
            if (b.0 - a.0).hypot(b.1 - a.1) <= link {
                let (ri, rj) = (root(&mut parent, i), root(&mut parent, j));
                parent[ri.max(rj)] = ri.min(rj);
            }
        }
    }
    let mut slot: HashMap<usize, usize> = HashMap::new();
    let mut out: Vec<Vec<(f32, f32)>> = Vec::new();
    for (i, &p) in pillars.iter().enumerate() {
        let r = root(&mut parent, i);
        let k = *slot.entry(r).or_insert_with(|| {
            out.push(Vec::new());
            out.len() - 1
        });
        out[k].push(p);
    }
    out
}

/// Each group's plate as a rim just inside its outline and bars across it
/// every `pitch` both ways, from its middle out, and a pad under each
/// pillar, as wide as its foot `foot` (a half-width) and a little more,
/// tied to the nearest bar when it does not already touch one. The squares
/// between the bars stay open, with straight walls. `plates` are the solid
/// raft's outlines, one for each of the `groups` of pillars; the field is
/// clipped to them, so nothing reaches past.
fn grid(plates: &[Shape], groups: &[Vec<(f32, f32)>], half: f32, foot: f32) -> Vec<Shape> {
    let bar = (foot * 1.5).clamp(1.0, 2.5);
    let band = bar * 0.5;
    let pad = (foot + 0.5).clamp(1.0, half);
    let pitch = bar + GRID_HOLE_MM;
    let mut shapes = Vec::new();
    for (plate, group) in plates.iter().zip(groups) {
        // The rim: a strip `bar` wide inside each side. The outline is
        // counter-clockwise, so the inside is on the left. Its corners are
        // square corners of pads, 90° or wider, so the strips meet inside.
        let n = plate.outline.len();
        for k in 0..n {
            let (a, b) = (plate.outline[k], plate.outline[(k + 1) % n]);
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let len = dx.hypot(dy);
            if len < 1e-6 {
                continue;
            }
            let inward = [-dy / len * bar, dx / len * bar];
            shapes.push(Shape::hull(vec![
                a,
                b,
                [b[0] + inward[0], b[1] + inward[1]],
                [a[0] + inward[0], a[1] + inward[1]],
            ]));
        }
        let middle = [
            (plate.lo[0] + plate.hi[0]) * 0.5,
            (plate.lo[1] + plate.hi[1]) * 0.5,
        ];
        // Bars across each axis, by their place along it.
        let mut bars: [Vec<(f32, f32, f32)>; 2] = [Vec::new(), Vec::new()];
        for axis in 0..2 {
            let count = ((plate.hi[axis] - plate.lo[axis]) * 0.5 / pitch).floor() as i32;
            for k in -count..=count {
                let at = middle[axis] + k as f32 * pitch;
                if let Some((from, to)) = plate.chord(axis, at) {
                    bars[axis].push((at, from, to));
                    let (a, b) = if axis == 0 {
                        ((at, from), (at, to))
                    } else {
                        ((from, at), (to, at))
                    };
                    shapes.push(Shape::swept(a, b, band));
                }
            }
        }
        for &p in group {
            shapes.push(Shape::swept(p, p, pad));
            // The nearest point on a bar either way: inside the plate, as
            // the pillar is, so the tie between them is too.
            let mut nearest: Option<(f32, (f32, f32))> = None;
            for (axis, bars) in bars.iter().enumerate() {
                let (along, across) = if axis == 0 { (p.0, p.1) } else { (p.1, p.0) };
                for &(at, from, to) in bars {
                    let across = across.clamp(from, to);
                    let end = if axis == 0 {
                        (at, across)
                    } else {
                        (across, at)
                    };
                    let gap = (end.0 - p.0).hypot(end.1 - p.1);
                    if nearest.is_none_or(|(g, _)| gap < g) && (at - along).abs() < pitch {
                        nearest = Some((gap, end));
                    }
                }
            }
            if let Some((gap, end)) = nearest
                && gap > pad + band
            {
                shapes.push(Shape::swept(p, end, band));
            }
        }
    }
    shapes
}

/// A pad, or the band joining two pads: a square swept along a segment,
/// kept as its convex outline, counter-clockwise.
struct Shape {
    outline: Vec<[f32; 2]>,
    lo: [f32; 2],
    hi: [f32; 2],
}

impl Shape {
    /// The square of half-width `half` swept from `a` to `b`. A pad is a
    /// sweep that goes nowhere.
    fn swept(a: (f32, f32), b: (f32, f32), half: f32) -> Shape {
        Shape::hull(pad_corners(&[a, b], half))
    }

    /// The convex hull of `points`.
    fn hull(points: Vec<[f32; 2]>) -> Shape {
        let outline = convex_hull(points);
        let mut lo = [f32::MAX; 2];
        let mut hi = [f32::MIN; 2];
        for p in &outline {
            for k in 0..2 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
        Shape { outline, lo, hi }
    }

    /// Where the line through `at` across `axis` (x = at for axis 0, y = at
    /// for axis 1) enters and leaves the outline, along the other axis.
    fn chord(&self, axis: usize, at: f32) -> Option<(f32, f32)> {
        let other = 1 - axis;
        let n = self.outline.len();
        let (mut from, mut to) = (f32::MAX, f32::MIN);
        let mut take = |v: f32| {
            from = from.min(v);
            to = to.max(v);
        };
        for i in 0..n {
            let (a, b) = (self.outline[i], self.outline[(i + 1) % n]);
            if at < a[axis].min(b[axis]) || at > a[axis].max(b[axis]) {
                continue;
            }
            let run = b[axis] - a[axis];
            if run.abs() <= 1e-9 {
                // A side along the line: both its ends are on it.
                take(a[other]);
                take(b[other]);
            } else {
                take(a[other] + (b[other] - a[other]) * ((at - a[axis]) / run));
            }
        }
        (to > from).then_some((from, to))
    }

    /// Signed distance from `p` to the outline, negative inside.
    fn distance(&self, p: [f32; 2]) -> f32 {
        let n = self.outline.len();
        let mut nearest = f32::MAX;
        let mut inside = true;
        for i in 0..n {
            let a = self.outline[i];
            let b = self.outline[(i + 1) % n];
            let (ex, ey) = (b[0] - a[0], b[1] - a[1]);
            let (wx, wy) = (p[0] - a[0], p[1] - a[1]);
            let t = ((wx * ex + wy * ey) / (ex * ex + ey * ey)).clamp(0.0, 1.0);
            let (dx, dy) = (wx - ex * t, wy - ey * t);
            nearest = nearest.min(dx * dx + dy * dy);
            if ex * wy - ey * wx < 0.0 {
                inside = false;
            }
        }
        if inside {
            -nearest.sqrt()
        } else {
            nearest.sqrt()
        }
    }
}

/// Convex hull, counter-clockwise, by Andrew's monotone chain.
fn convex_hull(mut points: Vec<[f32; 2]>) -> Vec<[f32; 2]> {
    points.sort_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
    points.dedup();
    let turn = |o: [f32; 2], a: [f32; 2], b: [f32; 2]| {
        (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
    };
    let mut hull: Vec<[f32; 2]> = Vec::with_capacity(points.len() + 1);
    for pass in 0..2 {
        let start = hull.len();
        let ordered: Box<dyn Iterator<Item = &[f32; 2]>> = if pass == 0 {
            Box::new(points.iter())
        } else {
            Box::new(points.iter().rev())
        };
        for &p in ordered {
            while hull.len() >= start + 2
                && turn(hull[hull.len() - 2], hull[hull.len() - 1], p) <= 0.0
            {
                hull.pop();
            }
            hull.push(p);
        }
        hull.pop();
    }
    hull
}

/// The grid the raft is sampled on.
struct Grid {
    /// Cells across.
    w: usize,
    /// Cells down.
    h: usize,
    /// Cell size in millimetres.
    cell: f32,
    /// Corner of cell (0, 0).
    x0: f32,
    y0: f32,
}

impl Grid {
    /// A grid that holds every pad and its lip, `reach` from the pillars,
    /// with three spare cells on each side so nothing touches its edge.
    fn around(points: &[(f32, f32)], reach: f32) -> Option<Grid> {
        if points.is_empty() {
            return None;
        }
        let (mut lo_x, mut lo_y) = (f32::MAX, f32::MAX);
        let (mut hi_x, mut hi_y) = (f32::MIN, f32::MIN);
        for &(x, y) in points {
            lo_x = lo_x.min(x);
            lo_y = lo_y.min(y);
            hi_x = hi_x.max(x);
            hi_y = hi_y.max(y);
        }
        let span_x = hi_x - lo_x + 2.0 * reach;
        let span_y = hi_y - lo_y + 2.0 * reach;
        let cell = CELL_MM
            .max((span_x * span_y / MAX_CELLS).sqrt())
            .max(span_x / MAX_SIDE)
            .max(span_y / MAX_SIDE);
        if !cell.is_finite() {
            return None;
        }
        // A third of a cell off the pads' own spacing, so pad edges rarely
        // land on grid lines.
        Some(Grid {
            w: (span_x / cell).ceil() as usize + 7,
            h: (span_y / cell).ceil() as usize + 7,
            cell,
            x0: lo_x - reach - 3.31 * cell,
            y0: lo_y - reach - 3.37 * cell,
        })
    }

    fn corner(&self, i: usize) -> (f32, f32) {
        let vw = self.w + 1;
        (
            self.x0 + (i % vw) as f32 * self.cell,
            self.y0 + (i / vw) as f32 * self.cell,
        )
    }

    /// The signed distance from every grid corner to the union of
    /// `shapes`, negative inside, where it is within `reach` of their edges
    /// or inside; infinity farther out.
    fn nearest(&self, shapes: &[Shape], reach: f32) -> Vec<f32> {
        let (vw, vh) = (self.w + 1, self.h + 1);
        let mut rows: Vec<Vec<u32>> = vec![Vec::new(); vh];
        let index = |v: f32, origin: f32, count: usize| -> usize {
            (((v - origin) / self.cell).max(0.0) as usize).min(count - 1)
        };
        for (k, shape) in shapes.iter().enumerate() {
            let first = index(shape.lo[1] - reach, self.y0, vh);
            let last = index(shape.hi[1] + reach + self.cell, self.y0, vh);
            for row in &mut rows[first..=last] {
                row.push(k as u32);
            }
        }
        let mut u = vec![f32::INFINITY; vw * vh];
        u.par_chunks_mut(vw).enumerate().for_each(|(r, row)| {
            let y = self.y0 + r as f32 * self.cell;
            for &k in &rows[r] {
                let shape = &shapes[k as usize];
                let first = index(shape.lo[0] - reach, self.x0, vw);
                let last = index(shape.hi[0] + reach + self.cell, self.x0, vw);
                for (c, u) in row.iter_mut().enumerate().take(last + 1).skip(first) {
                    // Deep inside another shape already: nothing to refine.
                    if *u < -reach {
                        continue;
                    }
                    let x = self.x0 + c as f32 * self.cell;
                    *u = u.min(shape.distance([x, y]));
                }
            }
        });
        u
    }

    /// Signed distance from every grid corner to the footprint, negative
    /// inside. Only distances up to the flare matter: farther corners stay
    /// at infinity, and pockets the footprint closes in count as inside,
    /// unless `holes` keeps the wide ones open as holes with straight walls.
    /// The footprint stays inside `clip`, where that holds any outline.
    fn field(&self, shapes: &[Shape], clip: &[Shape], flare: f32, holes: bool) -> Vec<f32> {
        let (vw, vh) = (self.w + 1, self.h + 1);
        let reach = flare + 2.0 * self.cell;
        let mut u = self.nearest(shapes, reach);
        if !clip.is_empty() {
            for (u, outline) in u.iter_mut().zip(self.nearest(clip, reach)) {
                *u = u.max(outline);
            }
        }
        // Holes keep straight walls: the distance climbs past the flare
        // within a hundredth of a cell of their edge.
        let steep = if holes {
            (100.0 * flare / self.cell).max(1.0)
        } else {
            1.0
        };
        fill_pockets(&mut u, vw, vh, -reach, holes.then_some(steep));
        for u in &mut u {
            for level in [0.0, flare] {
                if (*u - level).abs() < SNAP_MM {
                    *u = level - SNAP_MM;
                }
            }
        }
        u
    }
}

/// Every corner outside the footprint that the grid's border cannot reach
/// sits in a pocket the pads close in. Those count as inside, at `deep`.
/// With `holes`, a pocket at least [`MIN_HOLE_MM`] across is a hole and is
/// kept: its distances, and those of the corners round its edge, are
/// multiplied by the steepness `holes` gives, so its edge stays where it was
/// and the lip shrinks to a straight wall.
fn fill_pockets(u: &mut [f32], w: usize, h: usize, deep: f32, holes: Option<f32>) {
    let neighbours = |i: usize| {
        let (x, y) = (i % w, i / w);
        [
            (x > 0).then(|| i - 1),
            (x + 1 < w).then(|| i + 1),
            (y > 0).then(|| i - w),
            (y + 1 < h).then(|| i + w),
        ]
        .into_iter()
        .flatten()
    };
    let mut seen = vec![false; u.len()];
    let mut stack: Vec<usize> = Vec::new();
    for x in 0..w {
        stack.push(x);
        stack.push((h - 1) * w + x);
    }
    for y in 0..h {
        stack.push(y * w);
        stack.push(y * w + w - 1);
    }
    while let Some(i) = stack.pop() {
        if seen[i] || u[i] <= 0.0 {
            continue;
        }
        seen[i] = true;
        stack.extend(neighbours(i));
    }
    let mut kept = vec![false; if holes.is_some() { u.len() } else { 0 }];
    let mut pocket: Vec<usize> = Vec::new();
    for start in 0..u.len() {
        if seen[start] || u[start] <= 0.0 {
            continue;
        }
        pocket.clear();
        let mut wide = false;
        stack.push(start);
        while let Some(i) = stack.pop() {
            if seen[i] || u[i] <= 0.0 {
                continue;
            }
            seen[i] = true;
            wide |= u[i] > MIN_HOLE_MM * 0.5;
            pocket.push(i);
            stack.extend(neighbours(i));
        }
        if holes.is_some() && wide {
            for &i in &pocket {
                kept[i] = true;
            }
        } else {
            for &i in &pocket {
                u[i] = deep;
            }
        }
    }
    let Some(steep) = holes else {
        return;
    };
    // Every corner a cell shares with a hole's corner, the diagonal too.
    let mut scale = kept.clone();
    for i in (0..u.len()).filter(|&i| kept[i]) {
        let (x, y) = (i % w, i / w);
        for ny in y.saturating_sub(1)..(y + 2).min(h) {
            for nx in x.saturating_sub(1)..(x + 2).min(w) {
                scale[ny * w + nx] = true;
            }
        }
    }
    for (u, scale) in u.iter_mut().zip(scale) {
        if scale {
            *u *= steep;
        }
    }
}

/// Where a clipped polygon's corner sits: a grid corner, or the point on
/// the grid edge between two corners where the distance crosses a level.
#[derive(Clone, Copy)]
enum Point {
    Corner(usize),
    /// Edge ends, lower index first, and whether the level is the lip's.
    Cross(usize, usize, bool),
}

/// Meshes the raft's top, underside and any straight walls.
struct Builder<'a> {
    grid: &'a Grid,
    /// Signed distance to the footprint at every grid corner.
    u: Vec<f32>,
    top_z: f32,
    flare: f32,
    /// Vertex of each grid corner on the top and on the underside.
    top_ids: Vec<u32>,
    bottom_ids: Vec<u32>,
    /// Vertices on the contours, by edge, level and whether they sit at the
    /// top's height.
    cross_ids: HashMap<(usize, usize, bool, bool), u32>,
    mesh: Mesh,
}

impl<'a> Builder<'a> {
    fn new(grid: &'a Grid, u: Vec<f32>, top_z: f32, flare: f32) -> Self {
        let corners = u.len();
        Builder {
            grid,
            u,
            top_z,
            flare,
            top_ids: vec![u32::MAX; corners],
            bottom_ids: vec![u32::MAX; corners],
            cross_ids: HashMap::new(),
            mesh: Mesh::default(),
        }
    }

    fn build(mut self) -> Mesh {
        let (w, h) = (self.grid.w, self.grid.h);
        let kinds: Vec<u8> = (0..w * h).map(|i| self.cell_kind(i % w, i / w)).collect();
        let kind = |x: usize, y: usize| {
            if x < w && y < h {
                kinds[y * w + x]
            } else {
                OUT
            }
        };
        for y in 0..h {
            let mut x = 0;
            while x < w {
                match kind(x, y) {
                    OUT => x += 1,
                    EDGE => {
                        self.edge_cell(x, y);
                        x += 1;
                    }
                    _ => {
                        let start = x;
                        while kind(x, y) == FLAT {
                            x += 1;
                        }
                        // A strip's long edges take a corner wherever the
                        // piece across them has one, so faces meet without
                        // T-junctions.
                        let corners = |row: Option<usize>| -> Vec<usize> {
                            let mut xs = vec![start];
                            xs.extend((start + 1..x).filter(|&c| match row {
                                Some(r) => kind(c - 1, r) != FLAT || kind(c, r) != FLAT,
                                None => true,
                            }));
                            xs.push(x);
                            xs
                        };
                        let (low, high) = (corners(y.checked_sub(1)), corners(Some(y + 1)));
                        self.strip(&low, &high, y, true);
                        self.strip(&low, &high, y, false);
                    }
                }
            }
        }
        self.mesh
    }

    /// The level where the top ends: the lip's edge, or the footprint's
    /// own edge when the walls are straight.
    fn top_level(&self) -> f32 {
        self.flare
    }

    fn cell_kind(&self, x: usize, y: usize) -> u8 {
        let vw = self.grid.w + 1;
        let c = y * vw + x;
        let corners = [self.u[c], self.u[c + 1], self.u[c + vw], self.u[c + vw + 1]];
        if corners.iter().all(|&u| u < 0.0) {
            FLAT
        } else if corners.iter().all(|&u| u > self.top_level()) {
            OUT
        } else {
            EDGE
        }
    }

    /// Height of the underside where the distance is `u`.
    fn underside(&self, u: f32) -> f32 {
        if self.flare > 0.0 {
            (self.top_z * u / self.flare).clamp(0.0, self.top_z)
        } else {
            0.0
        }
    }

    fn vertex(&mut self, point: Point, top: bool) -> u32 {
        match point {
            Point::Corner(i) => {
                let ids = if top { &self.top_ids } else { &self.bottom_ids };
                if ids[i] != u32::MAX {
                    return ids[i];
                }
                let id = self.mesh.vertices.len() as u32;
                let (x, y) = self.grid.corner(i);
                let z = if top {
                    self.top_z
                } else {
                    self.underside(self.u[i])
                };
                self.mesh.vertices.push([x, y, z]);
                if top {
                    self.top_ids[i] = id;
                } else {
                    self.bottom_ids[i] = id;
                }
                id
            }
            Point::Cross(a, b, lip) => {
                // The lip's edge is shared by the top and the underside.
                let high = top || lip;
                if let Some(&id) = self.cross_ids.get(&(a, b, lip, high)) {
                    return id;
                }
                let level = if lip { self.flare } else { 0.0 };
                let (ua, ub) = (self.u[a], self.u[b]);
                let s = (level - ua) / (ub - ua);
                let ((ax, ay), (bx, by)) = (self.grid.corner(a), self.grid.corner(b));
                let z = if high { self.top_z } else { 0.0 };
                let id = self.mesh.vertices.len() as u32;
                self.mesh
                    .vertices
                    .push([ax + (bx - ax) * s, ay + (by - ay) * s, z]);
                self.cross_ids.insert((a, b, lip, high), id);
                id
            }
        }
    }

    /// Add a triangle given counter-clockwise from above, flipped when it
    /// is part of the underside.
    fn face(&mut self, [a, b, c]: [u32; 3], up: bool) {
        let tri = if up { [a, b, c] } else { [a, c, b] };
        self.mesh.indices.extend_from_slice(&tri);
    }

    /// One strip of cells on the bed, of the top (`up`) or the underside,
    /// between corners `low` along row `y` and `high` along row `y + 1`.
    fn strip(&mut self, low: &[usize], high: &[usize], y: usize, up: bool) {
        let vw = self.grid.w + 1;
        let low_ids: Vec<u32> = low
            .iter()
            .map(|&x| self.vertex(Point::Corner(y * vw + x), up))
            .collect();
        let high_ids: Vec<u32> = high
            .iter()
            .map(|&x| self.vertex(Point::Corner((y + 1) * vw + x), up))
            .collect();
        let (mut i, mut j) = (0, 0);
        while i + 1 < low.len() || j + 1 < high.len() {
            let along_low = j + 1 >= high.len() || (i + 1 < low.len() && low[i + 1] <= high[j + 1]);
            let tri = if along_low {
                i += 1;
                [low_ids[i - 1], low_ids[i], high_ids[j]]
            } else {
                j += 1;
                [low_ids[i], high_ids[j], high_ids[j - 1]]
            };
            self.face(tri, up);
        }
    }

    /// A cell the raft's edge crosses, split along the diagonal whose ends
    /// are closer in distance so the cut follows the contour.
    fn edge_cell(&mut self, x: usize, y: usize) {
        let vw = self.grid.w + 1;
        let (c00, c10) = (y * vw + x, y * vw + x + 1);
        let (c01, c11) = (c00 + vw, c10 + vw);
        let u = &self.u;
        let halves = if (u[c00] - u[c11]).abs() <= (u[c10] - u[c01]).abs() {
            [[c00, c10, c11], [c00, c11, c01]]
        } else {
            [[c00, c10, c01], [c10, c11, c01]]
        };
        for half in halves {
            self.edge_triangle(half);
        }
    }

    /// The part of `points` (counter-clockwise from above) where the
    /// distance is at most `level`, or at least it when `above`.
    fn clip(&self, points: &[Point], level: f32, lip: bool, above: bool) -> Vec<Point> {
        let value = |p: Point| match p {
            Point::Corner(i) => self.u[i],
            Point::Cross(_, _, l) => {
                if l {
                    self.flare
                } else {
                    0.0
                }
            }
        };
        let keep = |v: f32| if above { v >= level } else { v <= level };
        let mut out = Vec::with_capacity(points.len() + 1);
        for k in 0..points.len() {
            let (p, q) = (points[k], points[(k + 1) % points.len()]);
            let (vp, vq) = (value(p), value(q));
            if keep(vp) {
                out.push(p);
            }
            if (vp < level && vq > level) || (vp > level && vq < level) {
                // A side that changes level runs along one grid edge: two
                // corners, or a corner and a contour point on an edge from
                // it. The cut is keyed by that edge, so the cells on both
                // sides of it share the point.
                let edge = match (p, q) {
                    (Point::Corner(a), Point::Corner(b)) => Some((a.min(b), a.max(b))),
                    (Point::Cross(a, b, _), Point::Corner(_))
                    | (Point::Corner(_), Point::Cross(a, b, _)) => Some((a, b)),
                    // Two contour points sit on the levels already cut.
                    (Point::Cross(..), Point::Cross(..)) => None,
                };
                if let Some((a, b)) = edge {
                    out.push(Point::Cross(a, b, lip));
                }
            }
        }
        out
    }

    /// One half of an edge cell: the top over the part inside the lip, the
    /// underside beneath it on the bed and up the slope, and a wall along
    /// the cut when the sides are straight.
    fn edge_triangle(&mut self, tri: [usize; 3]) {
        let corners = tri.map(Point::Corner);
        let straight = self.flare == 0.0;
        let top = self.clip(&corners, self.top_level(), !straight, false);
        let on_bed = self.clip(&corners, 0.0, false, false);
        let slope = if straight {
            Vec::new()
        } else {
            let rising = self.clip(&corners, 0.0, false, true);
            self.clip(&rising, self.flare, true, false)
        };
        self.fan(&top, true);
        self.fan(&on_bed, false);
        self.fan(&slope, false);
        if straight && top.len() >= 3 {
            // The cut runs between the two contour points, which follow each
            // other round the polygon; the outside is on its right.
            let n = top.len();
            for k in 0..n {
                let (p, q) = (top[k], top[(k + 1) % n]);
                if matches!(p, Point::Cross(..)) && matches!(q, Point::Cross(..)) {
                    let (pt, qt) = (self.vertex(p, true), self.vertex(q, true));
                    let (pb, qb) = (self.vertex(p, false), self.vertex(q, false));
                    self.mesh
                        .indices
                        .extend_from_slice(&[pb, qb, qt, pb, qt, pt]);
                }
            }
        }
    }

    fn fan(&mut self, points: &[Point], up: bool) {
        if points.len() < 3 {
            return;
        }
        let ids: Vec<u32> = points.iter().map(|&p| self.vertex(p, up)).collect();
        for i in 1..ids.len() - 1 {
            self.face([ids[0], ids[i], ids[i + 1]], up);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::supports::tests::open_edges;

    fn random(seed: &mut u64) -> f32 {
        *seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (*seed >> 40) as f32 / (1u64 << 24) as f32
    }

    fn check(m: &Mesh, what: &str) {
        assert!(m.triangle_count() > 0, "{what}: empty");
        assert_eq!(open_edges(m), 0, "{what}: open or flipped edges");
        assert!(m.signed_volume_mm3() > 0.0, "{what}: inside out");
    }

    /// Separate pieces, joining triangles that share a corner.
    fn pieces(m: &Mesh) -> usize {
        let key = |v: [f32; 3]| [v[0].to_bits(), v[1].to_bits(), v[2].to_bits()];
        let mut first = std::collections::HashMap::new();
        let mut parent: Vec<usize> = (0..m.vertices.len()).collect();
        fn root(parent: &mut [usize], mut i: usize) -> usize {
            while parent[i] != i {
                parent[i] = parent[parent[i]];
                i = parent[i];
            }
            i
        }
        for (i, v) in m.vertices.iter().enumerate() {
            let j = *first.entry(key(*v)).or_insert(i);
            let (a, b) = (root(&mut parent, i), root(&mut parent, j));
            parent[a] = b;
        }
        for t in m.indices.chunks_exact(3) {
            for k in 1..3 {
                let a = root(&mut parent, t[0] as usize);
                let b = root(&mut parent, t[k] as usize);
                parent[a] = b;
            }
        }
        let mut roots: Vec<usize> = (0..m.vertices.len())
            .map(|i| root(&mut parent, i))
            .collect();
        roots.sort_unstable();
        roots.dedup();
        roots.len()
    }

    #[test]
    fn every_layout_gives_one_closed_shell() {
        let mut seed = 7;
        for round in 0..24 {
            let n = 1 + round % 9 * 3;
            let spread = 5.0 + (round % 4) as f32 * 12.0;
            let points: Vec<(f32, f32)> = (0..n)
                .map(|_| (random(&mut seed) * spread, random(&mut seed) * spread))
                .collect();
            for (thickness, angle) in [
                (1.0, 30.0),
                (0.2, 0.0),
                (2.0, 10.0),
                (0.5, 45.0),
                (5.0, 70.0),
            ] {
                let m = support_raft(&points, 2.0, thickness, 1.0, angle).expect("raft");
                check(&m, &format!("round {round}, {thickness} mm at {angle}°"));
            }
        }
    }

    #[test]
    fn the_same_pillars_always_give_the_same_raft() {
        let points = [(0.0, 0.0), (6.0, 1.0), (20.0, 20.0), (3.0, 9.0)];
        let a = support_raft(&points, 2.5, 1.0, 2.0, 30.0).expect("raft");
        for _ in 0..5 {
            let b = support_raft(&points, 2.5, 1.0, 2.0, 30.0).expect("raft");
            assert_eq!(a.vertices, b.vertices);
            assert_eq!(a.indices, b.indices);
        }
    }

    #[test]
    fn the_foot_sits_on_the_bed_and_the_lip_overhangs_it() {
        // A 2 mm foot with 1 mm to spare each side makes a 4 mm pad.
        let flare = 30f32.to_radians().tan();
        let m = support_raft(&[(0.0, 0.0)], 2.0, 1.0, 1.0, 30.0).expect("raft");
        check(&m, "one pad");
        let (lo, hi) = m.bounds().expect("bounds");
        assert_eq!((lo[2], hi[2]), (0.0, 1.0));
        for edge in [-lo[0], -lo[1], hi[0], hi[1]] {
            assert!(
                (edge - (2.0 + flare)).abs() <= 2.0 * CELL_MM,
                "lip reaches {edge}"
            );
        }
        let on_bed = m.vertices.iter().filter(|v| v[2] == 0.0);
        let reach = on_bed.fold(0.0f32, |r, v| r.max(v[0].abs()).max(v[1].abs()));
        assert!((reach - 2.0).abs() <= CELL_MM, "foot reaches {reach}");
    }

    #[test]
    fn the_lip_widens_at_the_wall_angle() {
        // A square pad of side s flared by f over thickness t holds
        // s²t + 2sft + πf²t/3.
        let (t, s) = (1.0f32, 4.0f32);
        for angle in [0.0f32, 30.0, 60.0] {
            let f = t * angle.to_radians().tan();
            let want = s * s * t + 2.0 * s * f * t + std::f32::consts::PI * f * f * t / 3.0;
            let m = support_raft(&[(0.3, -0.2)], 2.0, t, 1.0, angle).expect("raft");
            check(&m, "pad");
            let got = m.signed_volume_mm3();
            assert!(
                (got - want).abs() < want * 0.02,
                "{angle}°: {got} mm³, want {want}"
            );
        }
    }

    #[test]
    fn no_flare_gives_straight_walls() {
        let m = support_raft(&[(0.0, 0.0), (5.0, 0.0)], 2.0, 1.5, 1.0, 0.0).expect("raft");
        check(&m, "straight");
        assert!(m.vertices.iter().all(|v| v[2] == 0.0 || v[2] == 1.5));
        let reach = |z: f32| {
            m.vertices
                .iter()
                .filter(|v| v[2] == z)
                .fold(f32::MIN, |r, v| r.max(v[0]))
        };
        assert_eq!(reach(0.0), reach(1.5));
        assert_eq!(pieces(&m), 1, "pads 5 mm apart join");
    }

    #[test]
    fn far_pads_stay_apart_and_near_ones_join() {
        let m = support_raft(&[(0.0, 0.0), (6.0, 1.0), (40.0, 40.0)], 2.5, 1.0, 2.0, 30.0)
            .expect("raft");
        check(&m, "three pads");
        assert_eq!(pieces(&m), 2);
    }

    #[test]
    fn a_ring_of_pads_fills_its_middle() {
        // Twelve pads 7.8 mm apart on a 15 mm circle join into a ring whose
        // middle would be a hole. It is filled: the raft is one solid disc.
        let ring: Vec<(f32, f32)> = (0..12)
            .map(|i| {
                let a = i as f32 / 12.0 * std::f32::consts::TAU;
                (15.0 * a.cos(), 15.0 * a.sin())
            })
            .collect();
        let m = support_raft(&ring, 2.0, 1.0, 2.0, 30.0).expect("raft");
        check(&m, "ring");
        assert_eq!(pieces(&m), 1);
        // A ring 12 to 18 mm out would hold about 565 mm³; the disc about 1000.
        let volume = m.signed_volume_mm3();
        assert!(volume > 850.0, "{volume} mm³");
    }

    /// Holes right through the pieces of a closed mesh: its genus, from
    /// V − E + F = 2 × pieces − 2 × genus.
    fn holes_through(m: &Mesh) -> i64 {
        let mut used: Vec<u32> = m.indices.clone();
        used.sort_unstable();
        used.dedup();
        let (v, f) = (used.len() as i64, m.triangle_count() as i64);
        let e = 3 * f / 2;
        (2 * pieces(m) as i64 - (v - e + f)) / 2
    }

    /// The area of the faces that lie on the bed.
    fn bed_area(m: &Mesh) -> f32 {
        m.indices
            .chunks_exact(3)
            .map(|t| [t[0], t[1], t[2]].map(|i| m.vertices[i as usize]))
            .filter(|v| v.iter().all(|p| p[2] == 0.0))
            .map(|[a, b, c]| {
                ((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])).abs() * 0.5
            })
            .sum()
    }

    #[test]
    fn every_kind_gives_closed_shells_for_any_layout() {
        let mut seed = 11;
        for round in 0..16 {
            let n = 1 + round % 6 * 4;
            let spread = 5.0 + (round % 4) as f32 * 15.0;
            let points: Vec<(f32, f32)> = (0..n)
                .map(|_| (random(&mut seed) * spread, random(&mut seed) * spread))
                .collect();
            for kind in RaftKind::ALL {
                for (thickness, angle) in [(1.0, 30.0), (0.2, 0.0), (2.0, 10.0), (5.0, 70.0)] {
                    let m = raft(kind, &points, 2.0, thickness, 1.0, angle).expect("raft");
                    let what = format!("{kind:?}, round {round}, {thickness} mm at {angle}°");
                    check(&m, &what);
                    if kind != RaftKind::Grid {
                        assert_eq!(holes_through(&m), 0, "{what}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_solid_raft_is_one_plate_under_each_group() {
        // Feet on a ring: a skate is a ring of pads, filled; a solid raft is
        // the plate round all of them, a little bigger again.
        let mut ring: Vec<(f32, f32)> = (0..8)
            .map(|i| {
                let a = i as f32 / 8.0 * std::f32::consts::TAU;
                (20.0 * a.cos(), 20.0 * a.sin())
            })
            .collect();
        let solid = raft(RaftKind::Solid, &ring, 2.0, 1.0, 2.0, 30.0).expect("raft");
        check(&solid, "solid");
        assert_eq!(pieces(&solid), 1);
        assert_eq!(holes_through(&solid), 0);
        // The octagon through the pads' outer corners holds about 1,650 mm².
        let volume = solid.signed_volume_mm3();
        assert!(volume > 1500.0, "{volume} mm³");
        // Feet far off get a plate of their own instead of a bridge.
        ring.push((150.0, 0.0));
        let two = raft(RaftKind::Solid, &ring, 2.0, 1.0, 2.0, 30.0).expect("raft");
        check(&two, "two groups");
        assert_eq!(pieces(&two), 2);
        assert!(two.signed_volume_mm3() < volume + 60.0);
    }

    #[test]
    fn a_grid_raft_holds_together_with_open_squares() {
        let feet = [
            (0.0, 0.0),
            (40.0, 0.0),
            (40.0, 40.0),
            (0.0, 40.0),
            (20.0, 20.0),
            (9.0, 31.0),
        ];
        for (thickness, angle) in [(1.0, 30.0), (1.0, 0.0), (2.0, 45.0)] {
            let solid = raft(RaftKind::Solid, &feet, 2.0, thickness, 1.0, angle).expect("solid");
            let grid = raft(RaftKind::Grid, &feet, 2.0, thickness, 1.0, angle).expect("grid");
            let what = format!("{thickness} mm at {angle}°");
            check(&grid, &what);
            assert_eq!(pieces(&grid), 1, "{what}: one piece");
            let holes = holes_through(&grid);
            // Wider lips need wider squares, so there are fewer of them.
            assert!(holes >= 10, "{what}: {holes} holes");
            // The lip overhangs the squares at the top, but on the bed, where
            // the raft is peeled off the film, they are open.
            let (s, g) = (solid.signed_volume_mm3(), grid.signed_volume_mm3());
            assert!(g < s * 0.8, "{what}: grid {g} mm³, solid {s}");
            let (s, g) = (bed_area(&solid), bed_area(&grid));
            assert!(g < s * 0.65, "{what}: grid {g} mm² on the bed, solid {s}");
            // The solid plate's outline, and nothing past it.
            let (slo, shi) = solid.bounds().unwrap();
            let (glo, ghi) = grid.bounds().unwrap();
            for k in 0..2 {
                let near = |a: f32, b: f32| (a - b).abs() <= 2.0 * CELL_MM;
                assert!(
                    near(slo[k], glo[k]) && near(shi[k], ghi[k]),
                    "{what}: {glo:?} {ghi:?}"
                );
            }
        }
    }

    #[test]
    fn rafts_of_every_kind_come_out_the_same_each_time() {
        let points = [
            (0.0, 0.0),
            (6.0, 1.0),
            (20.0, 20.0),
            (3.0, 9.0),
            (31.0, -4.0),
        ];
        for kind in RaftKind::ALL {
            let a = raft(kind, &points, 2.5, 1.0, 2.0, 30.0).expect("raft");
            let b = raft(kind, &points, 2.5, 1.0, 2.0, 30.0).expect("raft");
            assert_eq!(a.vertices, b.vertices, "{kind:?}");
            assert_eq!(a.indices, b.indices, "{kind:?}");
        }
    }

    #[test]
    fn raft_kinds_go_by_name() {
        for kind in RaftKind::ALL {
            assert_eq!(RaftKind::from_name(kind.label()), Some(kind));
            assert_eq!(
                RaftKind::from_name(&kind.label().to_uppercase()),
                Some(kind)
            );
        }
        assert_eq!(RaftKind::from_name("wedge"), None);
    }

    #[test]
    fn a_huge_spread_coarsens_the_grid_instead_of_giving_up() {
        let m = support_raft(&[(0.0, 0.0), (900.0, 700.0)], 2.0, 1.0, 1.0, 30.0).expect("raft");
        check(&m, "huge");
        assert_eq!(pieces(&m), 2);
    }

    #[test]
    fn nothing_to_stand_on_gives_no_raft() {
        assert!(support_raft(&[], 2.0, 1.0, 1.0, 30.0).is_none());
        assert!(support_raft(&[(f32::NAN, 0.0)], 2.0, 1.0, 1.0, 30.0).is_none());
        let odd = support_raft(&[(1.0, 1.0)], f32::NAN, f32::NAN, f32::INFINITY, f32::NAN);
        check(&odd.expect("raft"), "odd settings");
    }

    #[test]
    fn a_crowded_plate_meshes_quickly() {
        let mut seed = 3;
        let points: Vec<(f32, f32)> = (0..600)
            .map(|_| (random(&mut seed) * 180.0, random(&mut seed) * 100.0))
            .collect();
        let start = std::time::Instant::now();
        let m = support_raft(&points, 2.0, 1.0, 2.0, 30.0).expect("raft");
        let took = start.elapsed();
        for kind in [RaftKind::Solid, RaftKind::Grid] {
            let start = std::time::Instant::now();
            let r = raft(kind, &points, 2.0, 1.0, 2.0, 30.0).expect("raft");
            check(&r, &format!("crowded {kind:?}"));
            eprintln!(
                "crowded {kind:?}: {} triangles in {:?}",
                r.triangle_count(),
                start.elapsed()
            );
        }
        check(&m, "crowded");
        assert!(
            m.triangle_count() < 400_000,
            "{} triangles",
            m.triangle_count()
        );
        eprintln!("crowded raft: {} triangles in {took:?}", m.triangle_count());
    }
}
