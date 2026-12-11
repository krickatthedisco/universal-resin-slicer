//! Raised and sunken relief from flat outlines: text and SVG artwork.
//!
//! An outline is filled with triangles, split finer where it has to bend
//! over a curved surface, and pulled out into a closed solid: a front face,
//! a back face, and a wall along every edge of the outline. On a model the
//! faces follow its surface, so letters sit flush on a curved side.

use crate::bvh::{Bvh, Hit};
use crate::mesh::Mesh;
use glam::Vec3;
use lyon_tessellation::path::Path;
use lyon_tessellation::{
    BuffersBuilder, FillOptions, FillRule, FillTessellator, FillVertex, VertexBuffers,
};
use rayon::prelude::*;
use std::collections::{HashMap, VecDeque};

/// A filled outline: points in the plane and counter-clockwise triangles
/// that share every edge with a neighbour, so the outline's edges are the
/// ones used once.
#[derive(Clone, Debug, Default)]
pub struct Flat {
    pub points: Vec<[f32; 2]>,
    pub tris: Vec<[u32; 3]>,
}

fn edge_key(a: u32, b: u32) -> u64 {
    let (lo, hi) = if a < b { (a, b) } else { (b, a) };
    (u64::from(lo) << 32) | u64::from(hi)
}

fn cross2(a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> f32 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

impl Flat {
    /// Fills `path` with the non-zero rule, so overlapping letters and
    /// shapes merge. `tolerance` is how far a flattened curve may stray.
    pub fn fill(path: &Path, tolerance: f32, rule: FillRule) -> Option<Flat> {
        let mut buffers: VertexBuffers<[f32; 2], u32> = VertexBuffers::new();
        let options = FillOptions::tolerance(tolerance.max(1e-4)).with_fill_rule(rule);
        FillTessellator::new()
            .tessellate_path(
                path,
                &options,
                &mut BuffersBuilder::new(&mut buffers, |v: FillVertex| v.position().to_array()),
            )
            .ok()?;
        // Points at the same spot become one, so faces that meet there share it.
        let mut remap = Vec::with_capacity(buffers.vertices.len());
        let mut seen: HashMap<(u32, u32), u32> = HashMap::new();
        let mut points = Vec::new();
        for p in &buffers.vertices {
            if !p[0].is_finite() || !p[1].is_finite() {
                remap.push(u32::MAX);
                continue;
            }
            let key = ((p[0] + 0.0).to_bits(), (p[1] + 0.0).to_bits());
            let id = *seen.entry(key).or_insert_with(|| {
                points.push(*p);
                points.len() as u32 - 1
            });
            remap.push(id);
        }
        let mut tris = Vec::with_capacity(buffers.indices.len() / 3);
        for t in buffers.indices.chunks_exact(3) {
            let [a, b, c] = [
                remap[t[0] as usize],
                remap[t[1] as usize],
                remap[t[2] as usize],
            ];
            if a == u32::MAX || b == u32::MAX || c == u32::MAX || a == b || b == c || a == c {
                continue;
            }
            let area = cross2(points[a as usize], points[b as usize], points[c as usize]);
            if area > 0.0 {
                tris.push([a, b, c]);
            } else if area < 0.0 {
                tris.push([a, c, b]);
            }
        }
        let mut flat = Flat { points, tris };
        flat.mend();
        flat.split_pinches();
        flat.compact();
        (!flat.tris.is_empty()).then_some(flat)
    }

    /// Splits faces along edges that end on another face's edge, so every
    /// edge is shared whole. The fill leaves a point in the middle of a
    /// neighbour's edge now and then, where it dropped a sliver.
    fn mend(&mut self) {
        for _ in 0..4 {
            let open = self.open_edges();
            if open.is_empty() {
                return;
            }
            // Points that lie on an open edge, strictly between its ends.
            // A grid over the outline's points keeps the search linear.
            let mut inserts: HashMap<u64, Vec<u32>> = HashMap::new();
            let ends: Vec<u32> = {
                let mut v: Vec<u32> = open.iter().flat_map(|&[a, b]| [a, b]).collect();
                v.sort_unstable();
                v.dedup();
                v
            };
            let total: f32 = open
                .iter()
                .map(|&[a, b]| {
                    let (p, q) = (self.points[a as usize], self.points[b as usize]);
                    (q[0] - p[0]).hypot(q[1] - p[1])
                })
                .sum();
            let cell = (total / open.len() as f32).max(1e-4);
            let key = |p: [f32; 2]| ((p[0] / cell).floor() as i64, (p[1] / cell).floor() as i64);
            let mut grid: HashMap<(i64, i64), Vec<u32>> = HashMap::with_capacity(ends.len());
            for &p in &ends {
                grid.entry(key(self.points[p as usize]))
                    .or_default()
                    .push(p);
            }
            let mut near = Vec::new();
            for &[a, b] in &open {
                let (pa, pb) = (self.points[a as usize], self.points[b as usize]);
                let d = [pb[0] - pa[0], pb[1] - pa[1]];
                let len2 = d[0] * d[0] + d[1] * d[1];
                if len2 <= 0.0 {
                    continue;
                }
                let len = len2.sqrt();
                let slack = 1e-5 * (1.0 + len);
                let lo = key([pa[0].min(pb[0]) - slack, pa[1].min(pb[1]) - slack]);
                let hi = key([pa[0].max(pb[0]) + slack, pa[1].max(pb[1]) + slack]);
                // A long slanted edge crosses few of the cells its box covers;
                // walking the box is still cheap next to the quadratic scan.
                if (hi.0 - lo.0 + 1) * (hi.1 - lo.1 + 1) > 4096 {
                    near.clear();
                    near.extend(ends.iter().copied());
                } else {
                    near.clear();
                    for gx in lo.0..=hi.0 {
                        for gy in lo.1..=hi.1 {
                            if let Some(list) = grid.get(&(gx, gy)) {
                                near.extend(list.iter().copied());
                            }
                        }
                    }
                }
                let mut on: Vec<(f32, u32)> = Vec::new();
                for &p in &near {
                    if p == a || p == b {
                        continue;
                    }
                    let q = self.points[p as usize];
                    let t = ((q[0] - pa[0]) * d[0] + (q[1] - pa[1]) * d[1]) / len2;
                    if t <= 1e-6 || t >= 1.0 - 1e-6 {
                        continue;
                    }
                    if cross2(pa, pb, q).abs() / len < slack {
                        on.push((t, p));
                    }
                }
                if !on.is_empty() {
                    on.sort_by(|x, y| x.0.total_cmp(&y.0));
                    on.dedup_by(|x, y| x.1 == y.1);
                    inserts.insert(edge_key(a, b), on.into_iter().map(|(_, p)| p).collect());
                }
            }
            if inserts.is_empty() {
                return;
            }
            let mut out = Vec::with_capacity(self.tris.len() + inserts.len() * 2);
            for &[a, b, c] in &self.tris {
                let corners = [a, b, c];
                // Walk the triangle's outline with the extra points in order,
                // then fan it from a corner that is not on a split edge.
                let mut ring = Vec::with_capacity(6);
                let mut split = false;
                for i in 0..3 {
                    let (p, q) = (corners[i], corners[(i + 1) % 3]);
                    ring.push(p);
                    if let Some(mid) = inserts.get(&edge_key(p, q)) {
                        split = true;
                        if p < q {
                            ring.extend(mid.iter().copied());
                        } else {
                            ring.extend(mid.iter().rev().copied());
                        }
                    }
                }
                if !split {
                    out.push([a, b, c]);
                    continue;
                }
                fan_convex(&self.points, &ring, &mut out);
            }
            self.tris = out;
        }
    }

    /// Gives each fan of faces its own copy of a point where the outline
    /// touches itself, like the middle of a bow tie. Pulled out, such a
    /// point would put four walls on one edge.
    fn split_pinches(&mut self) {
        let n = self.points.len();
        let mut start = vec![0u32; n + 1];
        for t in &self.tris {
            for &v in t {
                start[v as usize + 1] += 1;
            }
        }
        for i in 0..n {
            start[i + 1] += start[i];
        }
        let mut fill = start.clone();
        let mut around = vec![0u32; self.tris.len() * 3];
        for (ti, t) in self.tris.iter().enumerate() {
            for &v in t {
                around[fill[v as usize] as usize] = ti as u32;
                fill[v as usize] += 1;
            }
        }
        for v in 0..n {
            let faces = &around[start[v] as usize..start[v + 1] as usize];
            if faces.len() < 2 {
                continue;
            }
            // Faces around `v` that share an edge through it are one fan.
            let mut group: Vec<usize> = (0..faces.len()).collect();
            fn root(group: &mut [usize], mut i: usize) -> usize {
                while group[i] != i {
                    group[i] = group[group[i]];
                    i = group[i];
                }
                i
            }
            let mut by_other: HashMap<u32, usize> = HashMap::new();
            for (slot, &f) in faces.iter().enumerate() {
                let t = self.tris[f as usize];
                let k = t.iter().position(|&x| x as usize == v).unwrap_or(0);
                for other in [t[(k + 1) % 3], t[(k + 2) % 3]] {
                    if let Some(&prev) = by_other.get(&other) {
                        let (a, b) = (root(&mut group, prev), root(&mut group, slot));
                        group[a] = b;
                    } else {
                        by_other.insert(other, slot);
                    }
                }
            }
            let mut copies: HashMap<usize, u32> = HashMap::new();
            let first = root(&mut group, 0);
            let faces: Vec<u32> = faces.to_vec();
            for (slot, &f) in faces.iter().enumerate() {
                let r = root(&mut group, slot);
                if r == first {
                    continue;
                }
                let id = *copies.entry(r).or_insert_with(|| {
                    self.points.push(self.points[v]);
                    self.points.len() as u32 - 1
                });
                for x in self.tris[f as usize].iter_mut() {
                    if *x as usize == v {
                        *x = id;
                    }
                }
            }
        }
    }

    /// Edges used by one face, in that face's direction: the outline, with
    /// the inside on the left.
    pub fn boundary(&self) -> Vec<[u32; 2]> {
        self.open_edges()
    }

    fn open_edges(&self) -> Vec<[u32; 2]> {
        let mut uses: HashMap<u64, (u32, [u32; 2])> = HashMap::with_capacity(self.tris.len() * 2);
        for &[a, b, c] in &self.tris {
            for (p, q) in [(a, b), (b, c), (c, a)] {
                let e = uses.entry(edge_key(p, q)).or_insert((0, [p, q]));
                e.0 += 1;
            }
        }
        let mut open: Vec<[u32; 2]> = uses
            .into_values()
            .filter(|(n, _)| *n == 1)
            .map(|(_, e)| e)
            .collect();
        open.sort_unstable();
        open
    }

    /// Drops points no face uses.
    fn compact(&mut self) {
        let mut used = vec![u32::MAX; self.points.len()];
        let mut points = Vec::with_capacity(self.points.len());
        for t in &mut self.tris {
            for v in t.iter_mut() {
                let slot = &mut used[*v as usize];
                if *slot == u32::MAX {
                    *slot = points.len() as u32;
                    points.push(self.points[*v as usize]);
                }
                *v = *slot;
            }
        }
        self.points = points;
    }

    /// The outline as closed rings of points with the filled side on the
    /// left: outer edges run counter-clockwise, the edges of holes clockwise.
    pub fn loops(&self) -> Vec<Vec<[f32; 2]>> {
        let mut next: HashMap<u32, Vec<u32>> = HashMap::new();
        for [a, b] in self.boundary() {
            next.entry(a).or_default().push(b);
        }
        let mut starts: Vec<u32> = next.keys().copied().collect();
        starts.sort_unstable();
        let mut rings = Vec::new();
        for start in starts {
            let mut ring = Vec::new();
            let mut at = start;
            while let Some(to) = next.get_mut(&at).and_then(Vec::pop) {
                ring.push(self.points[at as usize]);
                at = to;
                if at == start {
                    break;
                }
            }
            if ring.len() >= 3 {
                rings.push(ring);
            }
        }
        rings
    }

    /// A copy scaled about the origin, and flipped left to right if asked.
    /// Triangles stay counter-clockwise either way.
    pub fn scaled(&self, scale: f32, mirror: bool) -> Flat {
        let sx = if mirror { -scale } else { scale };
        Flat {
            points: self
                .points
                .iter()
                .map(|p| [p[0] * sx, p[1] * scale])
                .collect(),
            tris: if mirror {
                self.tris.iter().map(|&[a, b, c]| [a, c, b]).collect()
            } else {
                self.tris.clone()
            },
        }
    }

    pub fn area(&self) -> f32 {
        self.tris
            .iter()
            .map(|&[a, b, c]| {
                cross2(
                    self.points[a as usize],
                    self.points[b as usize],
                    self.points[c as usize],
                ) * 0.5
            })
            .sum()
    }

    pub fn bounds(&self) -> ([f32; 2], [f32; 2]) {
        let mut min = [f32::MAX; 2];
        let mut max = [f32::MIN; 2];
        for p in &self.points {
            min = [min[0].min(p[0]), min[1].min(p[1])];
            max = [max[0].max(p[0]), max[1].max(p[1])];
        }
        (min, max)
    }

    /// Halves every edge longer than `max_edge` until none is, keeping
    /// neighbouring faces joined along the new points.
    pub fn refine(&mut self, max_edge: f32) {
        // Also refuses NaN.
        if max_edge.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) {
            return;
        }
        let max2 = max_edge * max_edge;
        let len2 = |p: [f32; 2], q: [f32; 2]| {
            let (dx, dy) = (q[0] - p[0], q[1] - p[1]);
            dx * dx + dy * dy
        };
        for _ in 0..16 {
            let mut mids: HashMap<u64, u32> = HashMap::new();
            for &[a, b, c] in &self.tris {
                for (p, q) in [(a, b), (b, c), (c, a)] {
                    let (pp, pq) = (self.points[p as usize], self.points[q as usize]);
                    if len2(pp, pq) > max2 {
                        let next = self.points.len() as u32;
                        if let std::collections::hash_map::Entry::Vacant(slot) =
                            mids.entry(edge_key(p, q))
                        {
                            slot.insert(next);
                            self.points
                                .push([(pp[0] + pq[0]) * 0.5, (pp[1] + pq[1]) * 0.5]);
                        }
                    }
                }
            }
            if mids.is_empty() {
                return;
            }
            // Guard against runaway growth on absurd input.
            if self.points.len() > 4_000_000 {
                return;
            }
            let mut out = Vec::with_capacity(self.tris.len() * 3);
            for &t in &self.tris {
                let m = [
                    mids.get(&edge_key(t[0], t[1])).copied(),
                    mids.get(&edge_key(t[1], t[2])).copied(),
                    mids.get(&edge_key(t[2], t[0])).copied(),
                ];
                match m.iter().filter(|x| x.is_some()).count() {
                    0 => out.push(t),
                    1 => {
                        let i = m.iter().position(|x| x.is_some()).unwrap_or(0);
                        let (v0, v1, v2) = (t[i], t[(i + 1) % 3], t[(i + 2) % 3]);
                        let mid = m[i].unwrap_or(v0);
                        out.push([v0, mid, v2]);
                        out.push([mid, v1, v2]);
                    }
                    2 => {
                        // Turn the triangle so the edge left whole runs v2 to v0.
                        let whole = m.iter().position(|x| x.is_none()).unwrap_or(0);
                        let i = (whole + 1) % 3;
                        let (v0, v1, v2) = (t[i], t[(i + 1) % 3], t[(i + 2) % 3]);
                        let x = m[i].unwrap_or(v0);
                        let y = m[(i + 1) % 3].unwrap_or(v1);
                        out.push([x, v1, y]);
                        let p = |v: u32| self.points[v as usize];
                        if len2(p(v0), p(y)) <= len2(p(x), p(v2)) {
                            out.push([v0, x, y]);
                            out.push([v0, y, v2]);
                        } else {
                            out.push([v0, x, v2]);
                            out.push([x, y, v2]);
                        }
                    }
                    _ => {
                        let (x, y, z) = (
                            m[0].unwrap_or(t[0]),
                            m[1].unwrap_or(t[1]),
                            m[2].unwrap_or(t[2]),
                        );
                        out.push([t[0], x, z]);
                        out.push([x, t[1], y]);
                        out.push([z, y, t[2]]);
                        out.push([x, y, z]);
                    }
                }
            }
            self.tris = out;
        }
    }
}

/// Fans a convex ring (a triangle with extra points on its sides) from a
/// corner whose two neighbours are not both on its own sides, so no face
/// comes out flat.
fn fan_convex(points: &[[f32; 2]], ring: &[u32], out: &mut Vec<[u32; 3]>) {
    let n = ring.len();
    // The best apex makes the fattest thinnest triangle.
    let mut best = (f32::MIN, 0);
    for apex in 0..n {
        let mut worst = f32::MAX;
        for k in 1..n - 1 {
            let (a, b, c) = (ring[apex], ring[(apex + k) % n], ring[(apex + k + 1) % n]);
            let area = cross2(points[a as usize], points[b as usize], points[c as usize]);
            worst = worst.min(area);
        }
        if worst > best.0 {
            best = (worst, apex);
        }
    }
    let apex = best.1;
    for k in 1..n - 1 {
        out.push([ring[apex], ring[(apex + k) % n], ring[(apex + k + 1) % n]]);
    }
}

/// Where a relief sits: a point, the outward normal and the reading-up
/// direction, all in the frame the relief is built in.
#[derive(Clone, Copy, Debug)]
pub struct Frame {
    pub origin: Vec3,
    pub normal: Vec3,
    pub up: Vec3,
}

impl Frame {
    /// A right-handed frame: +X reads along the line, +Y up the letters,
    /// +Z out of the surface.
    pub fn new(origin: Vec3, normal: Vec3, up_hint: Vec3) -> Frame {
        let normal = normal.try_normalize().unwrap_or(Vec3::Z);
        let mut up = up_hint - normal * up_hint.dot(normal);
        if up.length_squared() < 1e-6 {
            // Looking straight along the hint: fall back to another axis.
            let alt = if normal.y.abs() < 0.9 {
                Vec3::Y
            } else {
                Vec3::X
            };
            up = alt - normal * alt.dot(normal);
        }
        Frame {
            origin,
            normal,
            up: up.normalize(),
        }
    }

    pub fn right(&self) -> Vec3 {
        self.up.cross(self.normal)
    }

    /// Turns the reading direction about the normal.
    pub fn rotated(&self, degrees: f32) -> Frame {
        let (s, c) = degrees.to_radians().sin_cos();
        let up = self.up * c - self.right() * s;
        Frame { up, ..*self }
    }

    pub fn at(&self, p: [f32; 2]) -> Vec3 {
        self.origin + self.right() * p[0] + self.up * p[1]
    }
}

/// Raised (embossed) or sunken (engraved), and how deep.
#[derive(Clone, Copy, Debug)]
pub struct Relief {
    pub engrave: bool,
    pub depth_mm: f32,
    /// Bend the faces over the surface instead of keeping the top flat.
    pub follow_surface: bool,
}

impl Relief {
    /// How far a raised relief reaches into the model, so it fuses with it.
    pub fn sink(&self) -> f32 {
        (self.depth_mm * 0.3).clamp(0.2, 0.8)
    }

    /// How far an engraving's cutter stands proud of the surface, so it
    /// opens cleanly through the skin.
    pub fn clearance(&self) -> f32 {
        (self.depth_mm * 0.5).clamp(0.3, 2.0)
    }
}

/// Facing hits on the line through `base` along `normal`, as heights over
/// the plane (+ out along the normal).
fn facing_heights(
    bvh: &Bvh,
    normal: Vec3,
    base: Vec3,
    reach: f32,
    hits: &mut Vec<Hit>,
    out: &mut Vec<f32>,
) {
    out.clear();
    bvh.ray_all(base + normal * reach, -normal, reach * 2.0, hits);
    for hit in hits.iter() {
        if hit.normal.dot(normal) > 0.0 {
            out.push(reach - hit.t);
        }
    }
}

fn nearest(heights: &[f32], to: f32) -> Option<f32> {
    heights
        .iter()
        .copied()
        .min_by(|a, b| (a - to).abs().total_cmp(&(b - to).abs()))
}

/// The surface under a relief: its height over the frame's plane on a grid
/// of points, grown out from the anchor so the relief hugs one unbroken
/// patch. A line that slips past an edge onto a wall far behind, or onto
/// another part of the model, does not drag the letters there: past the
/// end of the patch the relief carries on at the height of its edge.
struct Field {
    min: [f32; 2],
    step: f32,
    cols: usize,
    rows: usize,
    height: Vec<f32>,
    /// Whether a point lies on the patch, not past its edge.
    on: Vec<bool>,
}

impl Field {
    fn build(
        bvh: &Bvh,
        frame: &Frame,
        (min, max): ([f32; 2], [f32; 2]),
        reach: f32,
        jump: f32,
    ) -> Field {
        let extent = (max[0] - min[0]).max(max[1] - min[1]).max(1e-3);
        let step = (extent / 192.0).max(0.1);
        let cols = ((max[0] - min[0]) / step).ceil() as usize + 3;
        let rows = ((max[1] - min[1]) / step).ceil() as usize + 3;
        let min = [min[0] - step, min[1] - step];
        let count = cols * rows;
        let found: Vec<Vec<f32>> = (0..count)
            .into_par_iter()
            .map_init(Vec::new, |hits, k| {
                let p = [
                    min[0] + (k % cols) as f32 * step,
                    min[1] + (k / cols) as f32 * step,
                ];
                let mut out = Vec::new();
                facing_heights(bvh, frame.normal, frame.at(p), reach, hits, &mut out);
                out
            })
            .collect();
        let neighbours = |k: usize| {
            let (c, r) = (k % cols, k / cols);
            [
                (c > 0).then(|| k - 1),
                (c + 1 < cols).then(|| k + 1),
                (r > 0).then(|| k - cols),
                (r + 1 < rows).then(|| k + cols),
            ]
            .into_iter()
            .flatten()
        };
        let mut height = vec![0.0f32; count];
        let mut on = vec![false; count];
        // Start where the relief is anchored: the frame's origin sits on
        // the surface, so its own height there is zero.
        let c = ((-min[0] / step).round().max(0.0) as usize).min(cols - 1);
        let r = ((-min[1] / step).round().max(0.0) as usize).min(rows - 1);
        let seed = (0..count)
            .filter(|&k| !found[k].is_empty())
            .min_by_key(|&k| {
                let (dc, dr) = ((k % cols) as i64 - c as i64, (k / cols) as i64 - r as i64);
                dc * dc + dr * dr
            });
        let mut queue = VecDeque::new();
        if let Some(seed) = seed
            && let Some(h) = nearest(&found[seed], 0.0)
        {
            height[seed] = h;
            on[seed] = true;
            queue.push_back(seed);
        }
        // Grow over every neighbour whose surface carries on from this one
        // without a jump.
        let jump = jump + step * 2.0;
        while let Some(k) = queue.pop_front() {
            for j in neighbours(k) {
                if on[j] {
                    continue;
                }
                if let Some(h) = nearest(&found[j], height[k])
                    && (h - height[k]).abs() <= jump
                {
                    height[j] = h;
                    on[j] = true;
                    queue.push_back(j);
                }
            }
        }
        // Past the patch's edge, carry on at the average height of the
        // ring before, so the overhang stays smooth.
        let mut done = on.clone();
        let mut ring: Vec<usize> = (0..count).filter(|&k| on[k]).collect();
        let mut queued = done.clone();
        while !ring.is_empty() {
            let mut next = Vec::new();
            for &k in &ring {
                for j in neighbours(k) {
                    if !queued[j] {
                        queued[j] = true;
                        next.push(j);
                    }
                }
            }
            for &j in &next {
                let (sum, n) = neighbours(j)
                    .filter(|&i| done[i])
                    .fold((0.0, 0), |(s, n), i| (s + height[i], n + 1));
                height[j] = if n > 0 { sum / n as f32 } else { 0.0 };
            }
            for &j in &next {
                done[j] = true;
            }
            ring = next;
        }
        Field {
            min,
            step,
            cols,
            rows,
            height,
            on,
        }
    }

    /// The patch's height under `p`, blended between the grid points, and
    /// how many of the four grid points around `p` are on the patch.
    fn sample(&self, p: [f32; 2]) -> (f32, usize) {
        let x = ((p[0] - self.min[0]) / self.step).clamp(0.0, (self.cols - 1) as f32);
        let y = ((p[1] - self.min[1]) / self.step).clamp(0.0, (self.rows - 1) as f32);
        let c = (x.floor() as usize).min(self.cols - 2);
        let r = (y.floor() as usize).min(self.rows - 2);
        let (fx, fy) = (x - c as f32, y - r as f32);
        let k = r * self.cols + c;
        let corners = [k, k + 1, k + self.cols, k + self.cols + 1];
        let h = |i: usize| self.height[corners[i]];
        let value =
            (h(0) * (1.0 - fx) + h(1) * fx) * (1.0 - fy) + (h(2) * (1.0 - fx) + h(3) * fx) * fy;
        (value, corners.iter().filter(|&&i| self.on[i]).count())
    }
}

/// Thinnest a relief gets anywhere, so its faces never cross.
const MIN_THICK: f32 = 0.05;

/// A relief solid, and how much of it hangs past the edge of the surface.
pub struct Extruded {
    pub mesh: Mesh,
    /// The share of the outline's points that are not over the surface.
    pub hanging: f32,
}

/// Pulls `flat` out into a closed solid at `frame`. With a surface, the
/// back of a raised relief (and the top of an engraving's cutter) follows
/// it, and so does the front when the relief follows the surface.
pub fn extrude(flat: &Flat, frame: &Frame, relief: &Relief, surface: Option<&Bvh>) -> Extruded {
    let depth = if relief.depth_mm.is_finite() {
        relief.depth_mm.clamp(0.05, 100.0)
    } else {
        1.0
    };
    let bounds = flat.bounds();
    let (min, max) = bounds;
    let reach = ((max[0] - min[0]).hypot(max[1] - min[1]) + depth * 2.0).max(5.0);
    let n = flat.points.len();
    let mut heights = vec![0.0f32; n];
    let mut hanging = 0.0;
    if let Some(bvh) = surface {
        // A step bigger than this breaks the patch: past it the letters
        // bridge over instead of dropping onto whatever lies behind.
        let short = (max[0] - min[0]).min(max[1] - min[1]);
        let jump = (depth * 2.0).max(short * 0.2).max(0.5);
        let field = Field::build(bvh, frame, bounds, reach, jump);
        let placed: Vec<(f32, bool)> = flat
            .points
            .par_iter()
            .map_init(
                || (Vec::new(), Vec::new()),
                |(hits, found), p| {
                    let (guess, on) = field.sample(*p);
                    facing_heights(bvh, frame.normal, frame.at(*p), reach, hits, found);
                    // The point's own surface where it agrees with the
                    // patch, so creases and edges stay sharp between grid
                    // points.
                    match nearest(found, guess) {
                        Some(h) if on > 0 && (h - guess).abs() <= jump * 0.5 => (h, true),
                        _ => (guess, on == 4),
                    }
                },
            )
            .collect();
        let mut off = 0usize;
        for (slot, (h, on)) in heights.iter_mut().zip(placed) {
            *slot = h;
            off += usize::from(!on);
        }
        hanging = off as f32 / n.max(1) as f32;
    }
    // On nothing, a relief is just a plaque: no need to reach into anything.
    let (sink, clear) = match surface {
        Some(_) => (relief.sink(), relief.clearance()),
        None => (0.0, 0.0),
    };
    let mut mesh = Mesh {
        vertices: Vec::with_capacity(n * 2),
        indices: Vec::with_capacity(flat.tris.len() * 6 + n * 6),
    };
    let mut backs = Vec::with_capacity(n);
    for (p, &h) in flat.points.iter().zip(&heights) {
        let (top, bottom) = match (relief.engrave, relief.follow_surface) {
            (false, true) => (h + depth, h - sink),
            (false, false) => (depth, (h - sink).min(depth - MIN_THICK)),
            (true, true) => (h + clear, h - depth),
            (true, false) => ((h + clear).max(-depth + MIN_THICK), -depth),
        };
        let base = frame.at(*p);
        mesh.vertices.push((base + frame.normal * top).to_array());
        backs.push((base + frame.normal * bottom).to_array());
    }
    mesh.vertices.extend(backs);
    let n = n as u32;
    for &[a, b, c] in &flat.tris {
        mesh.indices.extend([a, b, c]);
        mesh.indices.extend([n + a, n + c, n + b]);
    }
    for [a, b] in flat.boundary() {
        mesh.indices.extend([a, n + a, n + b]);
        mesh.indices.extend([a, n + b, b]);
    }
    Extruded { mesh, hanging }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::{BUNDLED, TextStyle, layout};
    use lyon_tessellation::math::point;

    fn check_closed(mesh: &Mesh, what: &str) {
        let health = mesh.health();
        assert_eq!(health.open_edges, 0, "{what}: open edges");
        assert_eq!(health.nonmanifold_edges, 0, "{what}: non-manifold edges");
        assert_eq!(health.flipped, 0, "{what}: flipped faces");
        assert!(mesh.signed_volume_mm3() > 0.0, "{what}: inside out");
    }

    fn text_flat(text: &str, font: &str, height: f32) -> Flat {
        let style = TextStyle {
            font: font.into(),
            height_mm: height,
            ..TextStyle::default()
        };
        let laid = layout(text, &style).unwrap();
        Flat::fill(&laid.path, 0.01, FillRule::NonZero).unwrap()
    }

    #[test]
    fn every_font_extrudes_to_a_closed_solid() {
        for (font, _) in BUNDLED {
            for text in ["Amber", "R&D 8% @ 0.05", "ÀÉÎÕÜ ß", "Wq\nxyz"] {
                let flat = text_flat(text, font, 5.0);
                let frame = Frame::new(Vec3::ZERO, Vec3::Z, Vec3::Y);
                let relief = Relief {
                    engrave: false,
                    depth_mm: 1.0,
                    follow_surface: false,
                };
                let mesh = extrude(&flat, &frame, &relief, None).mesh;
                check_closed(&mesh, &format!("{font} {text:?}"));
                let volume = mesh.signed_volume_mm3();
                let expect = flat.area() * relief.depth_mm;
                assert!(
                    (volume - expect).abs() < expect * 1e-3 + 1e-3,
                    "{font} {text:?}: {volume} vs {expect}"
                );
            }
        }
    }

    #[test]
    fn joined_script_letters_merge_into_one_outline() {
        // Dancing Script's letters overlap where they join.
        let flat = text_flat("minimum", "Dancing Script", 8.0);
        let mesh = extrude(
            &flat,
            &Frame::new(Vec3::ZERO, Vec3::Z, Vec3::Y),
            &Relief {
                engrave: false,
                depth_mm: 1.0,
                follow_surface: false,
            },
            None,
        )
        .mesh;
        check_closed(&mesh, "script");
    }

    #[test]
    fn refining_keeps_area_and_closure_and_shortens_every_edge() {
        let mut flat = text_flat("Sg", "Montserrat", 10.0);
        let area = flat.area();
        flat.refine(0.3);
        assert!((flat.area() - area).abs() < area * 1e-4);
        for &[a, b, c] in &flat.tris {
            for (p, q) in [(a, b), (b, c), (c, a)] {
                let (p, q) = (flat.points[p as usize], flat.points[q as usize]);
                assert!((p[0] - q[0]).hypot(p[1] - q[1]) <= 0.3 + 1e-4);
            }
        }
        let mesh = extrude(
            &flat,
            &Frame::new(Vec3::ZERO, Vec3::Z, Vec3::Y),
            &Relief {
                engrave: true,
                depth_mm: 0.6,
                follow_surface: true,
            },
            None,
        )
        .mesh;
        check_closed(&mesh, "refined");
    }

    /// A cylinder lying along X with its axis at the origin.
    fn cylinder(radius: f32, length: f32, sides: usize) -> Mesh {
        let mut mesh = Mesh::default();
        for i in 0..sides {
            let a = i as f32 / sides as f32 * std::f32::consts::TAU;
            let (s, c) = a.sin_cos();
            mesh.vertices.push([-length * 0.5, radius * c, radius * s]);
            mesh.vertices.push([length * 0.5, radius * c, radius * s]);
        }
        let n = sides as u32;
        for i in 0..n {
            let (a0, a1) = (2 * i, 2 * i + 1);
            let (b0, b1) = (2 * ((i + 1) % n), 2 * ((i + 1) % n) + 1);
            mesh.indices.extend([a0, b0, b1, a0, b1, a1]);
        }
        let l = mesh.vertices.len() as u32;
        mesh.vertices.push([-length * 0.5, 0.0, 0.0]);
        mesh.vertices.push([length * 0.5, 0.0, 0.0]);
        for i in 0..n {
            let (a0, a1) = (2 * i, 2 * i + 1);
            let (b0, b1) = (2 * ((i + 1) % n), 2 * ((i + 1) % n) + 1);
            mesh.indices.extend([l, b0, a0, l + 1, a1, b1]);
        }
        mesh
    }

    #[test]
    fn text_on_a_cylinder_follows_its_curve() {
        let radius = 10.0;
        let can = cylinder(radius, 60.0, 128);
        assert!(can.signed_volume_mm3() > 0.0);
        let bvh = Bvh::build(&can.vertices, &can.indices);
        // On the top of the can, reading along its axis.
        let frame = Frame::new(Vec3::new(0.0, 0.0, radius), Vec3::Z, Vec3::Y);
        let mut flat = text_flat("CURVED", "Montserrat", 6.0);
        flat.refine(0.5);
        for engrave in [false, true] {
            let relief = Relief {
                engrave,
                depth_mm: 0.8,
                follow_surface: true,
            };
            let mesh = extrude(&flat, &frame, &relief, Some(&bvh)).mesh;
            check_closed(&mesh, if engrave { "engraved" } else { "embossed" });
            // Every front point sits a fixed height over the curved surface.
            let n = flat.points.len();
            let front = if engrave { relief.clearance() } else { 0.8 };
            for v in &mesh.vertices[..n] {
                let r = v[1].hypot(v[2]);
                // Heights run along the frame normal, so the radial gap
                // shrinks a little towards the sides of the label.
                let tilt = (v[1] / radius).asin().cos();
                assert!(
                    (r - radius - front).abs() < front * (1.0 - tilt) + 0.02,
                    "front point at radius {r}"
                );
            }
            // And every back point lies inside the can.
            for v in &mesh.vertices[n..] {
                assert!(v[1].hypot(v[2]) < radius - 0.05);
            }
        }
    }

    #[test]
    fn a_flat_label_stays_flat_on_top_and_reaches_down_to_the_surface() {
        let radius = 10.0;
        let can = cylinder(radius, 60.0, 128);
        let bvh = Bvh::build(&can.vertices, &can.indices);
        let frame = Frame::new(Vec3::new(0.0, 0.0, radius), Vec3::Z, Vec3::Y);
        let mut flat = text_flat("WIDE LABEL", "Oswald", 5.0);
        flat.refine(0.5);
        let relief = Relief {
            engrave: false,
            depth_mm: 1.0,
            follow_surface: false,
        };
        let mesh = extrude(&flat, &frame, &relief, Some(&bvh)).mesh;
        check_closed(&mesh, "flat label");
        let n = flat.points.len();
        for v in &mesh.vertices[..n] {
            assert!((v[2] - (radius + 1.0)).abs() < 1e-4);
        }
        for v in &mesh.vertices[n..] {
            assert!(v[1].hypot(v[2]) < radius);
        }
    }

    /// Boxes stuck together into one surface to project onto.
    fn blocks(boxes: &[([f32; 3], [f32; 3])]) -> Bvh {
        let mut mesh = Mesh::default();
        for &(min, max) in boxes {
            mesh.append(&crate::mesh::box_mesh(min, max));
        }
        Bvh::build(&mesh.vertices, &mesh.indices)
    }

    fn raised_on(bvh: &Bvh, origin: Vec3, text: &str) -> (Flat, Extruded) {
        let mut flat = text_flat(text, "Montserrat", 6.0);
        flat.refine(0.4);
        // On the front (-Y) face, reading along +X.
        let frame = Frame::new(origin, Vec3::NEG_Y, Vec3::Z);
        let relief = Relief {
            engrave: false,
            depth_mm: 1.0,
            follow_surface: true,
        };
        let out = extrude(&flat, &frame, &relief, Some(bvh));
        check_closed(&out.mesh, text);
        (flat, out)
    }

    #[test]
    fn letters_past_an_edge_bridge_over_instead_of_dropping_onto_a_wall_behind() {
        // A low step in front of a tall wall ten millimetres back, like a
        // boat's side in front of its cabin. The letters stand up past the
        // top of the step.
        let bvh = blocks(&[
            ([-20.0, 0.0, 0.0], [20.0, 10.0, 5.0]),
            ([-20.0, 10.0, 0.0], [20.0, 14.0, 15.0]),
        ]);
        let (flat, out) = raised_on(&bvh, Vec3::new(0.0, 0.0, 4.0), "HELLO");
        let n = flat.points.len();
        for (i, v) in out.mesh.vertices.iter().enumerate() {
            // Fronts stand a millimetre out, backs sink into the step:
            // nothing reaches back to the wall.
            let (lo, hi) = if i < n { (-1.05, -0.95) } else { (0.0, 1.0) };
            assert!(v[1] > lo && v[1] < hi, "point {i} at {v:?}");
        }
        assert!(out.hanging > 0.1 && out.hanging < 0.6, "{}", out.hanging);
    }

    #[test]
    fn letters_follow_a_small_step_in_the_surface() {
        // The face steps back by 0.6 mm above z = 4.
        let bvh = blocks(&[
            ([-20.0, 0.0, 0.0], [20.0, 10.0, 4.0]),
            ([-20.0, 0.6, 4.0], [20.0, 10.0, 10.0]),
        ]);
        let (flat, out) = raised_on(&bvh, Vec3::new(0.0, 0.0, 3.5), "HELLO");
        let n = flat.points.len();
        for v in &out.mesh.vertices[..n] {
            if v[2] < 3.7 {
                assert!((v[1] + 1.0).abs() < 0.02, "{v:?}");
            } else if v[2] > 4.3 {
                assert!((v[1] + 0.4).abs() < 0.02, "{v:?}");
            }
        }
        assert!(out.hanging < 0.01, "{}", out.hanging);
    }

    #[test]
    fn frames_are_right_handed_and_turn_about_the_normal() {
        let f = Frame::new(Vec3::ZERO, Vec3::X, Vec3::Z);
        assert!((f.right().cross(f.up) - f.normal).length() < 1e-5);
        assert!((f.up - Vec3::Z).length() < 1e-5);
        let turned = f.rotated(90.0);
        assert!((turned.up + f.right()).length() < 1e-5);
        // Up along the normal falls back to another direction.
        let g = Frame::new(Vec3::ZERO, Vec3::Z, Vec3::Z);
        assert!(g.up.dot(g.normal).abs() < 1e-5 && (g.up.length() - 1.0).abs() < 1e-5);
    }

    #[test]
    fn crossing_and_touching_shapes_fill_as_one() {
        let mut b = Path::builder();
        for (x, y) in [(0.0, 0.0), (3.0, 1.0), (1.5, 1.5)] {
            b.begin(point(x, y));
            b.line_to(point(x + 4.0, y));
            b.line_to(point(x + 4.0, y + 4.0));
            b.line_to(point(x, y + 4.0));
            b.end(true);
        }
        // A bow tie that crosses itself.
        b.begin(point(10.0, 0.0));
        b.line_to(point(14.0, 4.0));
        b.line_to(point(14.0, 0.0));
        b.line_to(point(10.0, 4.0));
        b.end(true);
        let flat = Flat::fill(&b.build(), 0.01, FillRule::NonZero).unwrap();
        let mesh = extrude(
            &flat,
            &Frame::new(Vec3::ZERO, Vec3::Z, Vec3::Y),
            &Relief {
                engrave: false,
                depth_mm: 2.0,
                follow_surface: false,
            },
            None,
        )
        .mesh;
        check_closed(&mesh, "overlaps");
    }
}
