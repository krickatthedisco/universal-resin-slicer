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
use glam::Vec3;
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
        // Weld on a 0.1 µm grid: STL files repeat every corner per triangle.
        let q = 1.0e4f32;
        let mut map: HashMap<[i64; 3], u32> = HashMap::with_capacity(mesh.vertices.len());
        let mut remap = Vec::with_capacity(mesh.vertices.len());
        let mut verts = Vec::new();
        for v in &mesh.vertices {
            let key = [
                (v[0] * q).round() as i64,
                (v[1] * q).round() as i64,
                (v[2] * q).round() as i64,
            ];
            let id = *map.entry(key).or_insert_with(|| {
                verts.push(Vec3::from_array(*v));
                (verts.len() - 1) as u32
            });
            remap.push(id);
        }
        let mut tris = Vec::with_capacity(mesh.indices.len() / 3);
        for t in mesh.indices.chunks_exact(3) {
            let (Some(&a), Some(&b), Some(&c)) = (
                remap.get(t[0] as usize),
                remap.get(t[1] as usize),
                remap.get(t[2] as usize),
            ) else {
                continue;
            };
            if a == b || b == c || a == c {
                continue;
            }
            tris.push([a, b, c]);
        }
        let mut normals = Vec::with_capacity(tris.len());
        let mut areas = Vec::with_capacity(tris.len());
        for t in &tris {
            let a = verts[t[0] as usize];
            let b = verts[t[1] as usize];
            let c = verts[t[2] as usize];
            let n = (b - a).cross(c - a);
            let len = n.length();
            areas.push(len * 0.5);
            normals.push(if len > 1e-12 { n / len } else { Vec3::ZERO });
        }
        // Edge -> (first face, slot); a second face links both ways, a third
        // makes the edge non-manifold and cuts it.
        let mut edges: HashMap<(u32, u32), (u32, u8, u32)> = HashMap::with_capacity(tris.len() * 2);
        let mut adj = vec![[NONE; 3]; tris.len()];
        for (f, t) in tris.iter().enumerate() {
            for k in 0..3 {
                let u = t[k];
                let v = t[(k + 1) % 3];
                let key = (u.min(v), u.max(v));
                match edges.get_mut(&key) {
                    None => {
                        edges.insert(key, (f as u32, k as u8, 1));
                    }
                    Some(entry) => {
                        entry.2 += 1;
                        if entry.2 == 2 {
                            adj[f][k] = entry.0;
                            adj[entry.0 as usize][entry.1 as usize] = f as u32;
                        } else {
                            let (g, gk) = (entry.0 as usize, entry.1 as usize);
                            let other = adj[g][gk];
                            adj[g][gk] = NONE;
                            if other != NONE {
                                for slot in adj[other as usize].iter_mut() {
                                    if *slot == g as u32 {
                                        *slot = NONE;
                                    }
                                }
                            }
                        }
                    }
                }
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

/// Every place the model wants a tip, before any thinning.
pub fn candidates(topo: &Topology, style: &SupportStyle, bed_z: f32) -> Vec<Spot> {
    let style = style.sanitized();
    let spacing = style.spacing_mm;
    let floor = bed_z + 0.05;
    let mut out = Vec::new();
    if topo.tris.is_empty() {
        return out;
    }

    // Islands: local minima of height whose surface faces down. Flat
    // bottoms are plateaus of equal height, so flood those first.
    let (start, list) = topo.vertex_neighbours();
    let vnormals = topo.vertex_normals();
    let eps = 1.0e-3f32;
    let mut seen = vec![false; topo.verts.len()];
    let mut stack = Vec::new();
    let mut plateau = Vec::new();
    for v0 in 0..topo.verts.len() {
        if seen[v0] || start[v0] == start[v0 + 1] {
            continue;
        }
        let z0 = topo.verts[v0].z;
        // Cheap reject: any lower neighbour means this is not a minimum.
        let nb = &list[start[v0] as usize..start[v0 + 1] as usize];
        if nb.iter().any(|&u| topo.verts[u as usize].z < z0 - eps) {
            continue;
        }
        plateau.clear();
        stack.clear();
        stack.push(v0 as u32);
        seen[v0] = true;
        let mut minimum = true;
        while let Some(v) = stack.pop() {
            plateau.push(v);
            for &u in &list[start[v as usize] as usize..start[v as usize + 1] as usize] {
                let zu = topo.verts[u as usize].z;
                if (zu - z0).abs() <= eps {
                    if !seen[u as usize] {
                        seen[u as usize] = true;
                        stack.push(u);
                    }
                } else if zu < z0 {
                    minimum = false;
                }
            }
        }
        if !minimum || z0 <= floor {
            continue;
        }
        let mut n = Vec3::ZERO;
        let mut centroid = Vec3::ZERO;
        for &v in &plateau {
            n += vnormals[v as usize];
            centroid += topo.verts[v as usize];
        }
        let n = n.normalize_or_zero();
        if n.z > -0.05 {
            // The floor of a pit on an upper surface: a hole begins here, not resin.
            continue;
        }
        centroid /= plateau.len() as f32;
        let pick = plateau
            .iter()
            .copied()
            .min_by(|a, b| {
                let da = (topo.verts[*a as usize] - centroid).length_squared();
                let db = (topo.verts[*b as usize] - centroid).length_squared();
                da.total_cmp(&db)
            })
            .unwrap_or(v0 as u32);
        // Every separate minimum starts its own region in mid-air, so only a
        // tip practically on top of it makes it redundant.
        out.push(Spot {
            pos: topo.verts[pick as usize],
            normal: n,
            reason: Reason::Island,
            radius: (spacing * 0.2).clamp(0.5, 1.0),
        });
    }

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
            if nf.z > 0.1 || ng.z > 0.1 || (nf + ng).z > -0.04 {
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
            push_along(&mut out, u, v, gap * 0.35, gap, normal, Reason::Ridge);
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
    for f0 in 0..topo.tris.len() {
        if !needs[f0] || comp[f0] != NONE {
            continue;
        }
        comp[f0] = next_comp;
        queue.clear();
        queue.push(f0 as u32);
        rims.clear();
        let mut lowest: Option<(f32, Vec3, Vec3)> = None;
        let mut qi = 0;
        while qi < queue.len() {
            let f = queue[qi] as usize;
            qi += 1;
            let t = topo.tris[f];
            for &i in &t {
                let p = topo.verts[i as usize];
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
        // Every overhang, however small, gets its lowest point offered.
        if let Some((_, p, n)) = lowest {
            rims.push(Spot {
                pos: p,
                normal: n,
                reason: Reason::Rim,
                radius: spacing * 0.5,
            });
        }
        out.extend(rims.iter().filter(|s| !held.holds(next_comp, s.pos)));
        next_comp += 1;
    }
    // Area samples: stratified on each face, enough that the disk pass can
    // reach its spacing without holes.
    for (f, t) in topo.tris.iter().enumerate() {
        if !needs[f] {
            continue;
        }
        let s = face_spacing(topo.normals[f], &style);
        let want = topo.areas[f] / (s * s) * 6.0;
        let n = (want.ceil() as usize).clamp(1, 20_000);
        let a = topo.verts[t[0] as usize];
        let b = topo.verts[t[1] as usize];
        let c = topo.verts[t[2] as usize];
        let mut seed = (f as u32).wrapping_mul(2_654_435_761).wrapping_add(12_345);
        for _ in 0..n {
            let mut u = rand01(&mut seed);
            let mut v = rand01(&mut seed);
            if u + v > 1.0 {
                u = 1.0 - u;
                v = 1.0 - v;
            }
            let pos = a + (b - a) * u + (c - a) * v;
            if held.holds(comp[f], pos) {
                continue;
            }
            out.push(Spot {
                pos,
                normal: topo.normals[f],
                reason: Reason::Surface,
                radius: s,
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
                            self.cells.entry(k).or_default().push((overhang, u, v));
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

/// Thin `spots` to the ones not already covered by `existing` tips or by
/// each other, most important first. Returns the spots to add.
/// Drops spots on faces that the mesh itself covers from below: the inside
/// faces where two bodies of one file touch (a post under a beam, a part
/// resting on a base), slots thinner than `gap`, and faces buried inside
/// another body of the same file (the part of an arm inside the torso it
/// passes through, a sword's grip inside a fist). Nothing can be printed
/// there and nothing needs to be.
pub fn drop_buried(spots: Vec<Spot>, bvh: &Bvh, gap: f32) -> Vec<Spot> {
    use rayon::prelude::*;
    spots
        .into_par_iter()
        .filter(|s| {
            let n = s.normal.normalize_or_zero();
            if n == Vec3::ZERO {
                return true;
            }
            // Start just inside, so a face lying exactly on this one is seen.
            let back = 0.01;
            let mut hits = Vec::new();
            bvh.ray_all(s.pos - n * back, n, back + gap, &mut hits);
            if hits.iter().any(|h| h.normal.dot(n) < -0.2) {
                return false;
            }
            // Just outside this face, but inside the solid: buried.
            !bvh.inside_wound(s.pos + n * gap.max(0.05))
        })
        .collect()
}

pub fn select(spots: &[Spot], existing: &[Vec3]) -> Vec<Spot> {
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
        if clear {
            grid.entry((cx, cy, cz)).or_default().push(s.pos);
            out.push(s);
        }
    }
    out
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
        let spots = candidates(&topo, &style, 0.0);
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
        assert!(select(&candidates(&topo, &style, 0.0), &[]).is_empty());
        let lifted = box_mesh([0.0, 0.0, 5.0], [20.0, 10.0, 10.0]);
        let topo = Topology::build(&lifted);
        let picked = select(&candidates(&topo, &style, 0.0), &[]);
        // 200 mm² at 3 mm spacing wants a couple of dozen tips, all on the floor.
        assert!(picked.len() >= 12 && picked.len() <= 60, "{}", picked.len());
        assert!(picked.iter().all(|s| (s.pos.z - 5.0).abs() < 1e-3));
        // Corners and rims are covered.
        assert!(picked.iter().any(|s| s.pos.x < 1.6 && s.pos.y < 1.6));
        assert!(picked.iter().any(|s| s.pos.x > 18.4 && s.pos.y > 8.4));
        // Tips already there count.
        let existing: Vec<Vec3> = picked.iter().map(|s| s.pos).collect();
        assert!(select(&candidates(&topo, &style, 0.0), &existing).is_empty());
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
        let spots = candidates(&topo, &style, 0.0);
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
        select(&candidates(&topo, &style, 0.0), &[])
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
}
