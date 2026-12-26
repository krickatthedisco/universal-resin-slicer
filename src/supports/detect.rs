//! Where a model needs support, and which of those places a set of tips
//! already covers.
//!
//! Resin prints hang from the plate, so every part of the model must connect
//! upward-to-downward through cured resin to the plate. Three things break that:
//!
//! * **Islands**: a new piece of the cross-section that touches nothing on the
//!   layer below. On a closed mesh every island starts at a local minimum of
//!   height whose surface faces down (the bottom of a sphere, a fingertip, the
//!   flat underside of a shelf).
//! * **Ridges**: a downward-pointing edge that runs nearly level, like the keel
//!   of a hull. Each layer grows it sideways with nothing under the new part.
//! * **Overhangs**: faces flatter than the overhang angle. They are covered by
//!   spacing tips across the face, densest on the flattest faces and along the
//!   rim of each overhang, where peel forces curl the edge first.
//!
//! Candidates are picked by a Poisson-disk pass in that priority order, so the
//! tips that matter most are placed first and the rest fill around them.

use super::{SupportStyle, needs_support};
use crate::bvh::Bvh;
use crate::mesh::Mesh;
use glam::{Vec2, Vec3};
use std::collections::HashMap;

/// Why a spot needs support, most important first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Reason {
    /// Painted by hand to need support. Placed first.
    Painted,
    Island,
    Ridge,
    Rim,
    Surface,
}

impl Reason {
    pub fn label(self) -> &'static str {
        match self {
            Reason::Painted => "painted area",
            Reason::Island => "island",
            Reason::Ridge => "ridge",
            Reason::Rim => "overhang edge",
            Reason::Surface => "overhang",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Spot {
    pub pos: Vec3,
    /// Outward surface normal.
    pub normal: Vec3,
    pub reason: Reason,
    /// No other tip may sit closer than this.
    pub radius: f32,
}

/// Welded triangle mesh with face adjacency.
#[derive(Clone, Debug, Default)]
pub struct Topology {
    pub verts: Vec<Vec3>,
    pub tris: Vec<[u32; 3]>,
    pub normals: Vec<Vec3>,
    pub areas: Vec<f32>,
    /// Neighbour across edge k (vertices k and k+1), or `u32::MAX`.
    pub adj: Vec<[u32; 3]>,
}

const NONE: u32 = u32::MAX;

impl Topology {
    pub fn build(mesh: &Mesh) -> Self {
        use rayon::prelude::*;

        // Weld on a 0.1 µm grid using parallel sort instead of a SipHash map.
        let q = 1.0e4f32;
        let nv = mesh.vertices.len();
        let mut cells: Vec<([i64; 3], u32)> = mesh
            .vertices
            .par_iter()
            .enumerate()
            .map(|(i, v)| {
                (
                    [
                        (v[0] * q).round() as i64,
                        (v[1] * q).round() as i64,
                        (v[2] * q).round() as i64,
                    ],
                    i as u32,
                )
            })
            .collect();
        cells.par_sort_unstable();
        let mut first = vec![0u32; nv];
        for run in cells.chunk_by(|a, b| a.0 == b.0) {
            let lead = run[0].1;
            for &(_, idx) in run {
                first[idx as usize] = lead;
            }
        }
        drop(cells);
        let mut verts = Vec::new();
        let mut remap = vec![0u32; nv];
        for i in 0..nv {
            let lead = first[i] as usize;
            remap[i] = if lead == i {
                verts.push(Vec3::from_array(mesh.vertices[i]));
                verts.len() as u32 - 1
            } else {
                remap[lead]
            };
        }
        drop(first);

        let tris: Vec<[u32; 3]> = mesh
            .indices
            .par_chunks_exact(3)
            .filter_map(|t| {
                let a = *remap.get(t[0] as usize)?;
                let b = *remap.get(t[1] as usize)?;
                let c = *remap.get(t[2] as usize)?;
                (a != b && b != c && a != c).then_some([a, b, c])
            })
            .collect();
        drop(remap);

        let (normals, areas): (Vec<Vec3>, Vec<f32>) = tris
            .par_iter()
            .map(|t| {
                let a = verts[t[0] as usize];
                let b = verts[t[1] as usize];
                let c = verts[t[2] as usize];
                let n = (b - a).cross(c - a);
                let len = n.length();
                (if len > 1e-12 { n / len } else { Vec3::ZERO }, len * 0.5)
            })
            .unzip();

        // Build and sort half-edges in parallel: runs of length 2 link both
        // faces; runs of length >= 3 are non-manifold and stay unlinked.
        let mut edges: Vec<(u64, u32)> = vec![(0, 0); tris.len() * 3];
        edges
            .par_chunks_exact_mut(3)
            .zip(tris.par_iter().enumerate())
            .for_each(|(out, (f, t))| {
                let base = (f as u32) << 2;
                for k in 0..3 {
                    let u = t[k];
                    let v = t[(k + 1) % 3];
                    let (lo, hi) = if u < v { (u, v) } else { (v, u) };
                    out[k] = (((lo as u64) << 32) | (hi as u64), base | (k as u32));
                }
            });
        edges.par_sort_unstable_by_key(|e| e.0);
        let mut adj = vec![[NONE; 3]; tris.len()];
        for run in edges.chunk_by(|a, b| a.0 == b.0) {
            if run.len() == 2 {
                let f0 = (run[0].1 >> 2) as usize;
                let k0 = (run[0].1 & 3) as usize;
                let f1 = (run[1].1 >> 2) as usize;
                let k1 = (run[1].1 & 3) as usize;
                adj[f0][k0] = f1 as u32;
                adj[f1][k1] = f0 as u32;
            }
        }
        Self {
            verts,
            tris,
            normals,
            areas,
            adj,
        }
    }

    /// Vertex neighbour lists (compressed rows).
    fn vertex_neighbours(&self) -> (Vec<u32>, Vec<u32>) {
        let n = self.verts.len();
        let mut count = vec![0u32; n + 1];
        for t in &self.tris {
            for k in 0..3 {
                count[t[k] as usize] += 2;
            }
        }
        let mut start = vec![0u32; n + 1];
        for i in 0..n {
            start[i + 1] = start[i] + count[i];
        }
        let mut fill = start.clone();
        let mut list = vec![0u32; start[n] as usize];
        for t in &self.tris {
            for k in 0..3 {
                let v = t[k] as usize;
                list[fill[v] as usize] = t[(k + 1) % 3];
                list[fill[v] as usize + 1] = t[(k + 2) % 3];
                fill[v] += 2;
            }
        }
        (start, list)
    }

    fn vertex_normals(&self) -> Vec<Vec3> {
        let mut out = vec![Vec3::ZERO; self.verts.len()];
        for (f, t) in self.tris.iter().enumerate() {
            let w = self.normals[f] * self.areas[f];
            for &v in t {
                out[v as usize] += w;
            }
        }
        for n in &mut out {
            *n = n.normalize_or_zero();
        }
        out
    }
}

/// Tip spacing on a face, from the style spacing: flat ceilings get the full
/// density, faces near the overhang angle about 60 % more room.
pub fn face_spacing(normal: Vec3, style: &SupportStyle) -> f32 {
    let down = (-normal.z).clamp(0.0, 1.0);
    // 1 on a flat ceiling, 0 at the overhang limit.
    let limit = style.overhang_deg.to_radians().sin();
    let t = if limit >= 0.999 {
        1.0
    } else {
        ((down - limit) / (1.0 - limit)).clamp(0.0, 1.0)
    };
    style.spacing_mm * (1.6 - 0.6 * t)
}

/// Every place the model wants a tip, before any thinning. `layer_mm` is
/// the layer height the print will use, which decides where islands start.
pub fn candidates(topo: &Topology, style: &SupportStyle, bed_z: f32, layer_mm: f32) -> Vec<Spot> {
    let style = style.sanitized();
    let spacing = style.spacing_mm;
    let floor = bed_z + 0.05;
    let mut out = Vec::new();
    if topo.tris.is_empty() {
        return out;
    }
    // Pre-thin ridge, rim, and surface candidates onto a fine spatial grid so
    // high-poly models (100K-2M+ triangles) emit spots proportional to surface
    // area rather than triangle count.
    let pre_cell = (spacing * 0.25).clamp(0.18, 0.9);
    let mut pre_seen: std::collections::HashSet<(u8, i32, i32, i32)> =
        std::collections::HashSet::new();
    let mut push_thinned = |dst: &mut Vec<Spot>, s: Spot| {
        let k = (
            s.reason as u8,
            (s.pos.x / pre_cell).floor() as i32,
            (s.pos.y / pre_cell).floor() as i32,
            (s.pos.z / pre_cell).floor() as i32,
        );
        if pre_seen.insert(k) {
            dst.push(s);
        }
    };

    // Islands, the way the slicer finds them.
    out.extend(islands(topo, &style, layer_mm, floor));

    // Ridges: near-level edges with both faces rising away from them.
    let max_rise = style.overhang_deg.to_radians().cos();
    for (f, t) in topo.tris.iter().enumerate() {
        for k in 0..3 {
            let g = topo.adj[f][k];
            if g == NONE || (g as usize) < f {
                continue;
            }
            let u = topo.verts[t[k] as usize];
            let v = topo.verts[t[(k + 1) % 3] as usize];
            let e = v - u;
            let len = e.length();
            if len < 1e-6 || u.z.min(v.z) <= floor {
                continue;
            }
            let dir = e / len;
            if dir.z.abs() > max_rise {
                continue;
            }
            let nf = topo.normals[f];
            let ng = topo.normals[g as usize];
            // The solid hangs above the edge: neither face looks up and
            // together they look down. One face may be a vertical wall (a
            // lip or a blade); the edge is still the lowest line there.
            if nf.z > 0.05 || ng.z > 0.05 || (nf + ng).z > -0.50 {
                continue;
            }
            let rises = |face: usize| -> bool {
                let tri = topo.tris[face];
                let o = tri
                    .iter()
                    .map(|&i| topo.verts[i as usize])
                    .find(|p| {
                        (*p - u).length_squared() > 1e-12 && (*p - v).length_squared() > 1e-12
                    })
                    .unwrap_or(u);
                let w = (o - u) - dir * (o - u).dot(dir);
                let wl = w.length();
                wl > 1e-6 && w.z > 0.08 * wl
            };
            if !(rises(f) && rises(g as usize)) {
                continue;
            }
            let normal = (nf + ng).normalize_or_zero();
            // Dense candidates, thinned to `gap` by the disk pass: the
            // spacing that results sits between `gap` and 1.35 `gap`.
            let gap = spacing * 0.8;
            let mut ridge_buf = Vec::new();
            push_along(&mut ridge_buf, u, v, gap * 0.35, gap, normal, Reason::Ridge);
            for s in ridge_buf {
                push_thinned(&mut out, s);
            }
        }
    }

    // Overhang faces: rims first, then the area.
    let needs: Vec<bool> = topo
        .tris
        .iter()
        .enumerate()
        .map(|(f, t)| {
            let zmin = t
                .iter()
                .map(|&i| topo.verts[i as usize].z)
                .fold(f32::MAX, f32::min);
            topo.areas[f] > 1e-9
                && zmin > floor
                && needs_support(topo.normals[f].to_array(), style.overhang_deg)
        })
        .collect();
    let mut comp = vec![NONE; topo.tris.len()];
    let mut next_comp = 0u32;
    let mut queue = Vec::new();
    let mut held = HeldRims::new(held_reach(&style));
    let mut rims = Vec::new();
    let mut skip_comp: Vec<bool> = Vec::new();
    for f0 in 0..topo.tris.len() {
        if !needs[f0] || comp[f0] != NONE {
            continue;
        }
        comp[f0] = next_comp;
        queue.clear();
        queue.push(f0 as u32);
        rims.clear();
        let mut lowest: Option<(f32, Vec3, Vec3)> = None;
        let mut comp_area = 0.0f32;
        let mut xy_min = Vec2::splat(f32::MAX);
        let mut xy_max = Vec2::splat(f32::MIN);
        let mut has_held = false;
        let mut qi = 0;
        while qi < queue.len() {
            let f = queue[qi] as usize;
            qi += 1;
            comp_area += topo.areas[f];
            let t = topo.tris[f];
            for &i in &t {
                let p = topo.verts[i as usize];
                xy_min = xy_min.min(Vec2::new(p.x, p.y));
                xy_max = xy_max.max(Vec2::new(p.x, p.y));
                if lowest.map(|(z, _, _)| p.z < z).unwrap_or(true) {
                    lowest = Some((p.z, p, topo.normals[f]));
                }
            }
            for k in 0..3 {
                let g = topo.adj[f][k];
                if g != NONE && needs[g as usize] && comp[g as usize] == NONE {
                    comp[g as usize] = next_comp;
                    queue.push(g);
                } else if g == NONE || !needs[g as usize] {
                    // Rim edge of this overhang.
                    let u = topo.verts[t[k] as usize];
                    let v = topo.verts[t[(k + 1) % 3] as usize];
                    if g != NONE && carries_on_below(topo, g as usize, u, v) {
                        held.insert(next_comp, u, v);
                        has_held = true;
                        continue;
                    }
                    let gap = face_spacing(topo.normals[f], &style) * 0.8;
                    push_along(
                        &mut rims,
                        u,
                        v,
                        gap * 0.35,
                        gap,
                        topo.normals[f],
                        Reason::Rim,
                    );
                }
            }
        }
        let xy_span = (xy_max - xy_min).length();
        // Skip shallow sculpted skin wrinkles/pores that are attached to solid wall below:
        // resin bridges small surface relief cleanly without cluttering the surface with tips.
        let micro_texture = has_held && comp_area < 6.0 && xy_span < 4.0;
        skip_comp.push(micro_texture);
        if !micro_texture {
            if let Some((_, p, n)) = lowest {
                rims.push(Spot {
                    pos: p,
                    normal: n,
                    reason: Reason::Rim,
                    radius: spacing * 0.5,
                });
            }
            for s in rims.drain(..).filter(|s| !held.holds(next_comp, s.pos)) {
                push_thinned(&mut out, s);
            }
        }
        next_comp += 1;
    }
    // Area samples: stratified on each face, enough that the disk pass can
    // reach its spacing without holes.
    for (f, t) in topo.tris.iter().enumerate() {
        if !needs[f] || skip_comp[comp[f] as usize] {
            continue;
        }
        let s = face_spacing(topo.normals[f], &style);
        let want = topo.areas[f] / (s * s) * 6.0;
        let a = topo.verts[t[0] as usize];
        let b = topo.verts[t[1] as usize];
        let c = topo.verts[t[2] as usize];
        if want <= 1.0 {
            let pos = (a + b + c) * (1.0 / 3.0);
            let k = (
                Reason::Surface as u8,
                (pos.x / pre_cell).floor() as i32,
                (pos.y / pre_cell).floor() as i32,
                (pos.z / pre_cell).floor() as i32,
            );
            if !pre_seen.contains(&k) && !held.holds(comp[f], pos) {
                pre_seen.insert(k);
                out.push(Spot {
                    pos,
                    normal: topo.normals[f],
                    reason: Reason::Surface,
                    radius: s,
                });
            }
            continue;
        }
        let n = (want.ceil() as usize).clamp(1, 20_000);
        let mut seed = (f as u32).wrapping_mul(2_654_435_761).wrapping_add(12_345);
        for _ in 0..n {
            let mut u = rand01(&mut seed);
            let mut v = rand01(&mut seed);
            if u + v > 1.0 {
                u = 1.0 - u;
                v = 1.0 - v;
            }
            let pos = a + (b - a) * u + (c - a) * v;
            let k = (
                Reason::Surface as u8,
                (pos.x / pre_cell).floor() as i32,
                (pos.y / pre_cell).floor() as i32,
                (pos.z / pre_cell).floor() as i32,
            );
            if !pre_seen.contains(&k) && !held.holds(comp[f], pos) {
                pre_seen.insert(k);
                out.push(Spot {
                    pos,
                    normal: topo.normals[f],
                    reason: Reason::Surface,
                    radius: s,
                });
            }
        }
    }
    out
}

/// The layer height to find islands for when the print's own is not known.
pub const LAYER_MM: f32 = 0.05;

/// An overhang this close above the model is a pocket's roof or a crease,
/// which resin bridges from its sides: it gets no tip of its own.
pub const BRIDGED_BELOW_MM: f32 = 5.0;

/// Where the print starts a piece in mid-air, found the way the slicer finds
/// it. Each layer's outline is cut on the plane through the middle of the
/// layer, and a piece of an outline that nothing on the layer below holds is
/// an island. On a closed surface such a piece begins at its lowest corner,
/// so the corners are swept upward one layer at a time: the corners below a
/// layer's plane join up along the edges between them, and a group that is
/// new on this layer, joined to no corner of an earlier one, begins in
/// mid-air when the solid lies above its lowest corner. When the solid lies
/// under that corner instead, the group is the floor of a pit in an upper
/// surface, held by the solid below it.
///
/// A bump shallower than a layer joins its neighbours on the layer it
/// appears in and prints without a tip; one that hangs lower than that is a
/// piece of its own for a layer or more, however small, and gets one.
/// Thinner layers therefore find more islands.
pub fn islands(topo: &Topology, style: &SupportStyle, layer_mm: f32, floor: f32) -> Vec<Spot> {
    use rayon::prelude::*;
    let n = topo.verts.len();
    let mut out = Vec::new();
    if n == 0 || topo.tris.is_empty() {
        return out;
    }
    let h = if layer_mm.is_finite() {
        layer_mm.clamp(0.005, 1.0)
    } else {
        LAYER_MM
    };
    // Layer k is cut at (k + 0.5) h; a corner at z is first cut on the
    // layer whose plane is the first one above it.
    let layer_of = |z: f32| -> i64 { (z / h + 0.5).floor() as i64 };
    let (start, list) = topo.vertex_neighbours();
    let vnormals = topo.vertex_normals();
    let mut order: Vec<u32> = (0..n as u32)
        .filter(|&v| start[v as usize] != start[v as usize + 1])
        .collect();
    order.par_sort_unstable_by(|&a, &b| {
        topo.verts[a as usize]
            .z
            .total_cmp(&topo.verts[b as usize].z)
            .then(a.cmp(&b))
    });
    const OUT: u32 = u32::MAX;
    // Joined groups of corners: each root keeps the layer the group began
    // on, its lowest corner and the sum of its corners' normals.
    let mut parent = vec![OUT; n];
    let mut born = vec![0i64; n];
    let mut low = vec![0u32; n];
    let mut facing = vec![Vec3::ZERO; n];
    fn root(parent: &mut [u32], mut v: u32) -> u32 {
        while parent[v as usize] != v {
            let up = parent[parent[v as usize] as usize];
            parent[v as usize] = up;
            v = up;
        }
        v
    }
    let radius = (style.contact_mm * 0.5).clamp(0.05, 0.3);
    let mut fresh: Vec<u32> = Vec::new();
    let mut roots: Vec<u32> = Vec::new();
    let mut i = 0;
    while i < order.len() {
        let k = layer_of(topo.verts[order[i] as usize].z);
        fresh.clear();
        while i < order.len() && layer_of(topo.verts[order[i] as usize].z) == k {
            let v = order[i];
            parent[v as usize] = v;
            born[v as usize] = k;
            low[v as usize] = v;
            facing[v as usize] = vnormals[v as usize];
            for &u in &list[start[v as usize] as usize..start[v as usize + 1] as usize] {
                if parent[u as usize] == OUT {
                    continue;
                }
                let (a, b) = (root(&mut parent, u), root(&mut parent, v));
                if a == b {
                    continue;
                }
                // The older group keeps its root, so the rest of its
                // corners stay one step from it.
                let (keep, gone) = if born[a as usize] <= born[b as usize] {
                    (a, b)
                } else {
                    (b, a)
                };
                parent[gone as usize] = keep;
                born[keep as usize] = born[keep as usize].min(born[gone as usize]);
                let (lk, lg) = (low[keep as usize], low[gone as usize]);
                if topo.verts[lg as usize].z < topo.verts[lk as usize].z {
                    low[keep as usize] = lg;
                }
                let joined = facing[gone as usize];
                facing[keep as usize] += joined;
            }
            fresh.push(v);
            i += 1;
        }
        roots.clear();
        for &v in &fresh {
            let r = root(&mut parent, v);
            if born[r as usize] == k {
                roots.push(r);
            }
        }
        roots.sort_unstable();
        roots.dedup();
        for &r in &roots {
            let m = low[r as usize];
            let p = topo.verts[m as usize];
            if p.z <= floor {
                // It rests on the plate.
                continue;
            }
            // The solid lies above the lowest corner when the group, taken
            // together, faces down. A pit's floor faces up.
            let group = facing[r as usize].normalize_or_zero();
            if group.z >= 0.1 {
                continue;
            }
            let corner = vnormals[m as usize];
            let normal = if corner.z < -0.2 {
                corner
            } else {
                // A blade's lower edge or a pin's point: the corner's own
                // normal leans sideways, but the tip comes from below.
                (corner - Vec3::Z).normalize_or(-Vec3::Z)
            };
            out.push(Spot {
                pos: p,
                normal,
                reason: Reason::Island,
                radius,
            });
        }
    }
    out
}

/// How far from a rim that sits on material an overhang needs no tips: half
/// the tip spacing, as a tip would hold, and never under 1.5 mm, which resin
/// bridges whatever the tips (a 3 mm hole prints round without any).
pub fn held_reach(style: &SupportStyle) -> f32 {
    (style.spacing_mm * 0.5).max(1.5)
}

/// Whether the face across a rim edge `u`–`v` carries on below the edge:
/// the wall under a ledge, the sides of a slot or of a level hole. The
/// layers below then reach right up to the rim, and resin bridges from it.
fn carries_on_below(topo: &Topology, g: usize, u: Vec3, v: Vec3) -> bool {
    let low = u.z.min(v.z);
    topo.tris[g].iter().any(|&i| {
        let p = topo.verts[i as usize];
        (p - u).length_squared() > 1e-12 && (p - v).length_squared() > 1e-12 && p.z < low - 1e-3
    })
}

/// Rims of each overhang that sit on material, in a grid of cells. Resin cured against such a rim holds the overhang within
/// `reach` of it the way a tip would, so a slot's roof, the top of a level
/// hole or a short ledge needs no tips of its own.
struct HeldRims {
    reach: f32,
    /// Each cell's rims: the overhang they belong to and their two ends.
    cells: HashMap<Cell, Vec<(u32, Vec3, Vec3)>>,
}

type Cell = (i32, i32, i32);

impl HeldRims {
    fn new(reach: f32) -> Self {
        Self {
            reach: reach.max(0.05),
            cells: HashMap::new(),
        }
    }

    /// Cells are twice the reach: a point within reach of an edge is then
    /// in the cell of, or a cell next to, a point marked along it.
    fn cell(&self, p: Vec3) -> Cell {
        let size = self.reach * 2.0;
        (
            (p.x / size).floor() as i32,
            (p.y / size).floor() as i32,
            (p.z / size).floor() as i32,
        )
    }

    fn insert(&mut self, overhang: u32, u: Vec3, v: Vec3) {
        let pad = Vec3::splat(self.reach);
        let lo = self.cell(u.min(v) - pad);
        let hi = self.cell(u.max(v) + pad);
        // A long edge runs through many cells; mark the ones it passes.
        let steps = ((v - u).length() / self.reach).ceil().max(1.0) as usize;
        let mut marked = std::collections::HashSet::new();
        for i in 0..=steps {
            let c = self.cell(u + (v - u) * (i as f32 / steps as f32));
            for dx in -1..=1 {
                for dy in -1..=1 {
                    for dz in -1..=1 {
                        let k = (c.0 + dx, c.1 + dy, c.2 + dz);
                        if k.0 >= lo.0
                            && k.0 <= hi.0
                            && k.1 >= lo.1
                            && k.1 <= hi.1
                            && k.2 >= lo.2
                            && k.2 <= hi.2
                            && marked.insert(k)
                        {
                            let list = self.cells.entry(k).or_default();
                            // Avoid accumulating thousands of tiny co-located rim edges in one cell.
                            let short = (v - u).length_squared() < (self.reach * 0.25).powi(2);
                            let mid = (u + v) * 0.5;
                            let dup = short
                                && list.iter().rev().take(16).any(|&(o, a, b)| {
                                    o == overhang
                                        && ((a + b) * 0.5 - mid).length_squared()
                                            < (self.reach * 0.12).powi(2)
                                });
                            if !dup && list.len() < 128 {
                                list.push((overhang, u, v));
                            }
                        }
                    }
                }
            }
        }
    }

    /// Whether a held rim of this overhang is within reach of `p`.
    fn holds(&self, overhang: u32, p: Vec3) -> bool {
        let Some(list) = self.cells.get(&self.cell(p)) else {
            return false;
        };
        list.iter().any(|&(o, u, v)| {
            if o != overhang {
                return false;
            }
            let e = v - u;
            let t = ((p - u).dot(e) / e.length_squared().max(1e-12)).clamp(0.0, 1.0);
            (u + e * t - p).length() < self.reach
        })
    }
}

/// Candidates every `step` along `u`–`v`, each asking for `radius` of room.
fn push_along(
    out: &mut Vec<Spot>,
    u: Vec3,
    v: Vec3,
    step: f32,
    radius: f32,
    normal: Vec3,
    reason: Reason,
) {
    let len = (v - u).length();
    if len < 1e-6 {
        return;
    }
    let n = ((len / step.max(0.05)).ceil() as usize).clamp(1, 100_000);
    for i in 0..=n {
        out.push(Spot {
            pos: u + (v - u) * (i as f32 / n as f32),
            normal,
            reason,
            radius,
        });
    }
}

fn rand01(seed: &mut u32) -> f32 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 17;
    *seed ^= *seed << 5;
    (*seed >> 8) as f32 / (1u32 << 24) as f32
}

/// True for a spot on a face that the mesh itself covers: the inside faces
/// where two bodies of one file touch (a post under a beam, a part resting
/// on a base), slots thinner than `gap`, and faces buried inside another
/// body of the same file (the part of an arm inside the torso it passes
/// through, a sword's grip inside a fist). Nothing can be printed there and
/// nothing needs to be.
///
/// Also true for an overhang spot with the model close under it: the roof
/// of a pocket in a lattice or a crease in sculpted skin. Resin bridges such
/// a roof from its sides, and a tip there would stand on the model's own
/// surface as a tiny strut that leaves a scar. Islands are never dropped for
/// that: they start in mid-air and need their tip however short it is.
pub fn is_buried(s: &Spot, bvh: &Bvh, gap: f32) -> bool {
    let n = s.normal.normalize_or_zero();
    if n == Vec3::ZERO {
        return false;
    }
    let island = s.reason == Reason::Island;
    if island {
        // Solid right under the island holds it: the floor of a pit, a part
        // resting on another, or a corner buried inside another body. The
        // tests below would misread an island's own sharp point.
        return bvh.inside_wound(s.pos - Vec3::Z * 0.03);
    }
    if s.reason != Reason::Painted
        && let Some(hit) = bvh.raycast(s.pos - Vec3::Z * 0.02, -Vec3::Z, BRIDGED_BELOW_MM)
        && hit.normal.z > 0.05
    {
        return true;
    }
    // Start just inside, so a face lying exactly on this one is seen.
    let back = 0.01;
    let mut hits = Vec::with_capacity(8);
    bvh.ray_all(s.pos - n * back, n, back + gap, &mut hits);
    if hits.iter().any(|h| h.normal.dot(n) < -0.2) {
        return true;
    }
    // Just outside this face, but inside the solid: buried.
    if bvh.inside_wound(s.pos + n * gap.max(0.05)) {
        return true;
    }
    if s.reason != Reason::Painted {
        // Sculpted surface bump, pore lip, or skin fold on a sloping or vertical wall:
        // solid model sits immediately inward and below it, so it is not a free-hanging overhang.
        if n.z > -0.65 {
            let horiz = Vec3::new(n.x, n.y, 0.0).normalize_or_zero();
            if horiz != Vec3::ZERO && bvh.inside_wound(s.pos - horiz * 1.5 - Vec3::Z * 0.5) {
                return true;
            }
        }
    }
    false
}

pub fn drop_buried(spots: Vec<Spot>, bvh: &Bvh, gap: f32) -> Vec<Spot> {
    use rayon::prelude::*;
    spots
        .into_par_iter()
        .filter(|s| !is_buried(s, bvh, gap))
        .collect()
}

/// Thin `spots` to the ones not already covered by `existing` tips or by
/// each other, most important first. Returns the spots to add.
pub fn select(spots: &[Spot], existing: &[Vec3]) -> Vec<Spot> {
    select_filtered(spots, existing, |_| true)
}

/// Like [`select`], but evaluates `accept(&spot)` lazily only after a spot
/// passes the Poisson-disk clearance check. This avoids running expensive BVH
/// queries on 99% of candidates that would be thinned away anyway.
pub fn select_filtered<F>(spots: &[Spot], existing: &[Vec3], mut accept: F) -> Vec<Spot>
where
    F: FnMut(&Spot) -> bool,
{
    let mut order: Vec<usize> = (0..spots.len()).collect();
    order.sort_by(|&a, &b| {
        spots[a]
            .reason
            .cmp(&spots[b].reason)
            .then(spots[a].pos.z.total_cmp(&spots[b].pos.z))
            .then(a.cmp(&b))
    });
    let max_r = spots.iter().map(|s| s.radius).fold(0.5f32, f32::max);
    let cell = max_r.max(0.5);
    let key = |p: Vec3| -> (i32, i32, i32) {
        (
            (p.x / cell).floor() as i32,
            (p.y / cell).floor() as i32,
            (p.z / cell).floor() as i32,
        )
    };
    let mut grid: HashMap<(i32, i32, i32), Vec<Vec3>> = HashMap::new();
    for &p in existing {
        grid.entry(key(p)).or_default().push(p);
    }
    let mut out = Vec::new();
    for i in order {
        let s = spots[i];
        let (cx, cy, cz) = key(s.pos);
        let r2 = s.radius * s.radius;
        let reach = (s.radius / cell).ceil() as i32;
        let mut clear = true;
        'scan: for dx in -reach..=reach {
            for dy in -reach..=reach {
                for dz in -reach..=reach {
                    if let Some(list) = grid.get(&(cx + dx, cy + dy, cz + dz))
                        && list.iter().any(|p| (*p - s.pos).length_squared() < r2)
                    {
                        clear = false;
                        break 'scan;
                    }
                }
            }
        }
        if clear && accept(&s) {
            grid.entry((cx, cy, cz)).or_default().push(s.pos);
            out.push(s);
        }
    }
    out
}

/// A sharp downward-facing convex edge segment on a model.
#[derive(Clone, Copy, Debug)]
pub struct EdgeSegment {
    pub a: Vec3,
    pub b: Vec3,
    pub normal: Vec3,
}

/// Macro planar patch segmentation + multi-source Voronoi fillet labeling.
/// Large planar facets (polyhedron faces, bases, armor plates) flood outward
/// across narrow fillet/chamfer strips (up to `max_fillet_mm`) so filleted
/// polyhedron edges form a clean Voronoi ridge down their center, while tiny
/// engraved numbers/glyphs inside a single facet inherit the same facet owner
/// on all sides and produce zero spurious edges.
struct FacetMap {
    /// Owning macro facet index for each triangle, or `NONE` if outside reach.
    owner: Vec<u32>,
    /// Area-weighted unit normal per patch.
    normals: Vec<Vec3>,
    /// Area-weighted centroid per patch.
    centers: Vec<Vec3>,
    /// Number of qualifying macro facets found.
    macro_count: usize,
}

fn build_facet_map(topo: &Topology, max_fillet_mm: f32) -> FacetMap {
    use std::cmp::Ordering;
    use std::collections::BinaryHeap;

    #[derive(Clone, Copy)]
    struct State {
        dist: f32,
        tri: u32,
        owner: u32,
    }
    impl PartialEq for State {
        fn eq(&self, other: &Self) -> bool {
            self.dist == other.dist && self.tri == other.tri
        }
    }
    impl Eq for State {}
    impl PartialOrd for State {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }
    impl Ord for State {
        fn cmp(&self, other: &Self) -> Ordering {
            other
                .dist
                .partial_cmp(&self.dist)
                .unwrap_or(Ordering::Equal)
                .then_with(|| self.tri.cmp(&other.tri))
        }
    }

    let n_tris = topo.tris.len();
    let mut tri_area = vec![0.0f32; n_tris];
    let mut tri_center = vec![Vec3::ZERO; n_tris];
    let mut total_area = 0.0f32;
    for (f, t) in topo.tris.iter().enumerate() {
        let a = topo.verts[t[0] as usize];
        let b = topo.verts[t[1] as usize];
        let c = topo.verts[t[2] as usize];
        let area = 0.5 * (b - a).cross(c - a).length();
        tri_area[f] = area;
        tri_center[f] = (a + b + c) / 3.0;
        total_area += area;
    }

    // Flood-fill nearly coplanar adjacent triangles into planar patches.
    let cos_flat = 3.0f32.to_radians().cos();
    let max_plane_err = 0.03f32;
    let mut patch_of = vec![NONE; n_tris];
    let mut patch_area = Vec::new();
    let mut patch_normal = Vec::new();
    let mut patch_center = Vec::new();
    let mut stack = Vec::new();

    for seed in 0..n_tris {
        if patch_of[seed] != NONE || topo.normals[seed].length_squared() < 0.5 {
            continue;
        }
        let pid = patch_area.len() as u32;
        let n_seed = topo.normals[seed];
        let p_seed = tri_center[seed];
        patch_of[seed] = pid;
        stack.push(seed);
        let mut area_sum = 0.0f32;
        let mut norm_sum = Vec3::ZERO;
        let mut center_sum = Vec3::ZERO;

        while let Some(f) = stack.pop() {
            let a = tri_area[f];
            area_sum += a;
            norm_sum += topo.normals[f] * a;
            center_sum += tri_center[f] * a;
            for &g in &topo.adj[f] {
                if g == NONE || patch_of[g as usize] != NONE {
                    continue;
                }
                let ng = topo.normals[g as usize];
                if ng.length_squared() < 0.5 || ng.dot(n_seed) < cos_flat {
                    continue;
                }
                let tg = topo.tris[g as usize];
                let coplanar = tg.iter().all(|&vi| {
                    (topo.verts[vi as usize] - p_seed).dot(n_seed).abs() <= max_plane_err
                });
                if coplanar {
                    patch_of[g as usize] = pid;
                    stack.push(g as usize);
                }
            }
        }
        patch_area.push(area_sum);
        patch_normal.push(norm_sum.normalize_or_zero());
        patch_center.push(if area_sum > 1e-6 {
            center_sum / area_sum
        } else {
            p_seed
        });
    }

    // Globally merge disconnected coplanar patches that belong to the same
    // geometric face (e.g. a die face split into multiple islands by engraved
    // numbers like 10, 4, or corner numerals on a D4).
    let n_patches = patch_area.len();
    let cos_merge = 4.0f32.to_radians().cos();
    let max_coplanar_dist = 0.08f32;
    let mut order: Vec<usize> = (0..n_patches).collect();
    order.sort_by(|&a, &b| patch_area[b].total_cmp(&patch_area[a]));
    let mut remap = vec![NONE; n_patches];
    let mut merged_area: Vec<f32> = Vec::new();
    let mut merged_normal: Vec<Vec3> = Vec::new();
    let mut merged_center: Vec<Vec3> = Vec::new();
    for p in order {
        let a = patch_area[p];
        let n = patch_normal[p];
        let c = patch_center[p];
        if a < 1e-4 || n.length_squared() < 0.5 {
            continue;
        }
        let mut found = None;
        for m in 0..merged_area.len() {
            let mn = merged_normal[m];
            if mn.dot(n) >= cos_merge && (c - merged_center[m]).dot(mn).abs() <= max_coplanar_dist {
                found = Some(m);
                break;
            }
        }
        if let Some(m) = found {
            let tot = merged_area[m] + a;
            merged_center[m] = (merged_center[m] * merged_area[m] + c * a) / tot;
            merged_normal[m] = (merged_normal[m] * merged_area[m] + n * a).normalize_or_zero();
            merged_area[m] = tot;
            remap[p] = m as u32;
        } else {
            let m = merged_area.len() as u32;
            merged_area.push(a);
            merged_normal.push(n);
            merged_center.push(c);
            remap[p] = m;
        }
    }
    for po in &mut patch_of {
        if *po != NONE {
            *po = remap[*po as usize];
        }
    }
    let patch_area = merged_area;
    let patch_normal = merged_normal;
    let patch_center = merged_center;

    // Measure each merged patch's true 2D bounding extent (major axis vs.
    // perpendicular minor width) in its own plane, so long skinny faceted
    // bevel/fillet strips (e.g. 0.6 mm x 18 mm) are excluded while triangular
    // faces with engraved number cutouts (like D20 faces) stay intact.
    let n_merged = patch_area.len();
    let mut far_dir = vec![Vec3::ZERO; n_merged];
    let mut far_d2 = vec![0.0f32; n_merged];
    for f in 0..n_tris {
        let p = patch_of[f];
        if p == NONE {
            continue;
        }
        let pi = p as usize;
        let c = patch_center[pi];
        let n = patch_normal[pi];
        let t = topo.tris[f];
        for &vi in &t {
            let d = topo.verts[vi as usize] - c;
            let proj = d - n * d.dot(n);
            let d2 = proj.length_squared();
            if d2 > far_d2[pi] {
                far_d2[pi] = d2;
                far_dir[pi] = proj;
            }
        }
    }
    let mut u_min = vec![f32::MAX; n_merged];
    let mut u_max = vec![f32::MIN; n_merged];
    let mut v_min = vec![f32::MAX; n_merged];
    let mut v_max = vec![f32::MIN; n_merged];
    let u_axes: Vec<Vec3> = (0..n_merged)
        .map(|pi| far_dir[pi].normalize_or_zero())
        .collect();
    let v_axes: Vec<Vec3> = (0..n_merged)
        .map(|pi| patch_normal[pi].cross(u_axes[pi]).normalize_or_zero())
        .collect();
    for f in 0..n_tris {
        let p = patch_of[f];
        if p == NONE {
            continue;
        }
        let pi = p as usize;
        let c = patch_center[pi];
        let ua = u_axes[pi];
        let va = v_axes[pi];
        if ua.length_squared() < 0.5 || va.length_squared() < 0.5 {
            continue;
        }
        for &vi in &topo.tris[f] {
            let d = topo.verts[vi as usize] - c;
            let u = d.dot(ua);
            let v = d.dot(va);
            u_min[pi] = u_min[pi].min(u);
            u_max[pi] = u_max[pi].max(u);
            v_min[pi] = v_min[pi].min(v);
            v_max[pi] = v_max[pi].max(v);
        }
    }

    // Macro facets are substantial planar regions (polyhedron faces, bases, walls),
    // excluding recessed engraved number floors (parallel to and behind a larger
    // outer face) and narrow bevel/fillet strips.
    let min_facet_area = (total_area * 0.008).clamp(3.0, 18.0);
    let cos_parallel = 12.0f32.to_radians().cos();
    let mut is_macro = vec![false; n_merged];
    let mut macro_count = 0usize;
    for (p, &a) in patch_area.iter().enumerate() {
        if a < min_facet_area || patch_normal[p].length_squared() < 0.5 {
            continue;
        }
        let span_u = (u_max[p] - u_min[p]).max(1e-3);
        let span_v = (v_max[p] - v_min[p]).max(1e-3);
        let (major, minor) = if span_u >= span_v {
            (span_u, span_v)
        } else {
            (span_v, span_u)
        };
        if minor < 1.8 && major / minor > 4.5 {
            continue;
        }
        let n = patch_normal[p];
        let c = patch_center[p];
        let recessed_pocket = patch_area.iter().enumerate().any(|(q, &aq)| {
            q != p
                && aq > a * 1.15
                && patch_normal[q].dot(n) >= cos_parallel
                && (c - patch_center[q]).dot(patch_normal[q]) < -0.20
        });
        if !recessed_pocket {
            is_macro[p] = true;
            macro_count += 1;
        }
    }

    // Also promote compact outer convex corner facets (truncation or chamfer
    // triangles/polygons sitting between 3+ macro facets) so Voronoi flooding
    // does not absorb them into adjacent faces and distort or break corner fins.
    if macro_count >= 3 {
        let mut patch_tris: Vec<Vec<usize>> = vec![Vec::new(); n_merged];
        for (f, &p) in patch_of.iter().enumerate() {
            if p != NONE {
                patch_tris[p as usize].push(f);
            }
        }
        let primary_macro = is_macro.clone();
        let mut visited = vec![0u32; n_tris];
        let mut stamp = 0u32;
        for p in 0..n_merged {
            if primary_macro[p] || patch_area[p] < 0.8 || patch_normal[p].length_squared() < 0.5 {
                continue;
            }
            let span_u = (u_max[p] - u_min[p]).max(1e-3);
            let span_v = (v_max[p] - v_min[p]).max(1e-3);
            let (major, minor) = if span_u >= span_v {
                (span_u, span_v)
            } else {
                (span_v, span_u)
            };
            if minor < 0.8 || major / minor > 3.0 {
                continue;
            }
            let n = patch_normal[p];
            let c = patch_center[p];
            let recessed_pocket = patch_area.iter().enumerate().any(|(q, &aq)| {
                q != p
                    && aq > patch_area[p] * 1.15
                    && patch_normal[q].dot(n) >= cos_parallel
                    && (c - patch_center[q]).dot(patch_normal[q]) < -0.20
            });
            if recessed_pocket {
                continue;
            }
            // Walk up to 1.5 mm through non-macro triangles to find neighboring
            // primary macro facets (handles both sharp and filleted corners).
            stamp += 1;
            let mut queue: std::collections::VecDeque<(usize, f32)> =
                std::collections::VecDeque::new();
            for &f in &patch_tris[p] {
                visited[f] = stamp;
                queue.push_back((f, 0.0));
            }
            let mut adj_macros: Vec<usize> = Vec::new();
            while let Some((f, d)) = queue.pop_front() {
                for k in 0..3 {
                    let g = topo.adj[f][k];
                    if g == NONE {
                        continue;
                    }
                    let gi = g as usize;
                    if visited[gi] == stamp {
                        continue;
                    }
                    let qp = patch_of[gi];
                    if qp != NONE && primary_macro[qp as usize] {
                        let qi = qp as usize;
                        if !adj_macros.contains(&qi) {
                            adj_macros.push(qi);
                        }
                        continue;
                    }
                    let step = if d == 0.0 {
                        let tf = topo.tris[f];
                        let u = topo.verts[tf[k] as usize];
                        let v = topo.verts[tf[(k + 1) % 3] as usize];
                        ((u + v) * 0.5).distance(tri_center[gi])
                    } else {
                        tri_center[f].distance(tri_center[gi])
                    };
                    if d + step <= 1.5 {
                        visited[gi] = stamp;
                        queue.push_back((gi, d + step));
                    }
                }
            }
            if adj_macros.len() < 3 {
                continue;
            }
            let all_convex = adj_macros.iter().all(|&q| {
                (patch_center[q] - c).dot(n) < -0.10
                    && (c - patch_center[q]).dot(patch_normal[q]) < -0.10
            });
            if all_convex {
                is_macro[p] = true;
                macro_count += 1;
            }
        }
    }

    let mut owner = vec![NONE; n_tris];
    if macro_count >= 2 {
        let mut dist = vec![f32::MAX; n_tris];
        let mut heap = BinaryHeap::new();
        for f in 0..n_tris {
            let p = patch_of[f];
            if p != NONE && is_macro[p as usize] {
                owner[f] = p;
                dist[f] = 0.0;
                heap.push(State {
                    dist: 0.0,
                    tri: f as u32,
                    owner: p,
                });
            }
        }
        while let Some(State {
            dist: d,
            tri: f,
            owner: o,
        }) = heap.pop()
        {
            if d > dist[f as usize] + 1e-6 {
                continue;
            }
            let tf = topo.tris[f as usize];
            for k in 0..3 {
                let g = topo.adj[f as usize][k];
                if g == NONE {
                    continue;
                }
                let gi = g as usize;
                // When stepping off a large planar macro face into a fillet, measure
                // from the shared edge midpoint rather than the macro triangle's
                // centroid (which can be 5-10 mm away on coarse flat die faces).
                let step = if d == 0.0 {
                    let u = topo.verts[tf[k] as usize];
                    let v = topo.verts[tf[(k + 1) % 3] as usize];
                    ((u + v) * 0.5).distance(tri_center[gi])
                } else {
                    tri_center[f as usize].distance(tri_center[gi])
                };
                let nd = d + step;
                if nd <= max_fillet_mm && nd + 1e-6 < dist[gi] {
                    dist[gi] = nd;
                    owner[gi] = o;
                    heap.push(State {
                        dist: nd,
                        tri: g,
                        owner: o,
                    });
                }
            }
        }
    }

    FacetMap {
        owner,
        normals: patch_normal,
        centers: patch_center,
        macro_count,
    }
}

/// Extract sharp or filleted downward-facing convex macro-facet edge segments
/// suitable for continuous thin-fin edge supports (like D&D dice fin walls).
/// Ignores engraved numbers, text, and fine surface detail recessed into faces.
pub fn sharp_edge_segments(
    topo: &Topology,
    style: &SupportStyle,
    bed_z: f32,
    min_angle_deg: f32,
) -> Vec<EdgeSegment> {
    let style = style.sanitized();
    let max_dot = min_angle_deg.clamp(15.0, 120.0).to_radians().cos();
    let floor = bed_z + 0.05;
    let mut out = Vec::new();
    if topo.tris.is_empty() {
        return out;
    }

    let facets = build_facet_map(topo, 6.0);
    let use_macros = facets.macro_count >= 2;

    struct PairAccum {
        na: Vec3,
        nb: Vec3,
        normal: Vec3,
        total_len: f32,
        weighted_sum: Vec3,
        pts: Vec<Vec3>,
        raw_segs: Vec<EdgeSegment>,
    }
    let mut pair_edges: HashMap<(u32, u32), PairAccum> = HashMap::new();

    for (f, t) in topo.tris.iter().enumerate() {
        for k in 0..3 {
            let g = topo.adj[f][k];
            if g == NONE || (g as usize) < f {
                continue;
            }
            let u = topo.verts[t[k] as usize];
            let v = topo.verts[t[(k + 1) % 3] as usize];
            let delta = v - u;
            let len = delta.length();
            if len < 0.04 || u.z.min(v.z) <= floor {
                continue;
            }

            let (na, nb, pair_key) = if use_macros {
                let oa = facets.owner[f];
                let ob = facets.owner[g as usize];
                if oa == NONE || ob == NONE || oa == ob {
                    continue;
                }
                let na = facets.normals[oa as usize];
                let nb = facets.normals[ob as usize];
                if na.dot(nb) > max_dot {
                    continue;
                }
                // Macro convexity check: both macro facet centroids lie behind the
                // opposing facet plane (excludes concave grooves and slots).
                let mid = (u + v) * 0.5;
                let ca = facets.centers[oa as usize];
                let cb = facets.centers[ob as usize];
                if (ca - mid).dot(nb) >= -0.05 || (cb - mid).dot(na) >= -0.05 {
                    continue;
                }
                (na, nb, Some((oa.min(ob), oa.max(ob))))
            } else {
                if (delta.z / len).abs() > 0.92 {
                    continue;
                }
                let nf = topo.normals[f];
                let ng = topo.normals[g as usize];
                if nf.length_squared() < 0.5 || ng.length_squared() < 0.5 {
                    continue;
                }
                if nf.dot(ng) > max_dot {
                    continue;
                }
                let opp = topo.verts[t[(k + 2) % 3] as usize];
                if (opp - u).dot(ng) >= -1e-4 {
                    continue;
                }
                (nf, ng, None)
            };

            let down_a = needs_support(na.to_array(), style.overhang_deg);
            let down_b = needs_support(nb.to_array(), style.overhang_deg);
            let both_downish = na.z <= 0.30 && nb.z <= 0.30 && (na + nb).z < -0.10;
            if !((down_a || down_b) && na.z <= 0.80 && nb.z <= 0.80) && !both_downish {
                continue;
            }
            let mut normal = (na + nb).normalize_or_zero();
            if normal.length_squared() < 0.25 || normal.z > -0.1 {
                normal = Vec3::new(normal.x, normal.y, normal.z.min(-0.35)).normalize_or_zero();
            }

            if let Some(key) = pair_key {
                let mid = (u + v) * 0.5;
                let entry = pair_edges.entry(key).or_insert_with(|| PairAccum {
                    na,
                    nb,
                    normal,
                    total_len: 0.0,
                    weighted_sum: Vec3::ZERO,
                    pts: Vec::new(),
                    raw_segs: Vec::new(),
                });
                entry.total_len += len;
                entry.weighted_sum += mid * len;
                entry.pts.push(u);
                entry.pts.push(v);
                if (delta.z / len).abs() <= 0.94 {
                    entry.raw_segs.push(EdgeSegment { a: u, b: v, normal });
                }
            } else {
                out.push(EdgeSegment { a: u, b: v, normal });
            }
        }
    }

    if use_macros {
        let mut keys: Vec<(u32, u32)> = pair_edges.keys().copied().collect();
        keys.sort_unstable();
        for key in keys {
            let acc = &pair_edges[&key];
            if acc.total_len < 0.5 || acc.pts.len() < 2 {
                continue;
            }
            let cross = acc.na.cross(acc.nb);
            if cross.length() > 0.15 {
                // Two non-parallel planar macro facets meet along one straight
                // polyhedron edge: fit a single clean, unbroken straight line
                // along the Voronoi fillet crest to eliminate triangulation zig-zag.
                let dir = cross.normalize();
                if dir.z.abs() > 0.94 {
                    continue;
                }
                let mut mean = acc.weighted_sum / acc.total_len.max(1e-6);
                // Keep the reconstructed line on the outer crest of rounded fillets
                // by aligning its outward component to the 80th percentile of ridge
                // points along the outward bisector (preventing rounded corners from
                // pulling the line inward into the die).
                let out_n = (acc.na + acc.nb).normalize_or_zero();
                if out_n.length_squared() > 0.25 {
                    let mut proj: Vec<f32> =
                        acc.pts.iter().map(|&p| (p - mean).dot(out_n)).collect();
                    proj.sort_by(|a, b| a.total_cmp(b));
                    let p80 = proj[(proj.len() * 4 / 5).min(proj.len() - 1)];
                    if p80 > 0.0 {
                        mean += out_n * p80;
                    }
                }
                let mut t_min = f32::MAX;
                let mut t_max = f32::MIN;
                for &p in &acc.pts {
                    let t = (p - mean).dot(dir);
                    t_min = t_min.min(t);
                    t_max = t_max.max(t);
                }
                if t_max - t_min >= 0.45 {
                    let a = mean + dir * t_min;
                    let b = mean + dir * t_max;
                    if a.z.min(b.z) > floor {
                        out.push(EdgeSegment {
                            a,
                            b,
                            normal: acc.normal,
                        });
                    }
                }
            } else {
                out.extend_from_slice(&acc.raw_segs);
            }
        }
    }
    out
}

/// Dense continuous support spots along sharp or filleted downward-facing
/// macro convex edges (polyhedra, dice, armor plates, bases, blades).
pub fn sharp_edge_candidates(
    topo: &Topology,
    style: &SupportStyle,
    bed_z: f32,
    spacing_mm: f32,
    min_angle_deg: f32,
) -> Vec<Spot> {
    let spacing = spacing_mm.clamp(0.35, 5.0);
    let floor = bed_z + 0.05;
    let segs = sharp_edge_segments(topo, style, bed_z, min_angle_deg);
    let radius = (spacing * 0.85).max(0.3);
    let mut out = Vec::new();
    for seg in segs {
        let len = (seg.b - seg.a).length();
        let steps = (len / spacing).ceil().max(1.0) as usize;
        for i in 0..=steps {
            let pos = seg.a.lerp(seg.b, i as f32 / steps as f32);
            if pos.z <= floor {
                continue;
            }
            out.push(Spot {
                pos,
                normal: seg.normal,
                reason: Reason::Ridge,
                radius,
            });
        }
    }
    out
}

/// Quantize a 3D vertex coordinate to 0.01 mm for polyline chaining.
fn quantize_v3(p: Vec3) -> [i32; 3] {
    [
        (p.x * 100.0).round() as i32,
        (p.y * 100.0).round() as i32,
        (p.z * 100.0).round() as i32,
    ]
}

/// Chain individual sharp edge segments into continuous polylines (and closed loops)
/// along with each vertex's outward edge normal, so curved rims and multi-segment
/// corners extrude as one smooth mitered fin.
fn chain_edge_segments(segs: &[EdgeSegment]) -> Vec<(Vec<(Vec3, Vec3)>, bool)> {
    if segs.is_empty() {
        return Vec::new();
    }
    let mut adj: HashMap<[i32; 3], Vec<usize>> = HashMap::new();
    for (idx, s) in segs.iter().enumerate() {
        adj.entry(quantize_v3(s.a)).or_default().push(idx);
        adj.entry(quantize_v3(s.b)).or_default().push(idx);
    }
    let mut used = vec![false; segs.len()];
    let mut chains: Vec<(Vec<(Vec3, Vec3)>, bool)> = Vec::new();

    for start in 0..segs.len() {
        if used[start] {
            continue;
        }
        used[start] = true;
        let mut pts = vec![
            (segs[start].a, segs[start].normal),
            (segs[start].b, segs[start].normal),
        ];

        // Extend forward from the tail.
        loop {
            let tail = pts.last().unwrap().0;
            let key = quantize_v3(tail);
            let prev = pts[pts.len() - 2].0;
            let dir_prev = (tail - prev).normalize_or_zero();
            let mut best: Option<(usize, Vec3, Vec3, f32)> = None;
            if let Some(cands) = adj.get(&key) {
                for &ci in cands {
                    if used[ci] {
                        continue;
                    }
                    let next = if quantize_v3(segs[ci].a) == key {
                        segs[ci].b
                    } else {
                        segs[ci].a
                    };
                    let d = (next - tail).normalize_or_zero();
                    let align = dir_prev.dot(d);
                    if best.is_none_or(|b| align > b.3) {
                        best = Some((ci, next, segs[ci].normal, align));
                    }
                }
            }
            if let Some((ci, next, nrm, _)) = best {
                used[ci] = true;
                pts.push((next, nrm));
            } else {
                break;
            }
        }

        // Extend backward from the head.
        pts.reverse();
        loop {
            let tail = pts.last().unwrap().0;
            let key = quantize_v3(tail);
            let prev = pts[pts.len() - 2].0;
            let dir_prev = (tail - prev).normalize_or_zero();
            let mut best: Option<(usize, Vec3, Vec3, f32)> = None;
            if let Some(cands) = adj.get(&key) {
                for &ci in cands {
                    if used[ci] {
                        continue;
                    }
                    let next = if quantize_v3(segs[ci].a) == key {
                        segs[ci].b
                    } else {
                        segs[ci].a
                    };
                    let d = (next - tail).normalize_or_zero();
                    let align = dir_prev.dot(d);
                    if best.is_none_or(|b| align > b.3) {
                        best = Some((ci, next, segs[ci].normal, align));
                    }
                }
            }
            if let Some((ci, next, nrm, _)) = best {
                used[ci] = true;
                pts.push((next, nrm));
            } else {
                break;
            }
        }
        pts.reverse();

        let closed = pts.len() >= 4 && quantize_v3(pts[0].0) == quantize_v3(pts.last().unwrap().0);
        if closed {
            pts.pop();
        }
        chains.push((pts, closed));
    }
    chains
}

/// Append a closed, outward-wound tapered fin prism spanning `a` to `b`
/// with per-end horizontal offset vectors `wa` and `wb` across stacked Z-profile
/// tiers `(z_a, z_b, half_width)` ordered from bottom to top.
fn push_fin_prism(
    mesh: &mut Mesh,
    a_xy: Vec2,
    b_xy: Vec2,
    wa: Vec2,
    wb: Vec2,
    tiers: &[(f32, f32, f32)],
) {
    let n = tiers.len();
    if n < 2 {
        return;
    }
    // Closed cross-section loop: right side bottom->top, then left side top->bottom.
    let m = 2 * n;
    let base = mesh.vertices.len() as u32;
    let mut ring_a = Vec::with_capacity(m);
    let mut ring_b = Vec::with_capacity(m);
    for &(za, zb, hw) in tiers {
        let oa = a_xy + wa * hw;
        let ob = b_xy + wb * hw;
        ring_a.push([oa.x, oa.y, za]);
        ring_b.push([ob.x, ob.y, zb]);
    }
    for &(za, zb, hw) in tiers.iter().rev() {
        let oa = a_xy - wa * hw;
        let ob = b_xy - wb * hw;
        ring_a.push([oa.x, oa.y, za]);
        ring_b.push([ob.x, ob.y, zb]);
    }
    mesh.vertices.extend_from_slice(&ring_a);
    mesh.vertices.extend_from_slice(&ring_b);

    let m32 = m as u32;
    let mut tris: Vec<[u32; 3]> = Vec::with_capacity(m * 2 + (m - 2) * 2);
    for i in 0..m32 {
        let j = (i + 1) % m32;
        let a0 = base + i;
        let a1 = base + j;
        let b0 = base + m32 + i;
        let b1 = base + m32 + j;
        tris.push([a0, b0, b1]);
        tris.push([a0, b1, a1]);
    }
    for k in 0..(n - 1) as u32 {
        let r0 = k;
        let r1 = k + 1;
        let l0 = m32 - 1 - k;
        let l1 = m32 - 2 - k;
        tris.push([base + r0, base + r1, base + l1]);
        tris.push([base + r0, base + l1, base + l0]);
        tris.push([base + m32 + r0, base + m32 + l1, base + m32 + r1]);
        tris.push([base + m32 + r0, base + m32 + l0, base + m32 + l1]);
    }
    let mut vol = 0.0f32;
    for &[i0, i1, i2] in &tris {
        let p0 = Vec3::from_array(mesh.vertices[i0 as usize]);
        let p1 = Vec3::from_array(mesh.vertices[i1 as usize]);
        let p2 = Vec3::from_array(mesh.vertices[i2 as usize]);
        vol += p0.dot(p1.cross(p2));
    }
    if vol < 0.0 {
        for tri in &mut tris {
            tri.swap(1, 2);
        }
    }
    for tri in tris {
        mesh.indices.extend_from_slice(&tri);
    }
}

/// Raycast straight down from `p` to find where a fin attaches cleanly to the
/// lowest skin of a sharp or rounded fillet and where it lands below.
/// Returns `Some((z_top, z_bot, on_bed))` or `None` if blocked by lower geometry.
pub(super) fn fin_clearance_at(
    p: Vec3,
    bvh: &Bvh,
    platform_only: bool,
    bed_z: f32,
) -> Option<(f32, f32, bool)> {
    let mut z_top = p.z;
    let mut probe_z = p.z - 0.08;
    for _ in 0..8 {
        let rem = probe_z - bed_z;
        if rem <= 0.05 {
            break;
        }
        let probe = Vec3::new(p.x, p.y, probe_z);
        if let Some(hit) = bvh.raycast(probe, -Vec3::Z, rem) {
            let hit_z = hit.point.z;
            let drop = p.z - hit_z;
            let is_fillet_exit =
                (hit.normal.z <= 0.05 && drop <= 1.0) || (hit.normal.z <= 0.18 && drop <= 0.5);
            if is_fillet_exit {
                z_top = hit_z;
                probe_z = hit_z - 0.08;
                continue;
            }
            if platform_only {
                return None;
            }
            if z_top - hit_z < 0.65 {
                return None;
            }
            return Some((z_top, (hit_z - 0.12).max(bed_z), false));
        } else {
            break;
        }
    }
    if z_top - bed_z < 0.35 {
        return None;
    }
    Some((z_top, bed_z, true))
}

fn fin_clearance(
    p: Vec3,
    out_n: Vec3,
    bvh: &Bvh,
    platform_only: bool,
    bed_z: f32,
) -> Option<(f32, f32, bool)> {
    if let Some(res) = fin_clearance_at(p, bvh, platform_only, bed_z) {
        return Some(res);
    }
    // On rounded dice fillets (D4, D6, D10), the reconstructed crest can graze
    // the fillet's side curve or an adjacent recessed glyph wall. Probe 0.5 mm
    // outward along the convex edge bisector; if open air exists immediately
    // outside the fillet down to the bed, allow the fin at p.z.
    let out_xy = Vec3::new(out_n.x, out_n.y, 0.0).normalize_or_zero();
    if out_xy.length_squared() > 0.25 {
        for offset in [0.4_f32, 0.9, 1.5] {
            let p_out = p + out_xy * offset;
            if let Some((_, z_bot, on_bed)) = fin_clearance_at(p_out, bvh, platform_only, bed_z)
                && p.z - z_bot >= 0.35
            {
                return Some((p.z, z_bot, on_bed));
            }
        }
    }
    None
}

/// Compute clamped 2D miter offset vector between two consecutive unit normals.
fn miter_2d(n0: Vec2, n1: Vec2) -> Vec2 {
    let sum = n0 + n1;
    let len_sq = sum.length_squared();
    if len_sq < 1e-4 {
        return n0;
    }
    let dir = sum / len_sq.sqrt();
    let cos_half = dir.dot(n0).max(0.55); // clamp miter length to <= 1.82x
    dir / cos_half
}

/// Weld nearby edge endpoints (rounded polyhedron corners) to one shared 3D
/// corner vertex snapped onto the mesh surface, and trim overshooting open tips
/// back onto the mesh skin so fins meet crisply with zero gaps or sticking ears.
fn weld_and_trim_edge_segments(segs: &mut Vec<EdgeSegment>, bvh: &Bvh) {
    let n = segs.len();
    if n == 0 {
        return;
    }
    let m = n * 2;
    let mut pts: Vec<Vec3> = Vec::with_capacity(m);
    for s in segs.iter() {
        pts.push(s.a);
        pts.push(s.b);
    }
    // Union-find clustering of endpoints within 1.6 mm.
    let weld_r2 = 1.6_f32 * 1.6_f32;
    let mut parent: Vec<usize> = (0..m).collect();
    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }
    for i in 0..m {
        for j in (i + 1)..m {
            if i / 2 == j / 2 {
                continue;
            }
            if pts[i].distance_squared(pts[j]) <= weld_r2 {
                let ri = find(&mut parent, i);
                let rj = find(&mut parent, j);
                if ri != rj {
                    parent[rj] = ri;
                }
            }
        }
    }
    let mut clusters: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..m {
        let r = find(&mut parent, i);
        clusters.entry(r).or_default().push(i);
    }
    for members in clusters.values() {
        let mut avg = Vec3::ZERO;
        for &idx in members {
            avg += pts[idx];
        }
        avg /= members.len() as f32;
        // Snap corners and open tips onto the actual mesh surface so no fin
        // sticks out past a rounded corner into empty air.
        let snapped = if let Some((dist, cp, _, _)) = bvh.closest_point(avg, 3.0) {
            if dist > 0.12 { cp } else { avg }
        } else {
            avg
        };
        for &idx in members {
            pts[idx] = snapped;
        }
    }
    let mut kept = Vec::with_capacity(n);
    for (i, s) in segs.iter().enumerate() {
        let a = pts[2 * i];
        let b = pts[2 * i + 1];
        if a.distance(b) >= 0.4 {
            kept.push(EdgeSegment {
                a,
                b,
                normal: s.normal,
            });
        }
    }
    *segs = kept;
}

/// Carry macro-facet edge fins across small corner truncation or rounding
/// facets where adjacent edges stop short of the corner weld radius.
/// Only bridges open endpoints across a real downward/side-facing surface
/// facet, choosing a straight chord along the facet's lower boundary or a
/// surface-following midpoint path, whichever stays clear of the model.
fn bridge_corner_facet_gaps(
    segs: &mut Vec<EdgeSegment>,
    bvh: &Bvh,
    platform_only: bool,
    bed_z: f32,
) {
    use std::collections::HashSet;

    if segs.len() < 2 {
        return;
    }

    const MIN_BRIDGE_MM: f32 = 0.35;
    const MAX_BRIDGE_MM: f32 = 6.0;

    let mut vmap: HashMap<[i32; 3], usize> = HashMap::new();
    let mut vpos: Vec<Vec3> = Vec::new();
    let mut vdeg: Vec<usize> = Vec::new();
    let mut vdir: Vec<Vec3> = Vec::new();
    let mut vnrm: Vec<Vec3> = Vec::new();
    let mut vsegs: Vec<HashSet<usize>> = Vec::new();
    let mut connected: HashSet<(usize, usize)> = HashSet::new();

    for (si, s) in segs.iter().enumerate() {
        let ka = quantize_v3(s.a);
        let ia = *vmap.entry(ka).or_insert_with(|| {
            let idx = vpos.len();
            vpos.push(s.a);
            vdeg.push(0);
            vdir.push(Vec3::ZERO);
            vnrm.push(Vec3::ZERO);
            vsegs.push(HashSet::new());
            idx
        });
        let kb = quantize_v3(s.b);
        let ib = *vmap.entry(kb).or_insert_with(|| {
            let idx = vpos.len();
            vpos.push(s.b);
            vdeg.push(0);
            vdir.push(Vec3::ZERO);
            vnrm.push(Vec3::ZERO);
            vsegs.push(HashSet::new());
            idx
        });
        if ia == ib {
            continue;
        }
        vdeg[ia] += 1;
        vdeg[ib] += 1;
        vdir[ia] = (s.a - s.b).normalize_or_zero();
        vdir[ib] = (s.b - s.a).normalize_or_zero();
        vnrm[ia] += s.normal;
        vnrm[ib] += s.normal;
        vsegs[ia].insert(si);
        vsegs[ib].insert(si);
        connected.insert((ia.min(ib), ia.max(ib)));
    }

    if !vdeg.contains(&1) {
        return;
    }

    struct Candidate {
        tier: u8,
        score: f32,
        i: usize,
        j: usize,
        mid: Option<Vec3>,
        normal: Vec3,
    }

    let n_verts = vpos.len();
    let mut cands: Vec<Candidate> = Vec::new();
    for i in 0..n_verts {
        for j in (i + 1)..n_verts {
            let open_i = vdeg[i] == 1;
            let open_j = vdeg[j] == 1;
            if !open_i && !open_j {
                continue;
            }
            if connected.contains(&(i, j)) || !vsegs[i].is_disjoint(&vsegs[j]) {
                continue;
            }
            let p = vpos[i];
            let q = vpos[j];
            let delta = q - p;
            let d = delta.length();
            if !(MIN_BRIDGE_MM..=MAX_BRIDGE_MM).contains(&d) {
                continue;
            }
            let dxy = Vec2::new(delta.x, delta.y).length();
            if dxy < 0.20 || (delta.z / d).abs() > 0.94 {
                continue;
            }
            let bdir = delta / d;
            if open_i && vdir[i].dot(bdir) < -0.05 {
                continue;
            }
            if open_j && vdir[j].dot(-bdir) < -0.05 {
                continue;
            }

            // Confirm the bridge hugs a real downward/side-facing corner facet
            // rather than jumping across empty air or over an upper surface.
            let max_surf_dist = (d * 0.25).clamp(0.85, 1.5);
            let mut on_facet = true;
            let mut mid_snap: Option<(f32, Vec3)> = None;
            for t in [0.25_f32, 0.50, 0.75] {
                let s = p.lerp(q, t);
                let Some((dist, cp, _, cn)) = bvh.closest_point(s, max_surf_dist) else {
                    on_facet = false;
                    break;
                };
                if cn.z > 0.55 {
                    on_facet = false;
                    break;
                }
                if (t - 0.50).abs() < 0.01 {
                    mid_snap = Some((dist, cp));
                }
            }
            if !on_facet {
                continue;
            }

            let mut n_bridge =
                (vnrm[i].normalize_or_zero() + vnrm[j].normalize_or_zero()).normalize_or_zero();
            if n_bridge.length_squared() < 0.25 || n_bridge.z > -0.1 {
                n_bridge =
                    Vec3::new(n_bridge.x, n_bridge.y, n_bridge.z.min(-0.35)).normalize_or_zero();
            }

            let straight_clear = [0.25_f32, 0.50, 0.75].iter().all(|&t| {
                fin_clearance(p.lerp(q, t), n_bridge, bvh, platform_only, bed_z).is_some()
            });
            let curved_mid = mid_snap.and_then(|(dist, cp)| {
                let want_follow = !straight_clear || dist > 0.35;
                if want_follow
                    && cp.z <= p.z.max(q.z) + 0.5
                    && fin_clearance(cp, n_bridge, bvh, platform_only, bed_z).is_some()
                    && fin_clearance(p.lerp(cp, 0.5), n_bridge, bvh, platform_only, bed_z).is_some()
                    && fin_clearance(cp.lerp(q, 0.5), n_bridge, bvh, platform_only, bed_z).is_some()
                {
                    Some(cp)
                } else {
                    None
                }
            });

            let chosen_mid = if let Some(cp) = curved_mid {
                Some(cp)
            } else if straight_clear {
                None
            } else {
                continue;
            };

            let tier = if open_i && open_j { 0 } else { 1 };
            let score = d + (p.z - q.z).abs() * 0.5;
            cands.push(Candidate {
                tier,
                score,
                i,
                j,
                mid: chosen_mid,
                normal: n_bridge,
            });
        }
    }

    cands.sort_by(|a, b| {
        a.tier
            .cmp(&b.tier)
            .then_with(|| a.score.total_cmp(&b.score))
    });
    let mut bridged_open: HashSet<usize> = HashSet::new();
    for c in cands {
        if (vdeg[c.i] == 1 && bridged_open.contains(&c.i))
            || (vdeg[c.j] == 1 && bridged_open.contains(&c.j))
            || connected.contains(&(c.i, c.j))
        {
            continue;
        }
        let p = vpos[c.i];
        let q = vpos[c.j];
        if let Some(m) = c.mid {
            segs.push(EdgeSegment {
                a: p,
                b: m,
                normal: c.normal,
            });
            segs.push(EdgeSegment {
                a: m,
                b: q,
                normal: c.normal,
            });
        } else {
            segs.push(EdgeSegment {
                a: p,
                b: q,
                normal: c.normal,
            });
        }
        if vdeg[c.i] == 1 {
            bridged_open.insert(c.i);
        }
        if vdeg[c.j] == 1 {
            bridged_open.insert(c.j);
        }
        connected.insert((c.i, c.j));
    }
}

/// Build continuous thin-fin edge supports along all sharp downward convex
/// edges of a model, chaining contiguous edges into smooth mitered fin ribbons
/// and returning the watertight fin mesh plus bed-contact points for rafts.
pub fn build_edge_fins(
    topo: &Topology,
    bvh: &Bvh,
    style: &SupportStyle,
    fin: &super::EdgeFin,
    platform_only: bool,
    bed_z: f32,
) -> (Mesh, Vec<glam::Vec2>) {
    let fin = fin.sanitized();
    if !fin.enabled {
        return (Mesh::empty(), Vec::new());
    }
    let mut segs = sharp_edge_segments(topo, style, bed_z, fin.min_angle_deg);
    weld_and_trim_edge_segments(&mut segs, bvh);
    bridge_corner_facet_gaps(&mut segs, bvh, platform_only, bed_z);
    extrude_fins(chain_edge_segments(&segs), bvh, &fin, platform_only, bed_z)
}

/// A line a fin holds, each point with the outward normal there, and whether
/// its end joins its start.
pub(super) type FinLine = (Vec<(Vec3, Vec3)>, bool);

/// Raise a thin wall under each line, down to the plate or the model below.
/// `fin` must be [`super::EdgeFin::sanitized`]. Returns the watertight walls
/// and where they stand on the plate.
pub(super) fn extrude_fins(
    chains: Vec<FinLine>,
    bvh: &Bvh,
    fin: &super::EdgeFin,
    platform_only: bool,
    bed_z: f32,
) -> (Mesh, Vec<glam::Vec2>) {
    let mut mesh = Mesh::empty();
    let mut bed_points = Vec::new();
    let hw_tip = fin.contact_mm * 0.5;
    let hw_body = fin.body_mm * 0.5;
    let hw_base = fin.base_mm * 0.5;
    let base_h_full = ((fin.base_mm - fin.body_mm) * 0.5).clamp(0.35, 2.5);
    let notch_drop = (fin.taper_mm * 0.35).clamp(0.30, 0.70);
    let subdiv_step = if fin.perforated {
        fin.tooth_spacing_mm
    } else {
        1.2
    };

    for (raw_pts, closed) in chains {
        // Subdivide long segments while preserving exact vertices/corners, outward
        // normals, and per-edge bottom vent arch lift (45° self-supporting tunnels
        // at the bed so closed rings of dice fins never form suction cups).
        let mut pts: Vec<Vec3> = Vec::new();
        let mut nrms: Vec<Vec3> = Vec::new();
        let mut vent_lift: Vec<f32> = Vec::new();
        let seg_count = if closed {
            raw_pts.len()
        } else {
            raw_pts.len().saturating_sub(1)
        };
        for i in 0..seg_count {
            let (a, na) = raw_pts[i];
            let (b, nb) = raw_pts[(i + 1) % raw_pts.len()];
            let len_xy = Vec2::new(b.x - a.x, b.y - a.y).length();
            if len_xy < 0.08 {
                continue;
            }
            let min_edge_h = a.z.min(b.z) - bed_z;
            let edge_vent_h = if fin.vent_enabled && len_xy >= 4.0 && min_edge_h >= 2.8 {
                fin.vent_height_mm.min(min_edge_h - 1.5).max(0.0)
            } else {
                0.0
            };
            let edge_vent_hw = (fin.vent_width_mm * 0.5).min(len_xy * 0.35).max(0.5);
            let n_sub = (len_xy / subdiv_step).ceil().max(1.0) as usize;
            for k in 0..n_sub {
                let t = k as f32 / n_sub as f32;
                let s = t * len_xy;
                let lift = if edge_vent_h > 0.2 {
                    (edge_vent_hw - (s - len_xy * 0.5).abs()).clamp(0.0, edge_vent_h)
                } else {
                    0.0
                };
                pts.push(a.lerp(b, t));
                nrms.push(na.lerp(nb, t).normalize_or_zero());
                vent_lift.push(lift);
            }
        }
        if !closed && let Some(&(last, ln)) = raw_pts.last() {
            pts.push(last);
            nrms.push(ln);
            vent_lift.push(0.0);
        }
        let n_pts = pts.len();
        if n_pts < 2 {
            continue;
        }
        let n_segs = if closed { n_pts } else { n_pts - 1 };

        // Compute per-segment XY unit normal.
        let mut seg_n: Vec<Vec2> = Vec::with_capacity(n_segs);
        for i in 0..n_segs {
            let a = pts[i];
            let b = pts[(i + 1) % n_pts];
            let d = Vec2::new(b.x - a.x, b.y - a.y);
            let l = d.length();
            if l > 1e-5 {
                seg_n.push(Vec2::new(-d.y / l, d.x / l));
            } else {
                seg_n.push(Vec2::X);
            }
        }

        // Compute smooth mitered offset vector at each vertex.
        let mut vert_w: Vec<Vec2> = Vec::with_capacity(n_pts);
        for i in 0..n_pts {
            if closed {
                let n0 = seg_n[(i + n_segs - 1) % n_segs];
                let n1 = seg_n[i];
                vert_w.push(miter_2d(n0, n1));
            } else if i == 0 {
                vert_w.push(seg_n[0]);
            } else if i == n_pts - 1 {
                vert_w.push(seg_n[n_segs - 1]);
            } else {
                vert_w.push(miter_2d(seg_n[i - 1], seg_n[i]));
            }
        }

        // Evaluate clearance at each chain vertex first, then bridge isolated
        // 1..=3 vertex grazing dropouts between clear neighbors on the same edge.
        let mut v_clear: Vec<Option<(f32, f32, bool)>> = (0..n_pts)
            .map(|i| fin_clearance(pts[i], nrms[i], bvh, platform_only, bed_z))
            .collect();
        let mut idx = 0usize;
        while idx < n_pts {
            if v_clear[idx].is_some() {
                idx += 1;
                continue;
            }
            let start = idx;
            while idx < n_pts && v_clear[idx].is_none() {
                idx += 1;
            }
            let end = idx;
            let gap = end - start;
            if gap <= 3 && start > 0 && end < n_pts {
                if let (Some((za_t, za_b, ob_a)), Some((zb_t, zb_b, ob_b))) =
                    (v_clear[start - 1], v_clear[end])
                {
                    let on_bed = ob_a && ob_b;
                    let span = (end - (start - 1)) as f32;
                    for k in start..end {
                        let frac = (k - (start - 1)) as f32 / span;
                        let z_top = (za_t + (zb_t - za_t) * frac).clamp(pts[k].z - 1.0, pts[k].z);
                        let z_bot = if on_bed {
                            bed_z
                        } else {
                            za_b + (zb_b - za_b) * frac
                        };
                        if z_top - z_bot >= 0.35 {
                            v_clear[k] = Some((z_top, z_bot, on_bed));
                        }
                    }
                }
            }
        }

        for i in 0..n_segs {
            let i_next = (i + 1) % n_pts;
            let p0 = pts[i];
            let p1 = pts[i_next];
            let mid = p0.lerp(p1, 0.5);
            let len_xy = Vec2::new(p1.x - p0.x, p1.y - p0.y).length();
            if len_xy < 0.08 {
                continue;
            }
            let Some((z0_top, z0_bot, on_bed0)) = v_clear[i] else {
                continue;
            };
            let Some((z1_top, z1_bot, on_bed1)) = v_clear[i_next] else {
                continue;
            };
            let on_bed = on_bed0 && on_bed1;
            let va_lift = if on_bed { vent_lift[i] } else { 0.0 };
            let vb_lift = if on_bed { vent_lift[i_next] } else { 0.0 };
            let za_bot = if on_bed { bed_z + va_lift } else { z0_bot };
            let zb_bot = if on_bed { bed_z + vb_lift } else { z1_bot };
            let touches_bed = on_bed && (va_lift < 0.05 && vb_lift < 0.05);

            // Welded endpoints meet cleanly at exact shared corner vertices without
            // protruding overlap tails.
            let a_xy = Vec2::new(p0.x, p0.y);
            let b_xy = Vec2::new(p1.x, p1.y);
            let wa = vert_w[i];
            let wb = vert_w[i_next];

            let za_top = z0_top + fin.penetration_mm;
            let zb_top = z1_top + fin.penetration_mm;
            let h_min = (za_top - za_bot).min(zb_top - zb_bot).max(0.2);
            let base_h = if touches_bed {
                base_h_full.min(h_min * 0.35)
            } else {
                0.0
            };
            let foot_hw = if touches_bed { hw_base } else { hw_body };
            let taper = fin.taper_mm.min((h_min - base_h).max(0.15));

            if touches_bed {
                bed_points.push(Vec2::new(mid.x, mid.y));
            }

            if !fin.perforated || len_xy < 0.70 {
                let mut tiers = Vec::with_capacity(4);
                tiers.push((za_bot, zb_bot, foot_hw));
                if base_h > 0.05 {
                    tiers.push((za_bot + base_h, zb_bot + base_h, hw_body));
                }
                let za_neck = (za_top - taper).max(za_bot + base_h + 0.05);
                let zb_neck = (zb_top - taper).max(zb_bot + base_h + 0.05);
                if za_neck < za_top - 0.05 && zb_neck < zb_top - 0.05 {
                    tiers.push((za_neck, zb_neck, hw_body));
                }
                tiers.push((za_top, zb_top, hw_tip));
                push_fin_prism(&mut mesh, a_xy, b_xy, wa, wb, &tiers);
            } else {
                // Continuous unbroken thin fin below + 80% sleek breakaway contact blade on top.
                let za_cut = (za_top - notch_drop).max(za_bot + base_h + 0.1);
                let zb_cut = (zb_top - notch_drop).max(zb_bot + base_h + 0.1);
                let cut_hw =
                    hw_tip + (hw_body - hw_tip) * (notch_drop / taper.max(0.1)).clamp(0.0, 1.0);
                let mut body_tiers = Vec::with_capacity(4);
                body_tiers.push((za_bot, zb_bot, foot_hw));
                if base_h > 0.05 {
                    body_tiers.push((za_bot + base_h, zb_bot + base_h, hw_body));
                }
                let za_neck = (za_top - taper).max(za_bot + base_h + 0.05);
                let zb_neck = (zb_top - taper).max(zb_bot + base_h + 0.05);
                if za_neck < za_cut - 0.05 && zb_neck < zb_cut - 0.05 {
                    body_tiers.push((za_neck, zb_neck, hw_body));
                }
                body_tiers.push((za_cut, zb_cut, cut_hw));
                push_fin_prism(&mut mesh, a_xy, b_xy, wa, wb, &body_tiers);

                let ta = p0.lerp(p1, 0.10);
                let tb = p0.lerp(p1, 0.90);
                let w_mid = seg_n[i];
                let ta_cut = (ta.z + fin.penetration_mm - notch_drop - 0.05).max(za_bot + base_h);
                let tb_cut = (tb.z + fin.penetration_mm - notch_drop - 0.05).max(zb_bot + base_h);
                let tooth_tiers = [
                    (ta_cut, tb_cut, cut_hw),
                    (ta.z + fin.penetration_mm, tb.z + fin.penetration_mm, hw_tip),
                ];
                push_fin_prism(
                    &mut mesh,
                    Vec2::new(ta.x, ta.y),
                    Vec2::new(tb.x, tb.y),
                    w_mid,
                    w_mid,
                    &tooth_tiers,
                );
            }
        }
    }
    (mesh, bed_points)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::box_mesh;
    use crate::supports::PRESETS;
    use glam::Vec2;

    fn sphere(center: Vec3, r: f32, n: usize) -> Mesh {
        let mut v = Vec::new();
        let mut idx = Vec::new();
        for i in 0..=n {
            let phi = std::f32::consts::PI * i as f32 / n as f32;
            for j in 0..n * 2 {
                let th = std::f32::consts::TAU * j as f32 / (n * 2) as f32;
                v.push(
                    (center
                        + Vec3::new(
                            r * phi.sin() * th.cos(),
                            r * phi.sin() * th.sin(),
                            r * phi.cos(),
                        ))
                    .to_array(),
                );
            }
        }
        let row = (n * 2) as u32;
        for i in 0..n as u32 {
            for j in 0..row {
                let a = i * row + j;
                let b = a + row;
                let a1 = i * row + (j + 1) % row;
                let b1 = a1 + row;
                idx.extend_from_slice(&[a, b, a1, b, b1, a1]);
            }
        }
        Mesh {
            vertices: v,
            indices: idx,
        }
    }

    #[test]
    fn a_floating_sphere_has_one_island_at_the_bottom() {
        let m = sphere(Vec3::new(0.0, 0.0, 20.0), 5.0, 24);
        let topo = Topology::build(&m);
        let style = PRESETS[1].style;
        let spots = candidates(&topo, &style, 0.0, LAYER_MM);
        let islands: Vec<&Spot> = spots
            .iter()
            .filter(|s| s.reason == Reason::Island)
            .collect();
        assert_eq!(islands.len(), 1, "{islands:?}");
        assert!((islands[0].pos.z - 15.0).abs() < 0.01);
        assert!(islands[0].normal.z < -0.9);
        let picked = select(&spots, &[]);
        assert!(picked.iter().any(|s| s.reason == Reason::Island));
        // Every pick is on the lower half and spaced out.
        for s in &picked {
            assert!(s.pos.z < 20.0 - 5.0 * (style.overhang_deg.to_radians().sin()) + 0.5);
        }
        for (i, a) in picked.iter().enumerate() {
            for b in &picked[i + 1..] {
                assert!((a.pos - b.pos).length() >= a.radius.min(b.radius) * 0.999);
            }
        }
    }

    #[test]
    fn a_box_on_the_bed_needs_nothing_and_a_lifted_box_needs_its_floor() {
        let style = PRESETS[1].style;
        let on_bed = box_mesh([0.0, 0.0, 0.0], [20.0, 10.0, 5.0]);
        let topo = Topology::build(&on_bed);
        assert!(select(&candidates(&topo, &style, 0.0, LAYER_MM), &[]).is_empty());
        let lifted = box_mesh([0.0, 0.0, 5.0], [20.0, 10.0, 10.0]);
        let topo = Topology::build(&lifted);
        let picked = select(&candidates(&topo, &style, 0.0, LAYER_MM), &[]);
        // 200 mm² at 3 mm spacing wants a couple of dozen tips, all on the floor.
        assert!(picked.len() >= 12 && picked.len() <= 60, "{}", picked.len());
        assert!(picked.iter().all(|s| (s.pos.z - 5.0).abs() < 1e-3));
        // Corners and rims are covered.
        assert!(picked.iter().any(|s| s.pos.x < 1.6 && s.pos.y < 1.6));
        assert!(picked.iter().any(|s| s.pos.x > 18.4 && s.pos.y > 8.4));
        // Tips already there count.
        let existing: Vec<Vec3> = picked.iter().map(|s| s.pos).collect();
        assert!(select(&candidates(&topo, &style, 0.0, LAYER_MM), &existing).is_empty());
    }

    #[test]
    fn a_keel_is_supported_along_its_length() {
        // A long triangular prism, point down, floating: the keel is a ridge
        // whose faces are steep enough to need nothing themselves.
        let h = 10.0;
        let v = vec![
            [0.0, 0.0, h],
            [40.0, 0.0, h],
            [0.0, -4.0, h + 8.0],
            [40.0, -4.0, h + 8.0],
            [0.0, 4.0, h + 8.0],
            [40.0, 4.0, h + 8.0],
        ];
        let i = vec![
            0, 1, 3, 0, 3, 2, // side -y
            0, 4, 5, 0, 5, 1, // side +y
            2, 3, 5, 2, 5, 4, // top
            0, 2, 4, // end
            1, 5, 3, // end
        ];
        let m = Mesh {
            vertices: v,
            indices: i,
        };
        let style = PRESETS[1].style;
        let topo = Topology::build(&m);
        let spots = candidates(&topo, &style, 0.0, LAYER_MM);
        assert!(spots.iter().all(|s| s.reason != Reason::Surface));
        let picked = select(&spots, &[]);
        let keel: Vec<&Spot> = picked
            .iter()
            .filter(|s| (s.pos.z - h).abs() < 1e-3)
            .collect();
        assert!(keel.len() >= 12, "{}", keel.len());
        let max_gap = {
            let mut xs: Vec<f32> = keel.iter().map(|s| s.pos.x).collect();
            xs.sort_by(f32::total_cmp);
            xs.windows(2).map(|w| w[1] - w[0]).fold(0.0, f32::max)
        };
        assert!(max_gap <= style.spacing_mm * 1.1, "{max_gap}");
    }

    /// A 30 × 20 × 20 block lifted 5 mm, with a level hole along Y.
    fn block_with_hole(radius: f32) -> Mesh {
        let block = box_mesh([0.0, 0.0, 5.0], [30.0, 20.0, 25.0]);
        let mut drill = crate::shapes::cylinder(radius, 22.0).transformed(|[x, y, z]| [x, z, -y]);
        drill.translate([15.0, -1.0, 15.0]);
        crate::csg::boolean(&block, &drill, crate::mesh::BooleanOp::Difference, None).unwrap()
    }

    fn picked(mesh: &Mesh) -> Vec<Spot> {
        picked_with(mesh, 1)
    }

    fn picked_with(mesh: &Mesh, preset: usize) -> Vec<Spot> {
        let style = PRESETS[preset].style;
        let topo = Topology::build(mesh);
        select(&candidates(&topo, &style, 0.0, LAYER_MM), &[])
    }

    #[test]
    fn a_narrow_level_hole_needs_no_tips_inside() {
        let inside = |s: &Spot, r: f32| {
            (s.pos.x - 15.0).abs() < r + 0.05 && (s.pos.z - 15.0).abs() < r + 0.05
        };
        // A 3 mm hole: its roof is within reach of its sides everywhere,
        // with every preset.
        let hole = block_with_hole(1.5);
        for preset in 0..PRESETS.len() {
            let small = picked_with(&hole, preset);
            assert!(!small.is_empty(), "the floor still needs tips");
            assert!(!small.iter().any(|s| inside(s, 1.5)), "{preset}: {small:?}");
        }
        // A 12 mm hole keeps tips along the middle of its roof only.
        let style = PRESETS[1].style;
        let big = picked(&block_with_hole(6.0));
        let roof: Vec<&Spot> = big.iter().filter(|s| inside(s, 6.0)).collect();
        assert!(!roof.is_empty());
        for s in roof {
            assert!(s.pos.z > 15.0 + 4.0, "{s:?}");
            // Clear of where the roof turns into the hole's steep sides.
            let from_axis = Vec2::new(s.pos.x - 15.0, s.pos.z - 15.0);
            let side = from_axis.angle_to(Vec2::Y).abs();
            assert!(side < style.overhang_deg.to_radians(), "{s:?}");
        }
    }

    #[test]
    fn a_shelf_is_held_near_its_wall_and_tipped_beyond() {
        // A post with a 12 mm shelf: the shelf's underside next to the post
        // is held by it, the rest needs tips as before.
        let post = box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 30.0]);
        let shelf = box_mesh([10.0 - 0.5, 0.0, 20.0], [22.0, 10.0, 23.0]);
        let mesh = crate::csg::boolean(&post, &shelf, crate::mesh::BooleanOp::Union, None).unwrap();
        let style = PRESETS[1].style;
        let under: Vec<Spot> = picked(&mesh)
            .into_iter()
            .filter(|s| (s.pos.z - 20.0).abs() < 1e-3)
            .collect();
        assert!(under.iter().any(|s| s.pos.x > 20.0), "{under:?}");
        let reach = held_reach(&style);
        assert!(
            under.iter().all(|s| s.pos.x >= 10.0 + reach - 1e-3),
            "{under:?}"
        );
    }

    #[test]
    fn welded_topology_links_faces() {
        let m = box_mesh([0.0, 0.0, 0.0], [1.0, 1.0, 1.0]);
        // Unweld it the way an STL arrives.
        let mut soup = Mesh {
            vertices: Vec::new(),
            indices: Vec::new(),
        };
        for t in m.indices.chunks_exact(3) {
            for &i in t {
                soup.indices.push(soup.vertices.len() as u32);
                soup.vertices.push(m.vertices[i as usize]);
            }
        }
        let topo = Topology::build(&soup);
        assert_eq!(topo.verts.len(), 8);
        assert!(topo.adj.iter().all(|a| a.iter().all(|&g| g != NONE)));
    }

    #[test]
    fn sharp_edge_candidates_cover_tilted_box_bottom_edges_continuously() {
        let mut mesh = crate::mesh::box_mesh([-10.0, -10.0, 0.0], [10.0, 10.0, 10.0]);
        let rot = glam::Quat::from_euler(glam::EulerRot::XYZ, 0.45, 0.35, 0.0);
        for v in &mut mesh.vertices {
            let p = rot * Vec3::from_array(*v) + Vec3::new(0.0, 0.0, 12.0);
            *v = p.to_array();
        }
        let topo = Topology::build(&mesh);
        let style = SupportStyle::from_preset(&crate::supports::PRESETS[1]);
        let spots = sharp_edge_candidates(&topo, &style, 0.0, 0.8, 40.0);
        let selected = select(&spots, &[]);
        // A 20 mm tilted box has several long sharp bottom edges; 0.8 mm spacing
        // produces a dense continuous line of tips along them.
        assert!(
            selected.len() >= 40,
            "expected continuous edge tips along tilted box, got {}",
            selected.len()
        );
    }

    #[test]
    fn continuous_edge_fins_are_watertight_and_respect_user_controls() {
        let mut m = box_mesh([-8.0, -8.0, -8.0], [8.0, 8.0, 8.0]);
        // Tilt 35° around X and lift 6 mm off the bed so bottom edges hang cleanly.
        let rot = glam::Quat::from_rotation_x(35.0_f32.to_radians());
        let mut min_z = f32::INFINITY;
        for v in &mut m.vertices {
            let p = rot * Vec3::from_array(*v);
            *v = p.to_array();
            min_z = min_z.min(p.z);
        }
        for v in &mut m.vertices {
            v[2] += 6.0 - min_z;
        }
        let topo = Topology::build(&m);
        let bvh = crate::bvh::Bvh::build(&m.vertices, &m.indices);
        let style = SupportStyle::from_preset(&PRESETS[1]);

        for perforated in [false, true] {
            let fin = crate::supports::EdgeFin {
                enabled: true,
                perforated,
                contact_mm: 0.25,
                body_mm: 0.75,
                base_mm: 2.4,
                taper_mm: 2.0,
                ..crate::supports::EdgeFin::default()
            };
            let (mesh, bed) = build_edge_fins(&topo, &bvh, &style, &fin, true, 0.0);
            assert!(mesh.triangle_count() > 0, "fin should have triangles");
            assert!(!bed.is_empty(), "fin should record bed points for raft");
            let health = mesh.health();
            assert!(
                health.closed() && health.flipped == 0,
                "perforated={perforated}: {health:?}"
            );
            assert!(mesh.signed_volume_mm3() > 0.0, "fin must be outward wound");
            let (lo, _) = mesh.bounds().unwrap();
            assert!(lo[2].abs() < 0.05, "fin should reach bed, lo_z={}", lo[2]);
        }
    }

    #[test]
    fn d20_dice_facet_edge_fins_align_with_lower_edges_and_stay_watertight() {
        // Build a 22 mm regular icosahedron (D20) resting on a vertex, lifted 5 mm above the bed.
        let phi = (1.0 + 5.0_f32.sqrt()) * 0.5;
        let raw_v = [
            [-1.0, phi, 0.0],
            [1.0, phi, 0.0],
            [-1.0, -phi, 0.0],
            [1.0, -phi, 0.0],
            [0.0, -1.0, phi],
            [0.0, 1.0, phi],
            [0.0, -1.0, -phi],
            [0.0, 1.0, -phi],
            [phi, 0.0, -1.0],
            [phi, 0.0, 1.0],
            [-phi, 0.0, -1.0],
            [-phi, 0.0, 1.0],
        ];
        let faces: [[u32; 3]; 20] = [
            [0, 11, 5],
            [0, 5, 1],
            [0, 1, 7],
            [0, 7, 10],
            [0, 10, 11],
            [1, 5, 9],
            [5, 11, 4],
            [11, 10, 2],
            [10, 7, 6],
            [7, 1, 8],
            [3, 9, 4],
            [3, 4, 2],
            [3, 2, 6],
            [3, 6, 8],
            [3, 8, 9],
            [4, 9, 5],
            [2, 4, 11],
            [6, 2, 10],
            [8, 6, 7],
            [9, 8, 1],
        ];
        let r = 11.0_f32;
        // Rotate vertex 0 to point straight down (-Z) so 5 facet edges radiate from the bottom tip.
        let v0 = Vec3::from_array(raw_v[0]).normalize();
        let rot = glam::Quat::from_rotation_arc(v0, -Vec3::Z);
        let mut verts: Vec<[f32; 3]> = raw_v
            .iter()
            .map(|&p| (rot * (Vec3::from_array(p).normalize() * r)).to_array())
            .collect();
        let min_z = verts.iter().map(|v| v[2]).fold(f32::MAX, f32::min);
        for v in &mut verts {
            v[2] += 5.0 - min_z;
        }
        let indices: Vec<u32> = faces.iter().flat_map(|f| *f).collect();
        let d20 = Mesh {
            vertices: verts,
            indices,
        };
        let topo = Topology::build(&d20);
        let bvh = Bvh::build(&d20.vertices, &d20.indices);
        let fin = super::super::EdgeFin {
            enabled: true,
            ..Default::default()
        };
        let (mesh, bed_pts) = build_edge_fins(&topo, &bvh, &PRESETS[1].style, &fin, true, 0.0);
        assert!(
            !mesh.indices.is_empty(),
            "D20 must generate facet edge fins"
        );
        assert!(!bed_pts.is_empty(), "D20 fins must reach the build plate");
        let (lo, hi) = mesh.bounds().unwrap();
        assert!(lo[2] <= 0.01, "fins must sit on bed: {lo:?}");
        assert!(
            hi[2] > 5.0,
            "fins must reach up to the lower D20 facet edges: {hi:?}"
        );
        // Verify positive signed volume (outward winding).
        let mut vol = 0.0f32;
        for tri in mesh.indices.chunks_exact(3) {
            let a = Vec3::from_array(mesh.vertices[tri[0] as usize]);
            let b = Vec3::from_array(mesh.vertices[tri[1] as usize]);
            let c = Vec3::from_array(mesh.vertices[tri[2] as usize]);
            vol += a.dot(b.cross(c));
        }
        assert!(vol > 0.0, "fin mesh must have positive outward volume");
    }

    #[test]
    fn edge_fins_ignore_engraved_number_pockets_on_die_faces() {
        // Build a 20 mm cube with a 3 x 3 x 0.6 mm engraved pocket on its bottom face,
        // tilted 35° X and 25° Y and lifted 5 mm above the bed.
        let body =
            crate::csg::Solid::from_mesh(&box_mesh([-10.0, -10.0, -10.0], [10.0, 10.0, 10.0]))
                .unwrap();
        let pocket =
            crate::csg::Solid::from_mesh(&box_mesh([-1.5, -1.5, -10.2], [1.5, 1.5, -9.4])).unwrap();
        let carved = body.subtract(&pocket, None).expect("subtract").to_mesh();
        let rot = glam::Quat::from_euler(
            glam::EulerRot::XYZ,
            35f32.to_radians(),
            25f32.to_radians(),
            0.0,
        );
        let mut verts: Vec<[f32; 3]> = carved
            .vertices
            .iter()
            .map(|&v| (rot * Vec3::from_array(v)).to_array())
            .collect();
        let min_z = verts.iter().map(|v| v[2]).fold(f32::MAX, f32::min);
        let shift = 5.0 - min_z;
        for v in &mut verts {
            v[2] += shift;
        }
        let die = Mesh {
            vertices: verts,
            indices: carved.indices,
        };
        let topo = Topology::build(&die);
        let segs = sharp_edge_segments(&topo, &PRESETS[1].style, 0.0, 30.0);
        assert!(!segs.is_empty(), "outer die edges must still be detected");
        // Verify no detected edge segment lies inside the small engraved pocket
        // (pocket center in local space is (0, 0, -10)).
        let pocket_center = rot * Vec3::new(0.0, 0.0, -10.0) + Vec3::new(0.0, 0.0, shift);
        for seg in &segs {
            let mid = (seg.a + seg.b) * 0.5;
            assert!(
                mid.distance(pocket_center) > 3.0,
                "engraved pocket edge should be ignored, found segment at {mid:?} near pocket {pocket_center:?}"
            );
        }
    }

    #[test]
    fn edge_fins_detect_filleted_polyhedron_edges_and_ignore_pockets() {
        // Build a 20 mm cube with 1.2 mm 45° beveled outer edges (approximating filleted dice)
        // by intersecting an axis-aligned cube with three 45°-rotated bounding boxes, then carve
        // a 3 x 3 x 0.6 mm engraved pocket in the bottom face.
        let half = 10.0f32;
        let bevel = 1.2f32;
        // Max |x|+|y| <= 2*half - bevel => rotated box half-width = (2*half - bevel)/sqrt(2).
        let diag_half = (2.0 * half - bevel) / std::f32::consts::SQRT_2;
        let rot_box = |axis: Vec3| -> crate::csg::Solid {
            let m = box_mesh(
                [-diag_half, -diag_half, -20.0],
                [diag_half, diag_half, 20.0],
            );
            let q = glam::Quat::from_axis_angle(axis, std::f32::consts::FRAC_PI_4);
            let m = if axis == Vec3::Z {
                m.transformed(|p| (q * Vec3::from_array(p)).to_array())
            } else if axis == Vec3::X {
                // Box originally long along Z; align long axis to X first, then rotate around X.
                let q0 = glam::Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
                m.transformed(|p| (q * (q0 * Vec3::from_array(p))).to_array())
            } else {
                let q0 = glam::Quat::from_rotation_x(std::f32::consts::FRAC_PI_2);
                m.transformed(|p| (q * (q0 * Vec3::from_array(p))).to_array())
            };
            crate::csg::Solid::from_mesh(&m).unwrap()
        };
        let mut solid =
            crate::csg::Solid::from_mesh(&box_mesh([-half, -half, -half], [half, half, half]))
                .unwrap();
        for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
            solid = solid
                .intersect(&rot_box(axis), None)
                .expect("bevel intersect");
        }
        let pocket =
            crate::csg::Solid::from_mesh(&box_mesh([-1.5, -1.5, -10.2], [1.5, 1.5, -9.4])).unwrap();
        let carved = solid
            .subtract(&pocket, None)
            .expect("pocket subtract")
            .to_mesh();
        let rot = glam::Quat::from_euler(
            glam::EulerRot::XYZ,
            35f32.to_radians(),
            25f32.to_radians(),
            0.0,
        );
        let mut verts: Vec<[f32; 3]> = carved
            .vertices
            .iter()
            .map(|&v| (rot * Vec3::from_array(v)).to_array())
            .collect();
        let min_z = verts.iter().map(|v| v[2]).fold(f32::MAX, f32::min);
        let shift = 5.0 - min_z;
        for v in &mut verts {
            v[2] += shift;
        }
        let die = Mesh {
            vertices: verts,
            indices: carved.indices,
        };
        let topo = Topology::build(&die);
        let segs = sharp_edge_segments(&topo, &PRESETS[1].style, 0.0, 30.0);
        assert!(
            !segs.is_empty(),
            "filleted/beveled outer die edges must be detected via macro-facet Voronoi ridges"
        );
        let pocket_center = rot * Vec3::new(0.0, 0.0, -10.0) + Vec3::new(0.0, 0.0, shift);
        for seg in &segs {
            let mid = (seg.a + seg.b) * 0.5;
            assert!(
                mid.distance(pocket_center) > 3.0,
                "engraved pocket edge must be ignored on filleted die, found {mid:?} near {pocket_center:?}"
            );
        }
        let bvh = Bvh::build(&die.vertices, &die.indices);
        let fin = super::super::EdgeFin {
            enabled: true,
            ..Default::default()
        };
        let (fin_mesh, bed_pts) = build_edge_fins(&topo, &bvh, &PRESETS[1].style, &fin, true, 0.0);
        assert!(
            bed_pts.len() >= 15,
            "filleted die must produce full continuous edge fins along sloping edges, not just corner posts: got {} bed points",
            bed_pts.len()
        );
        assert!(!fin_mesh.indices.is_empty());
    }

    #[test]
    fn flat_beveled_d6_with_large_flat_faces_gets_all_four_bottom_edge_fins() {
        // 20 mm cube with 2.0 mm 45° bevels sitting flat 5 mm above the bed.
        // Its flat faces have huge triangles whose centroids are ~6-8 mm from the bevel;
        // all 4 horizontal bottom edges must still receive continuous fin walls.
        let half = 10.0f32;
        let bevel = 2.0f32;
        let diag_half = (2.0 * half - bevel) / std::f32::consts::SQRT_2;
        let rot_box = |axis: Vec3| -> crate::csg::Solid {
            let m = box_mesh(
                [-diag_half, -diag_half, -20.0],
                [diag_half, diag_half, 20.0],
            );
            let q = glam::Quat::from_axis_angle(axis, std::f32::consts::FRAC_PI_4);
            let m = if axis == Vec3::Z {
                m.transformed(|p| (q * Vec3::from_array(p)).to_array())
            } else if axis == Vec3::X {
                let q0 = glam::Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
                m.transformed(|p| (q * (q0 * Vec3::from_array(p))).to_array())
            } else {
                let q0 = glam::Quat::from_rotation_x(std::f32::consts::FRAC_PI_2);
                m.transformed(|p| (q * (q0 * Vec3::from_array(p))).to_array())
            };
            crate::csg::Solid::from_mesh(&m).unwrap()
        };
        let mut solid =
            crate::csg::Solid::from_mesh(&box_mesh([-half, -half, -half], [half, half, half]))
                .unwrap();
        for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
            solid = solid
                .intersect(&rot_box(axis), None)
                .expect("bevel intersect");
        }
        let d6 = solid
            .to_mesh()
            .transformed(|p| [p[0], p[1], p[2] + half + 5.0]);
        let topo = Topology::build(&d6);
        let bvh = Bvh::build(&d6.vertices, &d6.indices);
        let segs = sharp_edge_segments(&topo, &PRESETS[1].style, 0.0, 30.0);
        assert!(
            segs.len() >= 4,
            "flat beveled D6 must detect all 4 bottom edges, got {}",
            segs.len()
        );
        let fin = super::super::EdgeFin {
            enabled: true,
            ..Default::default()
        };
        let (fin_mesh, bed_pts) = build_edge_fins(&topo, &bvh, &PRESETS[1].style, &fin, true, 0.0);
        assert!(!fin_mesh.indices.is_empty());
        assert!(
            bed_pts.len() >= 20,
            "flat beveled D6 must have continuous fins along all 4 bottom edges, got {} bed pts",
            bed_pts.len()
        );
    }

    #[test]
    fn point_down_d4_gets_continuous_fins_along_all_three_sloping_edges() {
        // Regular tetrahedron standing point-down (tip at z = 5 mm, flat top face horizontal).
        let h = 18.0f32;
        let r = 12.0f32;
        let v0 = [0.0, 0.0, 5.0];
        let v1 = [r, 0.0, 5.0 + h];
        let v2 = [-0.5 * r, 0.866_025_4 * r, 5.0 + h];
        let v3 = [-0.5 * r, -0.866_025_4 * r, 5.0 + h];
        let d4 = Mesh {
            vertices: vec![v0, v1, v2, v3],
            // Outward CCW winding
            indices: vec![
                1, 2, 3, // top horizontal face (+Z)
                0, 2, 1, // sloping side 1
                0, 3, 2, // sloping side 2
                0, 1, 3, // sloping side 3
            ],
        };
        let topo = Topology::build(&d4);
        let bvh = Bvh::build(&d4.vertices, &d4.indices);
        let segs = sharp_edge_segments(&topo, &PRESETS[1].style, 0.0, 30.0);
        assert!(
            segs.len() >= 3,
            "point-down D4 must detect all 3 sloping edges, got {}",
            segs.len()
        );
        let fin = super::super::EdgeFin {
            enabled: true,
            ..Default::default()
        };
        let (fin_mesh, bed_pts) = build_edge_fins(&topo, &bvh, &PRESETS[1].style, &fin, true, 0.0);
        assert!(!fin_mesh.indices.is_empty());
        assert!(
            bed_pts.len() >= 9,
            "point-down D4 must have solid bed feet along all 3 sloping edges, got {} bed pts",
            bed_pts.len()
        );
        // Bottom suction-relief vents should lift the middle of each sloping edge off the bed.
        let has_vent_arch = fin_mesh.vertices.iter().any(|v| v[2] > 0.5 && v[2] < 3.5);
        assert!(
            has_vent_arch,
            "point-down D4 edge fins must include bottom suction-relief vent arches"
        );
    }

    #[test]
    fn edge_fins_have_bottom_suction_vents_and_crisp_welded_corners() {
        // 16 mm cube lifted 6 mm off the bed: forms a closed 4-edge ring.
        let cube = box_mesh([-8.0, -8.0, 6.0], [8.0, 8.0, 22.0]);
        let topo = Topology::build(&cube);
        let bvh = Bvh::build(&cube.vertices, &cube.indices);
        let fin = super::super::EdgeFin {
            enabled: true,
            ..Default::default()
        };
        let (fin_mesh, bed_pts) = build_edge_fins(&topo, &bvh, &PRESETS[1].style, &fin, true, 0.0);
        assert!(!fin_mesh.indices.is_empty());
        assert!(bed_pts.len() >= 8, "closed cube ring needs corner bed feet");

        // Verify bottom suction-relief vents exist (vertices lifted off bed_z = 0 in the middle of edges).
        let lifted_mid_verts = fin_mesh
            .vertices
            .iter()
            .filter(|v| v[2] > 1.0 && v[2] < 3.5)
            .count();
        assert!(
            lifted_mid_verts >= 8,
            "expected open bottom suction-relief vents along cube edges, got {} lifted verts",
            lifted_mid_verts
        );

        // Verify no overshooting corner ears beyond half-width (8.0) + fin thickness.
        let max_xy = fin_mesh
            .vertices
            .iter()
            .map(|v| v[0].abs().max(v[1].abs()))
            .fold(0.0f32, f32::max);
        assert!(
            max_xy <= 8.0 + fin.body_mm * 2.0 + 0.15,
            "welded corners must not overshoot cube footprint, max_xy = {:.3}",
            max_xy
        );
    }

    /// A closed slab `size` mm square on a grid `step` apart, its top and
    /// bottom at the heights `top` and `bottom` give.
    fn slab(
        size: f32,
        step: f32,
        top: impl Fn(f32, f32) -> f32,
        bottom: impl Fn(f32, f32) -> f32,
    ) -> Mesh {
        let n = (size / step).round() as usize + 1;
        let mut vertices = Vec::new();
        let grid = |height: &dyn Fn(f32, f32) -> f32, out: &mut Vec<[f32; 3]>| {
            for i in 0..n {
                for j in 0..n {
                    let (x, y) = (i as f32 * step, j as f32 * step);
                    out.push([x, y, height(x, y)]);
                }
            }
        };
        grid(&top, &mut vertices);
        grid(&bottom, &mut vertices);
        let t = |i: usize, j: usize| (i * n + j) as u32;
        let b = |i: usize, j: usize| (n * n + i * n + j) as u32;
        let mut indices = Vec::new();
        for i in 0..n - 1 {
            for j in 0..n - 1 {
                let (a, bb, c, d) = (t(i, j), t(i + 1, j), t(i + 1, j + 1), t(i, j + 1));
                indices.extend([a, bb, c, a, c, d]);
                let (a, bb, c, d) = (b(i, j), b(i + 1, j), b(i + 1, j + 1), b(i, j + 1));
                indices.extend([a, c, bb, a, d, c]);
            }
        }
        for k in 0..n - 1 {
            // Walls at y = 0, y = size, x = 0 and x = size, each facing out.
            indices.extend([
                b(k, 0),
                b(k + 1, 0),
                t(k + 1, 0),
                b(k, 0),
                t(k + 1, 0),
                t(k, 0),
            ]);
            let m = n - 1;
            indices.extend([
                b(k + 1, m),
                b(k, m),
                t(k, m),
                b(k + 1, m),
                t(k, m),
                t(k + 1, m),
            ]);
            indices.extend([
                b(0, k + 1),
                b(0, k),
                t(0, k),
                b(0, k + 1),
                t(0, k),
                t(0, k + 1),
            ]);
            indices.extend([
                b(m, k),
                b(m, k + 1),
                t(m, k + 1),
                b(m, k),
                t(m, k + 1),
                t(m, k),
            ]);
        }
        Mesh { vertices, indices }
    }

    #[test]
    fn islands_start_where_a_layer_first_cuts_a_low_point() {
        // A slab floating at 10 mm with points hanging under it, 2 mm,
        // 0.5 mm and 0.01 mm deep.
        let points = [(2.5f32, 5.0f32, 2.0f32), (7.5, 5.0, 0.5), (5.0, 2.0, 0.01)];
        let under = |x: f32, y: f32| {
            10.0 - points
                .iter()
                .map(|&(px, py, d)| d * (1.0 - Vec2::new(x - px, y - py).length()).max(0.0))
                .fold(0.0, f32::max)
        };
        let m = slab(10.0, 0.25, |_, _| 12.0, under);
        let health = m.health();
        assert!(health.closed() && health.flipped == 0, "{health:?}");
        let topo = Topology::build(&m);
        let style = PRESETS[1].style;
        let found = islands(&topo, &style, 0.05, 0.05);
        // The deep points start pieces of their own. The shallowest joins
        // the slab on the layer it first shows on, and the slab joins the
        // deepest point's piece.
        assert_eq!(found.len(), 2, "{found:?}");
        let near = |x: f32, y: f32, z: f32| {
            found
                .iter()
                .any(|s| (s.pos - Vec3::new(x, y, z)).length() < 0.05 && s.normal.z < -0.5)
        };
        assert!(near(2.5, 5.0, 8.0) && near(7.5, 5.0, 9.5), "{found:?}");
        // On 1 mm layers the middle point and the slab show on one layer.
        assert_eq!(islands(&topo, &style, 1.0, 0.05).len(), 1);
    }

    #[test]
    fn the_floor_of_a_pit_is_no_island() {
        // A block on the plate with a pit sunk 3 mm into its top.
        let pit = |x: f32, y: f32| {
            8.0 - 3.0 * (1.0 - Vec2::new(x - 5.0, y - 5.0).length() / 2.0).max(0.0)
        };
        let m = slab(10.0, 0.25, pit, |_, _| 0.0);
        let topo = Topology::build(&m);
        assert!(islands(&topo, &PRESETS[1].style, 0.05, 0.05).is_empty());
    }

    fn convex_mesh_from_planes(planes: &[(Vec3, f32)]) -> Mesh {
        let mut verts: Vec<Vec3> = Vec::new();
        let m = planes.len();
        for i in 0..m {
            let (n1, d1) = planes[i];
            for j in (i + 1)..m {
                let (n2, d2) = planes[j];
                if n1.cross(n2).length() < 1e-5 {
                    continue;
                }
                for &(n3, d3) in &planes[(j + 1)..m] {
                    let det = n1.dot(n2.cross(n3));
                    if det.abs() < 1e-5 {
                        continue;
                    }
                    let p = (n2.cross(n3) * d1 + n3.cross(n1) * d2 + n1.cross(n2) * d3) / det;
                    if planes.iter().all(|&(n, d)| n.dot(p) <= d + 1e-3)
                        && verts.iter().all(|&q| p.distance(q) > 1e-2)
                    {
                        verts.push(p);
                    }
                }
            }
        }
        let mut indices: Vec<u32> = Vec::new();
        for &(n, d) in planes {
            let mut ring: Vec<usize> = verts
                .iter()
                .enumerate()
                .filter(|(_, p)| (n.dot(**p) - d).abs() < 1e-2)
                .map(|(i, _)| i)
                .collect();
            if ring.len() < 3 {
                continue;
            }
            let c: Vec3 = ring.iter().map(|&i| verts[i]).sum::<Vec3>() / ring.len() as f32;
            let u = (verts[ring[0]] - c).normalize();
            let v = n.cross(u).normalize();
            ring.sort_by(|&a, &b| {
                let da = verts[a] - c;
                let db = verts[b] - c;
                da.dot(v)
                    .atan2(da.dot(u))
                    .total_cmp(&db.dot(v).atan2(db.dot(u)))
            });
            for k in 1..(ring.len() - 1) {
                indices.extend_from_slice(&[ring[0] as u32, ring[k] as u32, ring[k + 1] as u32]);
            }
        }
        Mesh {
            vertices: verts.into_iter().map(|v| v.to_array()).collect(),
            indices,
        }
    }

    fn assert_lowest_fin_ring_closed_and_clear(
        label: &str,
        die: &Mesh,
        planes: &[(Vec3, f32)],
        fin: &super::super::EdgeFin,
    ) {
        let style = PRESETS[1].style;
        let topo = Topology::build(die);
        let bvh = Bvh::build(&die.vertices, &die.indices);
        let (fin_mesh, bed) = build_edge_fins(&topo, &bvh, &style, fin, true, 0.0);
        assert!(!fin_mesh.indices.is_empty(), "{label}: empty fin mesh");
        assert!(!bed.is_empty(), "{label}: no bed points");
        let health = fin_mesh.health();
        assert!(
            health.closed() && health.flipped == 0,
            "{label}: fin mesh not watertight: {health:?}"
        );
        assert!(
            fin_mesh.signed_volume_mm3() > 0.0,
            "{label}: fin mesh must be outward wound"
        );

        // Extract the closed lowest perimeter polygon of the die and verify
        // there is no gap wider than the fin thickness anywhere along it.
        let min_z = die
            .vertices
            .iter()
            .map(|v| v[2])
            .fold(f32::INFINITY, f32::min);
        let mut ring: Vec<Vec3> = die
            .vertices
            .iter()
            .map(|&v| Vec3::from_array(v))
            .filter(|p| p.z <= min_z + 0.05)
            .collect();
        assert!(ring.len() >= 6, "{label}: expected truncated bottom ring");
        let center: Vec3 = ring.iter().copied().sum::<Vec3>() / ring.len() as f32;
        ring.sort_by(|a, b| {
            (a.y - center.y)
                .atan2(a.x - center.x)
                .total_cmp(&(b.y - center.y).atan2(b.x - center.x))
        });

        let fin_bvh = Bvh::build(&fin_mesh.vertices, &fin_mesh.indices);
        let max_gap = fin.body_mm;
        for i in 0..ring.len() {
            let a = ring[i];
            let b = ring[(i + 1) % ring.len()];
            let len = a.distance(b);
            let steps = (len / (max_gap * 0.4)).ceil().max(2.0) as usize;
            for s in 0..=steps {
                let p = a.lerp(b, s as f32 / steps as f32);
                assert!(
                    fin_bvh.closest_point(p, max_gap).is_some(),
                    "{label}: gap wider than {max_gap} mm near {p:?} along edge {a:?}->{b:?}"
                );
            }
        }

        // Verify the fin mesh stays clear of the convex die interior (beyond
        // the intentional top contact penetration).
        let allowed_pen = fin.penetration_mm + 0.25;
        for &v in &fin_mesh.vertices {
            let p = Vec3::from_array(v);
            let signed = planes
                .iter()
                .map(|&(n, d)| n.dot(p) - d)
                .fold(f32::NEG_INFINITY, f32::max);
            assert!(
                signed >= -allowed_pen,
                "{label}: fin vertex {p:?} penetrates die by {:.2} mm",
                -signed
            );
        }
    }

    #[test]
    fn truncated_dodecahedron_edge_fins_close_across_truncated_corners() {
        let phi = (1.0 + 5.0_f32.sqrt()) * 0.5;
        let inv = 1.0 / phi;
        let inradius = 7.65_f32;
        let r_circum = inradius / ((5.0 + 2.0 * 5.0_f32.sqrt()) / 15.0).sqrt();
        let d_trunc = r_circum * (1.0 - 0.095);

        let mut raw_planes: Vec<(Vec3, f32)> = Vec::with_capacity(32);
        for s1 in [-1.0_f32, 1.0] {
            for s2 in [-1.0_f32, 1.0] {
                raw_planes.push((Vec3::new(0.0, s1 * phi, s2).normalize(), inradius));
                raw_planes.push((Vec3::new(s1 * phi, s2, 0.0).normalize(), inradius));
                raw_planes.push((Vec3::new(s2, 0.0, s1 * phi).normalize(), inradius));
            }
        }
        for sx in [-1.0_f32, 1.0] {
            for sy in [-1.0_f32, 1.0] {
                for sz in [-1.0_f32, 1.0] {
                    raw_planes.push((Vec3::new(sx, sy, sz).normalize(), d_trunc));
                }
            }
        }
        for s1 in [-1.0_f32, 1.0] {
            for s2 in [-1.0_f32, 1.0] {
                raw_planes.push((Vec3::new(0.0, s1 * inv, s2 * phi).normalize(), d_trunc));
                raw_planes.push((Vec3::new(s1 * inv, s2 * phi, 0.0).normalize(), d_trunc));
                raw_planes.push((Vec3::new(s2 * phi, 0.0, s1 * inv).normalize(), d_trunc));
            }
        }

        // Rest flat on one decagon face, lifted 5 mm above the bed.
        let rot = glam::Quat::from_rotation_arc(Vec3::new(0.0, phi, -1.0).normalize(), -Vec3::Z);
        let shift = Vec3::new(0.0, 0.0, 5.0 + inradius);
        let planes: Vec<(Vec3, f32)> = raw_planes
            .into_iter()
            .map(|(n, d)| {
                let nr = (rot * n).normalize();
                (nr, d + nr.dot(shift))
            })
            .collect();
        let die = convex_mesh_from_planes(&planes);
        let h = die.health();
        assert!(h.closed() && h.flipped == 0, "truncated d12: {h:?}");

        let fin = super::super::EdgeFin {
            enabled: true,
            ..Default::default()
        };
        assert_lowest_fin_ring_closed_and_clear("truncated d12", &die, &planes, &fin);
    }

    #[test]
    fn chamfered_cube_edge_fins_close_across_chamfered_corners() {
        let half = 8.0_f32;
        let corner_cut = 3.0_f32;
        let d_corner = (3.0 * half - corner_cut) / 3.0_f32.sqrt();
        let shift = Vec3::new(0.0, 0.0, 5.0 + half);

        let mut raw_planes = vec![
            (Vec3::X, half),
            (-Vec3::X, half),
            (Vec3::Y, half),
            (-Vec3::Y, half),
            (Vec3::Z, half),
            (-Vec3::Z, half),
        ];
        for sx in [-1.0_f32, 1.0] {
            for sy in [-1.0_f32, 1.0] {
                for sz in [-1.0_f32, 1.0] {
                    raw_planes.push((Vec3::new(sx, sy, sz).normalize(), d_corner));
                }
            }
        }
        let planes: Vec<(Vec3, f32)> = raw_planes
            .into_iter()
            .map(|(n, d)| (n, d + n.dot(shift)))
            .collect();
        let die = convex_mesh_from_planes(&planes);
        let h = die.health();
        assert!(h.closed() && h.flipped == 0, "chamfered cube: {h:?}");

        let fin = super::super::EdgeFin {
            enabled: true,
            ..Default::default()
        };
        assert_lowest_fin_ring_closed_and_clear("chamfered cube", &die, &planes, &fin);
    }
}
