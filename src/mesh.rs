//! Triangle meshes, STL/OBJ import, and a few built-in calibration shapes.

mod ply;
mod three_mf;

use anyhow::{Context, Result, anyhow, bail, ensure};
use rayon::prelude::*;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;

/// What [`Mesh::orient`] found and fixed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Health {
    /// Edges with a face on one side only: holes in the surface.
    pub open_edges: usize,
    /// Edges shared by three or more faces.
    pub nonmanifold_edges: usize,
    /// Faces turned to match their neighbours (or, from [`Mesh::health`],
    /// edges whose two faces disagree).
    pub flipped: usize,
    /// Zero-area and repeated faces that were dropped.
    pub removed: usize,
    pub shells: usize,
    /// Holes in the surface that [`Mesh::repair`] closed.
    pub closed_holes: usize,
}

impl Health {
    /// Every edge joins exactly two faces.
    pub fn closed(&self) -> bool {
        self.open_edges == 0 && self.nonmanifold_edges == 0
    }

    /// Wound one way throughout, with no more than a few cracks for the
    /// slicer to bridge: safe for the non-zero fill. `edges` is the number
    /// of edges in the mesh, about one and a half per face.
    pub fn fills_by_winding(&self, edges: usize) -> bool {
        self.flipped == 0 && self.open_edges <= (edges / 400).max(64)
    }
}

/// Faces [`Mesh::drop_bad_faces`] took out, by kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Dropped {
    /// Zero area, two corners the same, or a corner that is not there.
    /// Those that held the surface closed were mended instead of dropped.
    pub broken: usize,
    /// Extra copies of a face, wound the same way.
    pub repeated: usize,
    /// Faces of internal walls: a face and its copy wound the other way.
    pub walls: usize,
}

/// One side of one face: the undirected edge as `lo << 32 | hi`, and the
/// face and side packed as `face << 2 | side`.
#[derive(Clone, Copy)]
struct EdgeRef {
    key: u64,
    face_side: u32,
}

impl EdgeRef {
    fn face(self) -> u32 {
        self.face_side >> 2
    }
    fn side(self) -> usize {
        (self.face_side & 3) as usize
    }
}

/// Möller–Trumbore, front or back face, hits strictly ahead of `o`.
fn ray_hits_triangle(o: [f32; 3], d: [f32; 3], a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> bool {
    let sub = |p: [f32; 3], q: [f32; 3]| [p[0] - q[0], p[1] - q[1], p[2] - q[2]];
    let cross = |p: [f32; 3], q: [f32; 3]| {
        [
            p[1] * q[2] - p[2] * q[1],
            p[2] * q[0] - p[0] * q[2],
            p[0] * q[1] - p[1] * q[0],
        ]
    };
    let dot = |p: [f32; 3], q: [f32; 3]| p[0] * q[0] + p[1] * q[1] + p[2] * q[2];
    let e1 = sub(b, a);
    let e2 = sub(c, a);
    let pv = cross(d, e2);
    let det = dot(e1, pv);
    if det.abs() < 1e-12 {
        return false;
    }
    let inv = 1.0 / det;
    let tv = sub(o, a);
    let u = dot(tv, pv) * inv;
    if !(0.0..=1.0).contains(&u) {
        return false;
    }
    let qv = cross(tv, e1);
    let v = dot(d, qv) * inv;
    if v < 0.0 || u + v > 1.0 {
        return false;
    }
    dot(e2, qv) * inv > 1e-6
}

#[derive(Clone, Debug, Default)]
pub struct Mesh {
    pub vertices: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
}

impl Mesh {
    pub fn triangle_count(&self) -> usize {
        self.indices.len() / 3
    }

    pub fn bounds(&self) -> Option<([f32; 3], [f32; 3])> {
        let mut iter = self.vertices.iter();
        let first = *iter.next()?;
        let mut min = first;
        let mut max = first;
        for v in iter {
            for a in 0..3 {
                min[a] = min[a].min(v[a]);
                max[a] = max[a].max(v[a]);
            }
        }
        Some((min, max))
    }

    pub fn signed_volume_mm3(&self) -> f32 {
        // Summed in double precision: on a big mesh far from the origin the
        // terms are large and nearly cancel.
        let mut acc = 0.0f64;
        for tri in self.indices.chunks_exact(3) {
            let a = self.vertices[tri[0] as usize].map(f64::from);
            let b = self.vertices[tri[1] as usize].map(f64::from);
            let c = self.vertices[tri[2] as usize].map(f64::from);
            acc += a[0] * (b[1] * c[2] - b[2] * c[1]) - a[1] * (b[0] * c[2] - b[2] * c[0])
                + a[2] * (b[0] * c[1] - b[1] * c[0]);
        }
        (acc / 6.0) as f32
    }

    pub fn volume_mm3(&self) -> f32 {
        self.signed_volume_mm3().abs()
    }

    /// Weld duplicate corners, then wind every shell outward.
    pub fn repair(&mut self) -> Health {
        self.weld(1e-4);
        // Wound one way first, so each hole's rim runs one way round.
        self.orient();
        let closed_holes = self.close_holes();
        Health {
            closed_holes,
            ..self.orient()
        }
    }

    /// Closes each hole in the surface: a loop of edges with a face on one
    /// side only gets a fan of faces from the middle of the loop, wound to
    /// match the faces round it. Returns how many holes were closed.
    pub fn close_holes(&mut self) -> usize {
        let edges = self.sorted_edges();
        // Edges with one face, as that face runs them.
        let mut rim: Vec<(u32, u32)> = Vec::new();
        let mut i = 0;
        while i < edges.len() {
            let mut j = i + 1;
            while j < edges.len() && edges[j].key == edges[i].key {
                j += 1;
            }
            if j - i == 1 {
                let e = edges[i];
                let f = e.face() as usize;
                let t = &self.indices[f * 3..f * 3 + 3];
                rim.push((t[e.side()], t[(e.side() + 1) % 3]));
            }
            i = j;
        }
        if rim.is_empty() {
            return 0;
        }
        let mut leaving: HashMap<u32, Vec<usize>> = HashMap::new();
        for (k, &(a, _)) in rim.iter().enumerate() {
            leaving.entry(a).or_default().push(k);
        }
        let mut used = vec![false; rim.len()];
        let mut closed = 0;
        for start in 0..rim.len() {
            if used[start] {
                continue;
            }
            used[start] = true;
            let (first, mut at) = rim[start];
            let mut ring = vec![first];
            let mut whole = false;
            for _ in 0..rim.len() {
                if at == first {
                    whole = true;
                    break;
                }
                ring.push(at);
                let Some(next) = leaving
                    .get(&at)
                    .and_then(|out| out.iter().copied().find(|&k| !used[k]))
                else {
                    break;
                };
                used[next] = true;
                at = rim[next].1;
            }
            if !whole || ring.len() < 3 {
                continue;
            }
            // The rim runs as the faces beside it do; the new faces run it
            // the other way.
            if ring.len() == 3 {
                self.indices.extend([ring[2], ring[1], ring[0]]);
            } else {
                let mut mid = [0.0f64; 3];
                for &v in &ring {
                    for (m, c) in mid.iter_mut().zip(self.vertices[v as usize]) {
                        *m += f64::from(c);
                    }
                }
                let n = ring.len() as f64;
                let centre = self.vertices.len() as u32;
                self.vertices.push(mid.map(|m| (m / n) as f32));
                for k in 0..ring.len() {
                    let (p, q) = (ring[k], ring[(k + 1) % ring.len()]);
                    self.indices.extend([q, p, centre]);
                }
            }
            closed += 1;
        }
        closed
    }

    /// Make every shell wind one way, outward, so the slicer can fill it
    /// with the non-zero rule: overlapping bodies then print as one solid
    /// instead of cancelling, and a few flipped faces in a sculpt no longer
    /// open stripes in a layer.
    ///
    /// Faces are joined across edges that exactly two faces share. Inside
    /// one shell the winding most faces already had wins. A shell that is
    /// not inside another is turned to face out; a shell inside another
    /// keeps its winding relative to it, so a cavity stays a cavity.
    /// Zero-area faces and repeated faces are dropped; a face repeated with
    /// the opposite winding is an internal wall, and both copies go.
    pub fn orient(&mut self) -> Health {
        let mut health = Health::default();
        let n_before = self.indices.len() / 3;
        self.drop_bad_faces();
        health.removed = n_before - self.indices.len() / 3;
        let n = self.indices.len() / 3;
        if n == 0 {
            return health;
        }
        let edges = self.sorted_edges();
        // Neighbour across each side of each face, when exactly two faces
        // share that edge.
        let mut across: Vec<[u32; 3]> = vec![[u32::MAX; 3]; n];
        let mut i = 0;
        while i < edges.len() {
            let mut j = i + 1;
            while j < edges.len() && edges[j].key == edges[i].key {
                j += 1;
            }
            match j - i {
                1 => health.open_edges += 1,
                2 => {
                    let (a, b) = (edges[i], edges[i + 1]);
                    across[a.face() as usize][a.side()] = b.face();
                    across[b.face() as usize][b.side()] = a.face();
                }
                _ => health.nonmanifold_edges += 1,
            }
            i = j;
        }
        // Which faces to turn so neighbours agree, decided patch by patch:
        // see [`Mesh::agreeing_turns`].
        let mut flip = self.agreeing_turns(&across);
        // Walk each shell from a seed face.
        let mut shell = vec![u32::MAX; n];
        let mut shells: Vec<Vec<u32>> = Vec::new();
        let mut queue = Vec::new();
        for seed in 0..n {
            if shell[seed] != u32::MAX {
                continue;
            }
            let id = shells.len() as u32;
            shell[seed] = id;
            queue.clear();
            queue.push(seed as u32);
            let mut members = Vec::new();
            while let Some(f) = queue.pop() {
                let f = f as usize;
                members.push(f as u32);
                for &g in &across[f] {
                    if g != u32::MAX && shell[g as usize] == u32::MAX {
                        shell[g as usize] = id;
                        queue.push(g);
                    }
                }
            }
            // Keep the winding most faces of this shell came with.
            let turned = members.iter().filter(|&&f| flip[f as usize]).count();
            if turned * 2 > members.len() {
                for &f in &members {
                    flip[f as usize] = !flip[f as usize];
                }
            }
            shells.push(members);
        }
        health.shells = shells.len();
        for (f, turn) in flip.iter().enumerate() {
            if *turn {
                self.indices.swap(f * 3 + 1, f * 3 + 2);
                health.flipped += 1;
            }
        }
        // Outermost shells face out. A nested shell turns with its container.
        let volumes: Vec<f32> = shells.iter().map(|m| self.shell_volume(m)).collect();
        let parents = self.shell_parents(&shells);
        let mut turn_shell = vec![false; shells.len()];
        let mut order: Vec<usize> = (0..shells.len()).collect();
        // Parents before children: a parent always encloses more volume.
        order.sort_by(|&a, &b| volumes[b].abs().total_cmp(&volumes[a].abs()));
        for &s in &order {
            turn_shell[s] = match parents[s] {
                None => volumes[s] < 0.0,
                Some(p) => turn_shell[p],
            };
        }
        for (s, members) in shells.iter().enumerate() {
            if turn_shell[s] {
                for &f in members {
                    self.indices.swap(f as usize * 3 + 1, f as usize * 3 + 2);
                }
            }
        }
        health
    }

    /// Edge soundness without changing anything.
    pub fn health(&self) -> Health {
        let mut health = Health::default();
        let edges = self.sorted_edges();
        let mut i = 0;
        while i < edges.len() {
            let mut j = i + 1;
            while j < edges.len() && edges[j].key == edges[i].key {
                j += 1;
            }
            match j - i {
                1 => health.open_edges += 1,
                2 => {
                    // Two faces must run the shared edge in opposite directions.
                    if self.forward(edges[i]) == self.forward(edges[i + 1]) {
                        health.flipped += 1;
                    }
                }
                _ => health.nonmanifold_edges += 1,
            }
            i = j;
        }
        health
    }

    /// Drops faces with no area, extra copies of a face, and internal walls
    /// (a face repeated with the opposite winding, both copies). A face with
    /// no area that still holds the surface closed is mended away instead,
    /// so taking it out leaves no hole: see [`Mesh::mend_slivers`].
    pub(crate) fn drop_bad_faces(&mut self) -> Dropped {
        let nv = self.vertices.len() as u32;
        let before = self.indices.len() / 3;
        let mended = self.mend_slivers();
        let tris: Vec<[u32; 3]> = self
            .indices
            .par_chunks_exact(3)
            .map(|t| [t[0], t[1], t[2]])
            .filter(|&[a, b, c]| {
                a != b
                    && b != c
                    && a != c
                    && a < nv
                    && b < nv
                    && c < nv
                    && !flat_face(&self.vertices, [a, b, c])
            })
            .collect();
        let mut dropped = Dropped {
            broken: (before - tris.len()).max(mended),
            ..Dropped::default()
        };
        // Repeated corner sets sort next to each other, the first in the
        // file leading.
        let mut order: Vec<([u32; 3], u32)> = tris
            .par_iter()
            .enumerate()
            .map(|(i, &t)| {
                let mut key = t;
                key.sort_unstable();
                (key, i as u32)
            })
            .collect();
        order.par_sort_unstable();
        let mut keep = vec![true; tris.len()];
        for run in order
            .chunk_by(|a, b| a.0 == b.0)
            .filter(|run| run.len() > 1)
        {
            // Copies that wind the same way are one face. A pair that winds
            // opposite ways is a wall between two bodies: drop it.
            let first = tris[run[0].1 as usize];
            let rot = [
                [first[0], first[1], first[2]],
                [first[1], first[2], first[0]],
                [first[2], first[0], first[1]],
            ];
            let same = run[1..]
                .iter()
                .filter(|&&(_, k)| rot.contains(&tris[k as usize]))
                .count();
            let other = run.len() - 1 - same;
            for &(_, k) in &run[1..] {
                keep[k as usize] = false;
            }
            if other > 0 {
                keep[run[0].1 as usize] = false;
                dropped.walls += run.len();
            } else {
                dropped.repeated += run.len() - 1;
            }
        }
        self.indices = tris
            .iter()
            .zip(&keep)
            .filter(|(_, k)| **k)
            .flat_map(|(t, _)| *t)
            .collect();
        dropped
    }

    /// Takes out faces with no area without opening the surface. Where a
    /// face's corner lies on its own far edge (a cap), the face across
    /// that edge is split at the corner and the cap goes; where two of its
    /// corners sit in one place (a needle), they become one corner, and the
    /// needle and the face across the short edge fold away. Returns how
    /// many faces were mended.
    fn mend_slivers(&mut self) -> usize {
        let nv = self.vertices.len() as u32;
        if self.indices.iter().any(|&i| i >= nv) {
            return 0;
        }
        let mut mended = 0;
        for _ in 0..6 {
            let faces = self.indices.len() / 3;
            let flat: Vec<usize> = (0..faces)
                .into_par_iter()
                .filter(|&f| {
                    let t = [
                        self.indices[f * 3],
                        self.indices[f * 3 + 1],
                        self.indices[f * 3 + 2],
                    ];
                    t[0] != t[1] && t[1] != t[2] && t[0] != t[2] && flat_face(&self.vertices, t)
                })
                .collect();
            if flat.is_empty() {
                break;
            }
            let point = |v: u32| {
                let p = self.vertices[v as usize];
                [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])]
            };
            let length = |a: u32, b: u32| {
                let (p, q) = (point(a), point(b));
                ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2)).sqrt()
            };
            let key = |a: u32, b: u32| (a.min(b), a.max(b));
            // The faces on each sliver's longest edge.
            let mut across: HashMap<(u32, u32), Vec<u32>> = HashMap::new();
            for &f in &flat {
                let t = &self.indices[f * 3..f * 3 + 3];
                let k = (0..3)
                    .max_by(|&i, &j| {
                        length(t[i], t[(i + 1) % 3]).total_cmp(&length(t[j], t[(j + 1) % 3]))
                    })
                    .unwrap_or(0);
                across.insert(key(t[k], t[(k + 1) % 3]), Vec::new());
            }
            for (f, t) in self.indices.chunks_exact(3).enumerate() {
                for k in 0..3 {
                    if let Some(list) = across.get_mut(&key(t[k], t[(k + 1) % 3])) {
                        list.push(f as u32);
                    }
                }
            }
            let mut is_flat = vec![false; faces];
            for &f in &flat {
                is_flat[f] = true;
            }
            let mut busy = vec![false; faces];
            let mut merge: Vec<u32> = (0..nv).collect();
            let find = |merge: &mut Vec<u32>, mut v: u32| {
                while merge[v as usize] != v {
                    let up = merge[merge[v as usize] as usize];
                    merge[v as usize] = up;
                    v = up;
                }
                v
            };
            let mut changed = false;
            for &f in &flat {
                if busy[f] {
                    continue;
                }
                let t = [
                    self.indices[f * 3],
                    self.indices[f * 3 + 1],
                    self.indices[f * 3 + 2],
                ];
                let lens = [0, 1, 2].map(|k| length(t[k], t[(k + 1) % 3]));
                let long = (0..3)
                    .max_by(|&i, &j| lens[i].total_cmp(&lens[j]))
                    .unwrap_or(0);
                let short = (0..3)
                    .min_by(|&i, &j| lens[i].total_cmp(&lens[j]))
                    .unwrap_or(0);
                if lens[short] <= 1e-6 * lens[long] {
                    // A needle: its short edge's ends become one corner.
                    let (u, v) = (
                        find(&mut merge, t[short]),
                        find(&mut merge, t[(short + 1) % 3]),
                    );
                    if u != v {
                        merge[v as usize] = u;
                        busy[f] = true;
                        changed = true;
                        mended += 1;
                    }
                    continue;
                }
                // A cap: its corner `b` lies on the edge x–y.
                let (x, y, b) = (t[long], t[(long + 1) % 3], t[(long + 2) % 3]);
                let Some(list) = across.get(&key(x, y)) else {
                    continue;
                };
                let [g, h] = list.as_slice() else {
                    continue;
                };
                let g = if *g as usize == f { *h } else { *g } as usize;
                if g == f || busy[g] || is_flat[g] {
                    continue;
                }
                let tg = [
                    self.indices[g * 3],
                    self.indices[g * 3 + 1],
                    self.indices[g * 3 + 2],
                ];
                // The face across, as p → q → d with {p, q} = {x, y}.
                let Some(k) = (0..3).find(|&k| {
                    let (p, q) = (tg[k], tg[(k + 1) % 3]);
                    key(p, q) == key(x, y)
                }) else {
                    continue;
                };
                let (p, q, d) = (tg[k], tg[(k + 1) % 3], tg[(k + 2) % 3]);
                if d == b {
                    continue;
                }
                self.indices[g * 3..g * 3 + 3].copy_from_slice(&[p, b, d]);
                self.indices[f * 3..f * 3 + 3].copy_from_slice(&[b, q, d]);
                busy[f] = true;
                busy[g] = true;
                changed = true;
                mended += 1;
            }
            if !changed {
                break;
            }
            for i in 0..self.indices.len() {
                self.indices[i] = find(&mut merge, self.indices[i]);
            }
        }
        mended
    }

    fn sorted_edges(&self) -> Vec<EdgeRef> {
        let mut edges: Vec<EdgeRef> = Vec::with_capacity(self.indices.len());
        for (f, t) in self.indices.chunks_exact(3).enumerate() {
            for side in 0..3 {
                let u = t[side];
                let v = t[(side + 1) % 3];
                let (lo, hi) = if u < v { (u, v) } else { (v, u) };
                edges.push(EdgeRef {
                    key: (lo as u64) << 32 | hi as u64,
                    face_side: (f as u32) << 2 | side as u32,
                });
            }
        }
        edges.par_sort_unstable_by_key(|e| e.key);
        edges
    }

    /// The face runs this edge from its lower vertex index to the higher.
    fn forward(&self, e: EdgeRef) -> bool {
        let f = e.face() as usize;
        let t = &self.indices[f * 3..f * 3 + 3];
        t[e.side()] < t[(e.side() + 1) % 3]
    }

    /// The `side`th edge of face `f` as it runs once `flip` is applied.
    fn side(&self, f: usize, side: usize, flip: bool) -> (u32, u32) {
        let t = &self.indices[f * 3..f * 3 + 3];
        let (u, v) = (t[side], t[(side + 1) % 3]);
        if flip { (v, u) } else { (u, v) }
    }

    /// Face `g`, as stored, has the directed edge `u → v`.
    /// Which faces to turn so that faces sharing an edge agree on which way
    /// they face, given each face's neighbour across each side.
    ///
    /// The file's own winding is trusted where it already agrees: faces
    /// joined by edges they run opposite ways make one patch, which turns or
    /// stays as a whole. Between patches, every edge they disagree on says
    /// one of the two should turn. The biggest patch of each shell stays as
    /// the file has it; then each patch beside those decided, biggest first,
    /// turns if most of its border with them says so. So a few stray faces
    /// follow the surface round them, and a stray join between two surfaces,
    /// such as an outer skin welded to the wall of its hollow where they
    /// touch, is outvoted by the rest of the border, rather than turning a
    /// whole surface because a walk from face to face happened to reach it
    /// that way first. Where every edge can agree, as on any sound mesh,
    /// this is the one way to make them agree.
    fn agreeing_turns(&self, across: &[[u32; 3]]) -> Vec<bool> {
        fn root(parent: &mut [u32], mut x: u32) -> u32 {
            while parent[x as usize] != x {
                let up = parent[parent[x as usize] as usize];
                parent[x as usize] = up;
                x = up;
            }
            x
        }
        let n = across.len();
        // Patches: faces joined across edges they already agree on.
        let mut parent: Vec<u32> = (0..n as u32).collect();
        let mut seams: Vec<(u32, u32)> = Vec::new();
        for f in 0..n {
            for (side, &g) in across[f].iter().enumerate() {
                if g == u32::MAX || (g as usize) <= f {
                    continue;
                }
                // They agree when the shared edge runs the other way in g.
                let (u, v) = self.side(f, side, false);
                if self.has_directed_edge(g as usize, u, v) {
                    seams.push((f as u32, g));
                } else {
                    let (a, b) = (root(&mut parent, f as u32), root(&mut parent, g));
                    if a != b {
                        parent[a.max(b) as usize] = a.min(b);
                    }
                }
            }
        }
        if seams.is_empty() {
            return vec![false; n];
        }
        // Patches numbered as their first faces come, with their sizes.
        let mut patch = vec![u32::MAX; n];
        let mut number = vec![u32::MAX; n];
        let mut sizes: Vec<u64> = Vec::new();
        for f in 0..n {
            let r = root(&mut parent, f as u32) as usize;
            if number[r] == u32::MAX {
                number[r] = sizes.len() as u32;
                sizes.push(0);
            }
            patch[f] = number[r];
            sizes[number[r] as usize] += 1;
        }
        // How many edges each pair of patches disagrees on.
        let mut pairs: Vec<(u32, u32)> = seams
            .iter()
            .filter_map(|&(f, g)| {
                let (a, b) = (patch[f as usize], patch[g as usize]);
                // A patch that disagrees with itself cannot be helped.
                (a != b).then_some((a.min(b), a.max(b)))
            })
            .collect();
        pairs.sort_unstable();
        let mut beside: Vec<Vec<(u32, u64)>> = vec![Vec::new(); sizes.len()];
        for run in pairs.chunk_by(|x, y| x == y) {
            let (a, b) = run[0];
            beside[a as usize].push((b, run.len() as u64));
            beside[b as usize].push((a, run.len() as u64));
        }
        // Biggest first, the first face breaking ties.
        let key = |p: u32| (sizes[p as usize], std::cmp::Reverse(p));
        let mut order: Vec<u32> = (0..sizes.len() as u32).collect();
        order.sort_by_key(|&p| std::cmp::Reverse(key(p)));
        let mut turn: Vec<Option<bool>> = vec![None; sizes.len()];
        let mut next = std::collections::BinaryHeap::new();
        for &start in &order {
            if turn[start as usize].is_some() {
                continue;
            }
            turn[start as usize] = Some(false);
            for &(q, _) in &beside[start as usize] {
                next.push((key(q), q));
            }
            while let Some((_, q)) = next.pop() {
                if turn[q as usize].is_some() {
                    continue;
                }
                // Each disagreeing edge with a decided patch asks for the
                // opposite of what that patch did.
                let (mut yes, mut no) = (0u64, 0u64);
                for &(r, count) in &beside[q as usize] {
                    match turn[r as usize] {
                        Some(false) => yes += count,
                        Some(true) => no += count,
                        None => {}
                    }
                }
                turn[q as usize] = Some(yes > no);
                for &(r, _) in &beside[q as usize] {
                    if turn[r as usize].is_none() {
                        next.push((key(r), r));
                    }
                }
            }
        }
        patch
            .iter()
            .map(|&p| turn[p as usize].unwrap_or(false))
            .collect()
    }

    fn has_directed_edge(&self, g: usize, u: u32, v: u32) -> bool {
        let t = &self.indices[g * 3..g * 3 + 3];
        (0..3).any(|k| t[k] == u && t[(k + 1) % 3] == v)
    }

    pub(crate) fn shell_volume(&self, faces: &[u32]) -> f32 {
        let mut acc = 0.0f64;
        for &f in faces {
            let t = &self.indices[f as usize * 3..f as usize * 3 + 3];
            let a = self.vertices[t[0] as usize];
            let b = self.vertices[t[1] as usize];
            let c = self.vertices[t[2] as usize];
            acc += (a[0] as f64) * ((b[1] as f64) * (c[2] as f64) - (b[2] as f64) * (c[1] as f64))
                - (a[1] as f64) * ((b[0] as f64) * (c[2] as f64) - (b[2] as f64) * (c[0] as f64))
                + (a[2] as f64) * ((b[0] as f64) * (c[1] as f64) - (b[1] as f64) * (c[0] as f64));
        }
        (acc / 6.0) as f32
    }

    /// The smallest other shell that wholly encloses each shell, if any.
    pub(crate) fn shell_parents(&self, shells: &[Vec<u32>]) -> Vec<Option<usize>> {
        let mut parents = vec![None; shells.len()];
        if shells.len() < 2 {
            return parents;
        }
        let boxes: Vec<([f32; 3], [f32; 3])> = shells
            .iter()
            .map(|faces| {
                let mut lo = [f32::MAX; 3];
                let mut hi = [f32::MIN; 3];
                for &f in faces {
                    for k in 0..3 {
                        let v = self.vertices[self.indices[f as usize * 3 + k] as usize];
                        for a in 0..3 {
                            lo[a] = lo[a].min(v[a]);
                            hi[a] = hi[a].max(v[a]);
                        }
                    }
                }
                (lo, hi)
            })
            .collect();
        let size =
            |b: &([f32; 3], [f32; 3])| (b.1[0] - b.0[0]) * (b.1[1] - b.0[1]) * (b.1[2] - b.0[2]);
        // Too many shells (a scan in fragments) would make this quadratic;
        // fragments that big are left as they are.
        if shells.len() > 400 {
            return parents;
        }
        for s in 0..shells.len() {
            let probes = self.shell_probes(&shells[s]);
            let mut best: Option<(f32, usize)> = None;
            for t in 0..shells.len() {
                if t == s {
                    continue;
                }
                let (lo, hi) = boxes[t];
                let (slo, shi) = boxes[s];
                if (0..3).any(|a| slo[a] < lo[a] || shi[a] > hi[a]) {
                    continue;
                }
                if !self.inside_all(&probes, &shells[t]) {
                    continue;
                }
                let sz = size(&boxes[t]);
                if best.is_none_or(|(b, _)| sz < b) {
                    best = Some((sz, t));
                }
            }
            parents[s] = best.map(|(_, t)| t);
        }
        parents
    }

    /// A few corners of a shell, spread over its faces.
    fn shell_probes(&self, faces: &[u32]) -> Vec<[f32; 3]> {
        let step = (faces.len() / 5).max(1);
        faces
            .iter()
            .step_by(step)
            .take(5)
            .map(|&f| {
                let t = &self.indices[f as usize * 3..f as usize * 3 + 3];
                let a = self.vertices[t[0] as usize];
                let b = self.vertices[t[1] as usize];
                let c = self.vertices[t[2] as usize];
                [
                    (a[0] + b[0] + c[0]) / 3.0,
                    (a[1] + b[1] + c[1]) / 3.0,
                    (a[2] + b[2] + c[2]) / 3.0,
                ]
            })
            .collect()
    }

    /// Ray parity of `p` against one shell, along a slightly skewed axis so
    /// the ray does not run along an edge of a box-like part.
    fn inside_faces(&self, p: [f32; 3], faces: &[u32]) -> bool {
        let d = [0.000_123_f32, 0.000_371, 1.0];
        // A sculpt's main shell has millions of faces: they are counted on
        // every core.
        let crossings = faces
            .par_iter()
            .with_min_len(16_384)
            .filter(|&&f| {
                let t = &self.indices[f as usize * 3..f as usize * 3 + 3];
                let a = self.vertices[t[0] as usize];
                let b = self.vertices[t[1] as usize];
                let c = self.vertices[t[2] as usize];
                ray_hits_triangle(p, d, a, b, c)
            })
            .count();
        crossings % 2 == 1
    }

    /// Whether every probe lies inside one shell, by ray parity. The first is
    /// tried alone, as most shells it is outside end there; the rest are
    /// counted together, so a big shell's faces are read once for them all.
    fn inside_all(&self, probes: &[[f32; 3]], faces: &[u32]) -> bool {
        let Some((first, rest)) = probes.split_first() else {
            return true;
        };
        if !self.inside_faces(*first, faces) {
            return false;
        }
        if rest.is_empty() {
            return true;
        }
        let d = [0.000_123_f32, 0.000_371, 1.0];
        let counts = faces
            .par_iter()
            .with_min_len(16_384)
            .fold(
                || vec![0usize; rest.len()],
                |mut counts, &f| {
                    let t = &self.indices[f as usize * 3..f as usize * 3 + 3];
                    let a = self.vertices[t[0] as usize];
                    let b = self.vertices[t[1] as usize];
                    let c = self.vertices[t[2] as usize];
                    for (n, p) in counts.iter_mut().zip(rest) {
                        if ray_hits_triangle(*p, d, a, b, c) {
                            *n += 1;
                        }
                    }
                    counts
                },
            )
            .reduce(
                || vec![0usize; rest.len()],
                |mut sum, part| {
                    for (s, p) in sum.iter_mut().zip(part) {
                        *s += p;
                    }
                    sum
                },
            );
        counts.iter().all(|n| n % 2 == 1)
    }

    /// What every model goes through as it is opened, none of which
    /// changes its shape: corners in one place joined, broken and repeated
    /// faces taken out, parts that touch pulled apart, and faces turned to
    /// agree and face out.
    /// Refuses what a damaged file can give: a triangle short of its
    /// corners, a corner the mesh does not have, or a position that is not
    /// a number.
    pub fn ensure_sound(&self) -> Result<()> {
        ensure!(
            self.indices.len().is_multiple_of(3),
            "the file ends partway through a triangle"
        );
        let n = self.vertices.len();
        if let Some(&bad) = self.indices.iter().find(|&&i| i as usize >= n) {
            bail!(
                "a triangle uses corner {}, and the file has {n}",
                u64::from(bad) + 1
            );
        }
        ensure!(
            self.vertices.iter().flatten().all(|c| c.is_finite()),
            "a corner's position is not a number"
        );
        ensure!(
            self.vertices
                .iter()
                .flatten()
                .all(|c| c.abs() <= FARTHEST_MM),
            "a corner lies more than 10 km away · the file is damaged"
        );
        Ok(())
    }

    pub fn tidy_import(&mut self) {
        self.weld(1e-4);
        self.drop_bad_faces();
        crate::repair::untangle(self);
        self.orient();
    }

    pub fn flip_winding(&mut self) {
        for tri in self.indices.chunks_exact_mut(3) {
            tri.swap(1, 2);
        }
    }

    pub fn weld(&mut self, tolerance_mm: f32) {
        let inv = 1.0 / tolerance_mm.max(1e-6);
        let n = self.vertices.len();
        // Each corner's cell, with the corner's number to keep file order
        // within a cell, sorted on every core: the corners of one cell end
        // up side by side, the first of them in the file leading.
        let mut cells: Vec<([i32; 3], u32)> = self
            .vertices
            .par_iter()
            .enumerate()
            .map(|(i, v)| (v.map(|c| (c * inv).round() as i32), i as u32))
            .collect();
        cells.par_sort_unstable();
        let mut first = vec![0u32; n];
        for run in cells.chunk_by(|a, b| a.0 == b.0) {
            for &(_, i) in run {
                first[i as usize] = run[0].1;
            }
        }
        drop(cells);
        // New numbers in file order, as each cell's first corner comes.
        let mut new_verts = Vec::new();
        let mut remap = vec![0u32; n];
        for i in 0..n {
            let lead = first[i] as usize;
            remap[i] = if lead == i {
                new_verts.push(self.vertices[i]);
                new_verts.len() as u32 - 1
            } else {
                remap[lead]
            };
        }
        self.vertices = new_verts;
        let mut tris = Vec::with_capacity(self.indices.len());
        for tri in self.indices.chunks_exact(3) {
            let a = remap[tri[0] as usize];
            let b = remap[tri[1] as usize];
            let c = remap[tri[2] as usize];
            if a != b && b != c && a != c {
                tris.extend_from_slice(&[a, b, c]);
            }
        }
        self.indices = tris;
    }

    pub fn transformed(&self, xf: impl Fn([f32; 3]) -> [f32; 3] + Sync + Send) -> Mesh {
        let vertices = if self.vertices.len() > 20_000 {
            self.vertices.par_iter().copied().map(xf).collect()
        } else {
            self.vertices.iter().copied().map(xf).collect()
        };
        Mesh {
            vertices,
            indices: self.indices.clone(),
        }
    }

    pub fn empty() -> Self {
        Self {
            vertices: Vec::new(),
            indices: Vec::new(),
        }
    }

    pub fn append(&mut self, other: &Mesh) {
        let base = self.vertices.len() as u32;
        self.vertices.extend_from_slice(&other.vertices);
        self.indices.extend(other.indices.iter().map(|i| i + base));
    }

    pub fn translate(&mut self, delta: [f32; 3]) {
        for v in &mut self.vertices {
            v[0] += delta[0];
            v[1] += delta[1];
            v[2] += delta[2];
        }
    }

    /// Cut on the horizontal plane `z` and close both pieces across the cut.
    pub fn split_at_z(&self, z: f32) -> (Mesh, Mesh) {
        split_mesh_at_z(self, z)
    }
}

const CUT_EPS: f32 = 1e-4;

fn split_mesh_at_z(mesh: &Mesh, z: f32) -> (Mesh, Mesh) {
    let mut below = Weld::new();
    let mut above = Weld::new();
    let mut cap_edges: Vec<([f32; 3], [f32; 3])> = Vec::new();
    for tri in mesh.indices.chunks_exact(3) {
        let a = mesh.vertices[tri[0] as usize];
        let b = mesh.vertices[tri[1] as usize];
        let c = mesh.vertices[tri[2] as usize];
        if on_plane(a, z) && on_plane(b, z) && on_plane(c, z) {
            if face_normal(a, b, c)[2] >= 0.0 {
                below.add_tri(a, b, c);
            } else {
                above.add_tri(a, b, c);
            }
            continue;
        }
        let (low, edge) = clip_side(&[a, b, c], z, true);
        if low.len() >= 3 {
            below.add_poly(&low);
        }
        if let Some(edge) = edge {
            cap_edges.push(edge);
        }
        let (high, _) = clip_side(&[a, b, c], z, false);
        if high.len() >= 3 {
            above.add_poly(&high);
        }
    }
    let cap = cap_from_edges(&cap_edges, true);
    let mut cap_down = cap.clone();
    cap_down.flip_winding();
    below.mesh.append(&cap);
    above.mesh.append(&cap_down);
    (below.mesh, above.mesh)
}

fn on_plane(p: [f32; 3], z: f32) -> bool {
    (p[2] - z).abs() <= CUT_EPS
}

fn inside_side(p: [f32; 3], z: f32, keep_below: bool) -> bool {
    if keep_below {
        p[2] <= z + CUT_EPS
    } else {
        p[2] >= z - CUT_EPS
    }
}

fn plane_point(a: [f32; 3], b: [f32; 3], z: f32) -> [f32; 3] {
    let denom = b[2] - a[2];
    let t = if denom.abs() < 1e-12 {
        0.0
    } else {
        ((z - a[2]) / denom).clamp(0.0, 1.0)
    };
    [a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1]), z]
}

/// Polygon kept on one side of the plane, plus the cut edge in boundary order.
/// A straight piece between two points.
type Edge3 = ([f32; 3], [f32; 3]);

fn clip_side(poly: &[[f32; 3]], z: f32, keep_below: bool) -> (Vec<[f32; 3]>, Option<Edge3>) {
    if poly.is_empty() {
        return (Vec::new(), None);
    }
    let mut out = Vec::new();
    let mut prev = poly[poly.len() - 1];
    let mut prev_in = inside_side(prev, z, keep_below);
    for &curr in poly {
        let curr_in = inside_side(curr, z, keep_below);
        if curr_in != prev_in {
            out.push(plane_point(prev, curr, z));
        }
        if curr_in {
            out.push(curr);
        }
        prev = curr;
        prev_in = curr_in;
    }
    let mut edge = None;
    if out.len() >= 2 {
        for i in 0..out.len() {
            let p = out[i];
            let q = out[(i + 1) % out.len()];
            if on_plane(p, z) && on_plane(q, z) && (p[0] - q[0]).abs() + (p[1] - q[1]).abs() > 1e-4
            {
                edge = Some((p, q));
                break;
            }
        }
    }
    (out, edge)
}

struct Weld {
    map: HashMap<(i32, i32, i32), u32>,
    mesh: Mesh,
}

impl Weld {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            mesh: Mesh {
                vertices: Vec::new(),
                indices: Vec::new(),
            },
        }
    }

    fn add_poly(&mut self, poly: &[[f32; 3]]) {
        if poly.len() < 3 {
            return;
        }
        for i in 1..poly.len() - 1 {
            self.add_tri(poly[0], poly[i], poly[i + 1]);
        }
    }

    fn add_tri(&mut self, a: [f32; 3], b: [f32; 3], c: [f32; 3]) {
        let ia = self.vert(a);
        let ib = self.vert(b);
        let ic = self.vert(c);
        if ia != ib && ib != ic && ia != ic {
            self.mesh.indices.extend_from_slice(&[ia, ib, ic]);
        }
    }

    fn vert(&mut self, p: [f32; 3]) -> u32 {
        let key = (
            (p[0] * 1000.0).round() as i32,
            (p[1] * 1000.0).round() as i32,
            (p[2] * 1000.0).round() as i32,
        );
        if let Some(id) = self.map.get(&key) {
            return *id;
        }
        let id = self.mesh.vertices.len() as u32;
        self.map.insert(key, id);
        self.mesh.vertices.push(p);
        id
    }
}

fn cap_from_edges(segs: &[([f32; 3], [f32; 3])], normal_up: bool) -> Mesh {
    let loops = stitch_loops(segs);
    let mut mesh = Mesh {
        vertices: Vec::new(),
        indices: Vec::new(),
    };
    for mut loop_pts in loops {
        if loop_pts.len() < 3 {
            continue;
        }
        let area = signed_area_xy(&loop_pts);
        let want_positive = normal_up;
        if (area >= 0.0) != want_positive {
            loop_pts.reverse();
        }
        let flat: Vec<[f32; 2]> = loop_pts.iter().map(|p| [p[0], p[1]]).collect();
        let tris = ear_clip(&flat);
        let base = mesh.vertices.len() as u32;
        mesh.vertices.extend(loop_pts);
        for (a, b, c) in tris {
            mesh.indices
                .extend_from_slice(&[base + a as u32, base + b as u32, base + c as u32]);
        }
    }
    mesh
}

fn signed_area_xy(poly: &[[f32; 3]]) -> f32 {
    let mut area = 0.0f32;
    for i in 0..poly.len() {
        let p = poly[i];
        let q = poly[(i + 1) % poly.len()];
        area += p[0] * q[1] - q[0] * p[1];
    }
    area * 0.5
}

fn stitch_loops(segs: &[([f32; 3], [f32; 3])]) -> Vec<Vec<[f32; 3]>> {
    let key = |p: [f32; 3]| {
        (
            (p[0] * 1000.0).round() as i32,
            (p[1] * 1000.0).round() as i32,
        )
    };
    struct Seg {
        a: [f32; 3],
        b: [f32; 3],
        used: bool,
    }
    let mut segs: Vec<Seg> = segs
        .iter()
        .copied()
        .map(|(a, b)| Seg { a, b, used: false })
        .collect();
    let mut map: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
    for (i, seg) in segs.iter().enumerate() {
        map.entry(key(seg.a)).or_default().push(i);
    }
    let mut loops = Vec::new();
    for i in 0..segs.len() {
        if segs[i].used {
            continue;
        }
        let start = segs[i].a;
        let mut current = segs[i].b;
        segs[i].used = true;
        let mut pts = vec![start];
        if key(current) != key(start) {
            pts.push(current);
        }
        let mut guard = 0;
        while key(current) != key(start) && guard < segs.len() + 2 {
            guard += 1;
            let Some(cands) = map.get(&key(current)) else {
                break;
            };
            let Some(j) = cands.iter().copied().find(|&j| !segs[j].used) else {
                break;
            };
            segs[j].used = true;
            current = segs[j].b;
            if key(current) != key(start) {
                pts.push(current);
            }
        }
        if pts.len() >= 3 && key(current) == key(start) {
            loops.push(pts);
        }
    }
    loops
}

fn ear_clip(poly: &[[f32; 2]]) -> Vec<(usize, usize, usize)> {
    let n = poly.len();
    if n < 3 {
        return Vec::new();
    }
    if n == 3 {
        return vec![(0, 1, 2)];
    }
    let mut left: Vec<usize> = (0..n).collect();
    let ccw = signed_area_flat(poly) >= 0.0;
    let mut tris = Vec::new();
    let mut guard = 0;
    while left.len() > 3 && guard < n * n {
        guard += 1;
        let m = left.len();
        let mut clipped = false;
        for i in 0..m {
            let i0 = left[(i + m - 1) % m];
            let i1 = left[i];
            let i2 = left[(i + 1) % m];
            if is_ear(poly, &left, i0, i1, i2, ccw) {
                tris.push((i0, i1, i2));
                left.remove(i);
                clipped = true;
                break;
            }
        }
        if !clipped {
            break;
        }
    }
    if left.len() >= 3 {
        for i in 1..left.len() - 1 {
            tris.push((left[0], left[i], left[i + 1]));
        }
    }
    tris
}

fn signed_area_flat(poly: &[[f32; 2]]) -> f32 {
    let mut area = 0.0f32;
    for i in 0..poly.len() {
        let p = poly[i];
        let q = poly[(i + 1) % poly.len()];
        area += p[0] * q[1] - q[0] * p[1];
    }
    area * 0.5
}

fn is_ear(poly: &[[f32; 2]], left: &[usize], i0: usize, i1: usize, i2: usize, ccw: bool) -> bool {
    let a = poly[i0];
    let b = poly[i1];
    let c = poly[i2];
    let cross = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
    if ccw && cross <= 1e-6 {
        return false;
    }
    if !ccw && cross >= -1e-6 {
        return false;
    }
    for &i in left {
        if i == i0 || i == i1 || i == i2 {
            continue;
        }
        if point_in_tri(poly[i], a, b, c) {
            return false;
        }
    }
    true
}

fn point_in_tri(p: [f32; 2], a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> bool {
    let sign = |p: [f32; 2], q: [f32; 2], r: [f32; 2]| {
        (p[0] - r[0]) * (q[1] - r[1]) - (q[0] - r[0]) * (p[1] - r[1])
    };
    let d1 = sign(p, a, b);
    let d2 = sign(p, b, c);
    let d3 = sign(p, c, a);
    let neg = d1 < -1e-6 || d2 < -1e-6 || d3 < -1e-6;
    let pos = d1 > 1e-6 || d2 > 1e-6 || d3 > 1e-6;
    !(neg && pos)
}

/// A face with no area to speak of: its corners lie on one line, to within
/// a billionth of its longest side, or it is smaller than a millionth of a
/// square millimetre across.
fn flat_face(vertices: &[[f32; 3]], t: [u32; 3]) -> bool {
    let p = t.map(|v| {
        let q = vertices[v as usize];
        [f64::from(q[0]), f64::from(q[1]), f64::from(q[2])]
    });
    let sub = |a: [f64; 3], b: [f64; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    let (e1, e2, e3) = (sub(p[1], p[0]), sub(p[2], p[0]), sub(p[2], p[1]));
    let cross = [
        e1[1] * e2[2] - e1[2] * e2[1],
        e1[2] * e2[0] - e1[0] * e2[2],
        e1[0] * e2[1] - e1[1] * e2[0],
    ];
    let twice_area2 = cross.iter().map(|c| c * c).sum::<f64>();
    let len2 = |e: [f64; 3]| e.iter().map(|c| c * c).sum::<f64>();
    let longest2 = len2(e1).max(len2(e2)).max(len2(e3));
    twice_area2 <= 1e-24 || twice_area2 <= 1e-18 * longest2 * longest2
}

/// How far from the origin a corner may lie, in mm. Past it a position is
/// not even known to the millimetre, and only damaged files go there.
pub(crate) const FARTHEST_MM: f32 = 1e7;

pub fn load_mesh(path: &Path) -> Result<Mesh> {
    let mut meshes = load_meshes(path)?;
    if meshes.is_empty() {
        bail!("File has no triangles");
    }
    if meshes.len() == 1 {
        return Ok(meshes.remove(0).1);
    }
    let mut mesh = Mesh {
        vertices: Vec::new(),
        indices: Vec::new(),
    };
    for (_, part) in meshes {
        mesh.append(&part);
    }
    Ok(mesh)
}

/// Reads a model file whose sizes are in another unit: `factor` is how many
/// millimetres one of its units is. The corners are scaled before the mesh is
/// tidied, because tidying merges corners closer than 0.0001 mm and so would
/// ruin a model that was read far too small.
pub fn load_meshes_scaled(path: &Path, factor: f32) -> Result<Vec<(String, Mesh)>> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut meshes = match ext.as_str() {
        "stl" => vec![("model".into(), load_stl(path)?)],
        "obj" => vec![("model".into(), load_obj(path)?)],
        "3mf" => three_mf::load(path)?,
        "ply" => vec![("model".into(), ply::parse_ply(&std::fs::read(path)?)?)],
        _ => bail!("Unsupported file type `{ext}` · Amber imports STL, OBJ, 3MF and PLY"),
    };
    meshes.retain(|(_, mesh)| mesh.triangle_count() > 0);
    if meshes.is_empty() {
        bail!("File has no triangles");
    }
    for (_, mesh) in &mut meshes {
        if factor != 1.0 {
            for v in &mut mesh.vertices {
                v[0] *= factor;
                v[1] *= factor;
                v[2] *= factor;
            }
        }
        mesh.ensure_sound()?;
        mesh.tidy_import();
    }
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("model");
    for (name, _) in &mut meshes {
        if name == "model" || name.is_empty() {
            *name = stem.to_string();
        }
    }
    Ok(meshes)
}

/// Reads a model file whose sizes are already millimetres.
pub fn load_meshes(path: &Path) -> Result<Vec<(String, Mesh)>> {
    load_meshes_scaled(path, 1.0)
}

/// The size of the box round a file's models, in mm, when it is so small that
/// the file is likely in another unit. 3MF files say theirs.
pub fn looks_too_small(path: &Path, meshes: &[(String, Mesh)]) -> Option<[f32; 3]> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext == "3mf" {
        return None;
    }
    let mut low = [f32::INFINITY; 3];
    let mut high = [f32::NEG_INFINITY; 3];
    let mut any = false;
    for (_, mesh) in meshes {
        if let Some((l, h)) = mesh.bounds() {
            any = true;
            for i in 0..3 {
                low[i] = low[i].min(l[i]);
                high[i] = high[i].max(h[i]);
            }
        }
    }
    if !any {
        return None;
    }
    let mut size = [0.0f32; 3];
    let mut longest = 0.0f32;
    for i in 0..3 {
        size[i] = high[i] - low[i];
        longest = longest.max(size[i]);
    }
    if longest < 5.0 { Some(size) } else { None }
}

/// Writes a mesh as a binary STL, or as OBJ when the name ends in `.obj`.
/// The file is written beside the target under another name first and
/// then renamed, so a half-written file never takes the name.
pub fn save_mesh(mesh: &Mesh, path: &Path) -> Result<()> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let bytes = if ext == "obj" {
        use std::fmt::Write as _;
        let mut text = String::with_capacity(mesh.vertices.len() * 36 + mesh.indices.len() * 8);
        text.push_str("# Written by Amber\n");
        for v in &mesh.vertices {
            let _ = writeln!(text, "v {} {} {}", v[0], v[1], v[2]);
        }
        for t in mesh.indices.chunks_exact(3) {
            let _ = writeln!(text, "f {} {} {}", t[0] + 1, t[1] + 1, t[2] + 1);
        }
        text.into_bytes()
    } else {
        u32::try_from(mesh.triangle_count())
            .map_err(|_| anyhow!("too many triangles for an STL"))?;
        stl_bytes(mesh)
    };
    write_atomic(path, &bytes)
}

/// The mesh as a binary STL.
pub(crate) fn stl_bytes(mesh: &Mesh) -> Vec<u8> {
    let count = mesh.triangle_count() as u32;
    let mut out = Vec::with_capacity(84 + count as usize * 50);
    {
        let mut header = [b' '; 80];
        let title = b"Binary STL written by Amber";
        header[..title.len()].copy_from_slice(title);
        out.extend_from_slice(&header);
        out.extend_from_slice(&count.to_le_bytes());
        for t in mesh.indices.chunks_exact(3) {
            let [a, b, c] = [0, 1, 2].map(|k| mesh.vertices[t[k] as usize]);
            for value in face_normal(a, b, c).into_iter().chain(a).chain(b).chain(c) {
                out.extend_from_slice(&value.to_le_bytes());
            }
            out.extend_from_slice(&[0, 0]);
        }
    }
    out
}

/// Write the file beside its name first and then rename it, so a
/// half-written file never takes the name.
/// A file beside `path` to write first and rename over it, so a save cut
/// short never leaves half a file. Named for this process and this save,
/// so two saves of one file at once each have their own.
pub(crate) fn staging_path(path: &Path, suffix: &str) -> std::path::PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut staged = path.as_os_str().to_owned();
    staged.push(format!(".{}-{n}.{suffix}", std::process::id()));
    std::path::PathBuf::from(staged)
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let staged = staging_path(path, "amber-part");
    let written = (|| {
        let mut file = File::create(&staged)?;
        file.write_all(bytes)?;
        // On the disk before it takes the file's name.
        file.sync_all()?;
        drop(file);
        std::fs::rename(&staged, path)
    })();
    written.map_err(|err| {
        let _ = std::fs::remove_file(&staged);
        anyhow!("could not write {}: {err}", path.display())
    })
}

fn load_stl(path: &Path) -> Result<Mesh> {
    parse_stl(&std::fs::read(path)?)
}

fn parse_stl(bytes: &[u8]) -> Result<Mesh> {
    match stl_binary_count(bytes) {
        Some(count) => parse_stl_binary(bytes, count),
        None => load_stl_ascii(BufReader::new(std::io::Cursor::new(bytes))),
    }
}

/// A mesh another program's project holds, tidied as an imported file is.
/// `ext` says what it is: an STL, unless it is `ply` or `obj`.
pub(crate) fn from_bytes(bytes: &[u8], ext: &str) -> Result<Mesh> {
    let mut mesh = match ext {
        "ply" => ply::parse_ply(bytes)?,
        // Kept as an STL whatever the model was first opened from, so only
        // a file that is no STL is taken for the OBJ it was.
        "obj" => match parse_stl(bytes) {
            Ok(mesh) if mesh.triangle_count() > 0 => mesh,
            _ => parse_obj(std::io::Cursor::new(bytes))?,
        },
        _ => parse_stl(bytes)?,
    };
    if mesh.triangle_count() == 0 {
        bail!("File has no triangles");
    }
    mesh.ensure_sound()?;
    mesh.tidy_import();
    Ok(mesh)
}

/// How many triangles `bytes` holds as a binary STL, or none when it is a
/// text STL. The count in the header is believed when the file's length
/// agrees with it. Some programs write 0 there, or a wrong count, or add
/// bytes after the last triangle: a file that is not text is then counted
/// by its length.
fn stl_binary_count(bytes: &[u8]) -> Option<u32> {
    if bytes.len() < 84 + 50 {
        return None;
    }
    let count = u32::from_le_bytes(bytes[80..84].try_into().unwrap());
    if count > 0 && 84 + count as usize * 50 == bytes.len() {
        return Some(count);
    }
    // A binary header may start with `solid` like a text STL, but the
    // triangles after it hold bytes text never does.
    let head = &bytes[..bytes.len().min(1024)];
    if head
        .iter()
        .all(|&b| b.is_ascii() && (b >= b' ' || b.is_ascii_whitespace()))
    {
        return None;
    }
    let by_length = ((bytes.len() - 84) / 50) as u32;
    if count > 0 && count < by_length && !(bytes.len() - 84).is_multiple_of(50) {
        Some(count)
    } else {
        Some(by_length)
    }
}

fn parse_stl_binary(bytes: &[u8], count: u32) -> Result<Mesh> {
    let n = count as usize;
    let body = &bytes[84..84 + n * 50];
    let mut vertices = vec![[0.0f32; 3]; n * 3];
    let valid = vertices
        .par_chunks_exact_mut(3)
        .zip(body.par_chunks_exact(50))
        .try_for_each(|(out, face)| -> Result<()> {
            for v in 0..3 {
                let o = 12 + v * 12;
                let x = f32::from_le_bytes(face[o..o + 4].try_into().unwrap());
                let y = f32::from_le_bytes(face[o + 4..o + 8].try_into().unwrap());
                let z = f32::from_le_bytes(face[o + 8..o + 12].try_into().unwrap());
                if !x.is_finite() || !y.is_finite() || !z.is_finite() {
                    bail!("STL contains a non-finite vertex");
                }
                out[v] = [x, y, z];
            }
            Ok(())
        });
    valid?;
    let indices: Vec<u32> = (0..(n * 3) as u32).collect();
    Ok(Mesh { vertices, indices })
}

/// Read a binary STL that is already in memory. Used for the bundled Benchy.
pub fn mesh_from_stl_bytes(bytes: &[u8]) -> Result<Mesh> {
    if bytes.len() >= 84 {
        let count = u32::from_le_bytes(bytes[80..84].try_into().unwrap());
        let expected = 84usize.saturating_add(count as usize * 50);
        if count > 0 && expected == bytes.len() {
            let mut mesh = parse_stl_binary(bytes, count)?;
            mesh.tidy_import();
            return Ok(mesh);
        }
    }
    Err(anyhow!("that buffer is not a binary STL"))
}

fn load_stl_ascii(reader: impl BufRead) -> Result<Mesh> {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    let mut facet = Vec::<[f32; 3]>::new();
    for line in reader.lines() {
        let line = line?;
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("vertex") {
            let mut nums = rest.split_whitespace();
            let x: f32 = nums
                .next()
                .ok_or_else(|| anyhow!("short vertex"))?
                .parse()?;
            let y: f32 = nums
                .next()
                .ok_or_else(|| anyhow!("short vertex"))?
                .parse()?;
            let z: f32 = nums
                .next()
                .ok_or_else(|| anyhow!("short vertex"))?
                .parse()?;
            facet.push([x, y, z]);
            if facet.len() == 3 {
                for v in facet.drain(..) {
                    let id = vertices.len() as u32;
                    vertices.push(v);
                    indices.push(id);
                }
            }
        }
    }
    if indices.is_empty() {
        bail!("Not a readable ASCII or binary STL");
    }
    Ok(Mesh { vertices, indices })
}

fn load_obj(path: &Path) -> Result<Mesh> {
    parse_obj(BufReader::new(File::open(path)?))
}

fn parse_obj(reader: impl BufRead) -> Result<Mesh> {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for (number, line) in reader.lines().enumerate() {
        let line = line?;
        let mut words = line.split_whitespace();
        match words.next() {
            Some("v") => {
                let mut p = [0.0f32; 3];
                for c in &mut p {
                    *c = words
                        .next()
                        .and_then(|w| w.parse::<f32>().ok())
                        .filter(|v| v.is_finite())
                        .with_context(|| {
                            format!("line {}: a corner needs three numbers", number + 1)
                        })?;
                }
                vertices.push(p);
            }
            Some("f") => {
                let mut corners = Vec::new();
                for word in words {
                    // Counted from 1, or back from the last corner so far
                    // when below 0. Texture and normal numbers follow a `/`.
                    let i = word
                        .split('/')
                        .next()
                        .and_then(|w| w.parse::<i64>().ok())
                        .with_context(|| {
                            format!("line {}: a face corner reads {word:?}", number + 1)
                        })?;
                    let at = if i > 0 {
                        i - 1
                    } else {
                        vertices.len() as i64 + i
                    };
                    ensure!(
                        i != 0 && (0..i64::from(u32::MAX)).contains(&at),
                        "line {}: a face uses corner {i}, and the file has {} so far",
                        number + 1,
                        vertices.len()
                    );
                    corners.push(at as u32);
                }
                for k in 1..corners.len().saturating_sub(1) {
                    indices.extend_from_slice(&[corners[0], corners[k], corners[k + 1]]);
                }
            }
            _ => {}
        }
    }
    if indices.is_empty() {
        bail!("OBJ file has no faces");
    }
    Ok(Mesh { vertices, indices })
}

/// Several named meshes in one file: a 3MF keeps each as its own object,
/// an STL or OBJ holds them all as one mesh.
pub fn save_parts(parts: &[(String, Mesh)], path: &Path) -> Result<()> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext != "3mf" {
        let mut all = Mesh::empty();
        for (_, mesh) in parts {
            all.append(mesh);
        }
        return save_mesh(&all, path);
    }
    use std::fmt::Write as _;
    let escape = |text: &str| {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    };
    let size: usize = parts
        .iter()
        .map(|(_, m)| m.vertices.len() * 60 + m.indices.len() * 16)
        .sum();
    let mut model = String::with_capacity(size + 1024);
    model.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<model unit=\"millimeter\" xml:lang=\"en-US\" xmlns=\"http://schemas.microsoft.com/3dmanufacturing/core/2015/02\">\n<metadata name=\"Application\">Amber</metadata>\n<resources>\n");
    for (i, (name, mesh)) in parts.iter().enumerate() {
        let _ = writeln!(
            model,
            "<object id=\"{}\" name=\"{}\" type=\"model\"><mesh><vertices>",
            i + 1,
            escape(name)
        );
        // The lists are written a piece at a time on every core.
        let pieces: Vec<String> = mesh
            .vertices
            .par_chunks(1 << 14)
            .map(|piece| {
                let mut text = String::with_capacity(piece.len() * 60);
                for v in piece {
                    let _ = writeln!(
                        text,
                        "<vertex x=\"{}\" y=\"{}\" z=\"{}\"/>",
                        v[0], v[1], v[2]
                    );
                }
                text
            })
            .collect();
        model.extend(pieces);
        model.push_str("</vertices><triangles>\n");
        let pieces: Vec<String> = mesh
            .indices
            .par_chunks(3 << 14)
            .map(|piece| {
                let mut text = String::with_capacity(piece.len() * 16);
                for t in piece.chunks_exact(3) {
                    let _ = writeln!(
                        text,
                        "<triangle v1=\"{}\" v2=\"{}\" v3=\"{}\"/>",
                        t[0], t[1], t[2]
                    );
                }
                text
            })
            .collect();
        model.extend(pieces);
        model.push_str("</triangles></mesh></object>\n");
    }
    model.push_str("</resources>\n<build>\n");
    for i in 0..parts.len() {
        let _ = writeln!(model, "<item objectid=\"{}\"/>", i + 1);
    }
    model.push_str("</build>\n</model>\n");
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    // Level 5 packs a model as small as the default level 6 does, in half
    // the time.
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .compression_level(Some(5));
    let entries: [(&str, &[u8]); 3] = [
        (
            "[Content_Types].xml",
            b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"model\" ContentType=\"application/vnd.ms-package.3dmanufacturing-3dmodel+xml\"/></Types>\n",
        ),
        (
            "_rels/.rels",
            b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Target=\"/3D/3dmodel.model\" Id=\"rel0\" Type=\"http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel\"/></Relationships>\n",
        ),
        ("3D/3dmodel.model", model.as_bytes()),
    ];
    for (name, data) in entries {
        zip.start_file(name, options)
            .and_then(|()| std::io::Write::write_all(&mut zip, data).map_err(Into::into))
            .map_err(|err| anyhow!("3MF {name}: {err}"))?;
    }
    let bytes = zip
        .finish()
        .map_err(|err| anyhow!("3MF: {err}"))?
        .into_inner();
    write_atomic(path, &bytes)
}

pub fn box_mesh(min: [f32; 3], max: [f32; 3]) -> Mesh {
    let [x0, y0, z0] = min;
    let [x1, y1, z1] = max;
    let v = [
        [x0, y0, z0],
        [x1, y0, z0],
        [x1, y1, z0],
        [x0, y1, z0],
        [x0, y0, z1],
        [x1, y0, z1],
        [x1, y1, z1],
        [x0, y1, z1],
    ];
    let quads: [[u32; 4]; 6] = [
        [0, 1, 2, 3], // bottom -Z (outward is down, so 0,2,1? )
        [4, 7, 6, 5], // top +Z
        [0, 4, 5, 1], // -Y
        [3, 2, 6, 7], // +Y
        [0, 3, 7, 4], // -X
        [1, 5, 6, 2], // +X
    ];
    // Fix bottom to wind outward (down): looking from below, CCW.
    // From outside below, x right y up in that view is messy. Check volume sign later.
    let mut indices = Vec::new();
    for q in quads {
        indices.extend_from_slice(&[q[0], q[1], q[2], q[0], q[2], q[3]]);
    }
    let mut mesh = Mesh {
        vertices: v.to_vec(),
        indices,
    };
    if signed_volume(&mesh) < 0.0 {
        mesh.flip_winding();
    }
    mesh
}

fn signed_volume(mesh: &Mesh) -> f32 {
    let mut acc = 0.0f32;
    for tri in mesh.indices.chunks_exact(3) {
        let a = mesh.vertices[tri[0] as usize];
        let b = mesh.vertices[tri[1] as usize];
        let c = mesh.vertices[tri[2] as usize];
        acc += a[0] * (b[1] * c[2] - b[2] * c[1]) - a[1] * (b[0] * c[2] - b[2] * c[0])
            + a[2] * (b[0] * c[1] - b[1] * c[0]);
    }
    acc / 6.0
}

/// 20 mm cube sitting on the bed, centered on the plate.
pub fn calibration_cube(plate_x: f32, plate_y: f32) -> Mesh {
    let s = 20.0;
    box_mesh(
        [(plate_x - s) * 0.5, (plate_y - s) * 0.5, 0.0],
        [(plate_x + s) * 0.5, (plate_y + s) * 0.5, s],
    )
}

/// Two pillars and a bar. The middle of the bar is a classic overhang.
pub fn overhang_bridge(plate_x: f32, plate_y: f32) -> Mesh {
    let mut mesh = Mesh {
        vertices: vec![],
        indices: vec![],
    };
    let cx = plate_x * 0.5;
    let cy = plate_y * 0.5;
    let base = box_mesh([cx - 18.0, cy - 8.0, 0.0], [cx + 18.0, cy + 8.0, 2.0]);
    let left = box_mesh([cx - 16.0, cy - 3.0, 2.0], [cx - 10.0, cy + 3.0, 16.0]);
    let right = box_mesh([cx + 10.0, cy - 3.0, 2.0], [cx + 16.0, cy + 3.0, 16.0]);
    let bar = box_mesh([cx - 16.0, cy - 2.0, 16.0], [cx + 16.0, cy + 2.0, 20.0]);
    mesh.append(&base);
    mesh.append(&left);
    mesh.append(&right);
    mesh.append(&bar);
    mesh
}

pub fn face_normal(a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> [f32; 3] {
    let ux = b[0] - a[0];
    let uy = b[1] - a[1];
    let uz = b[2] - a[2];
    let vx = c[0] - a[0];
    let vy = c[1] - a[1];
    let vz = c[2] - a[2];
    let n = [uy * vz - uz * vy, uz * vx - ux * vz, ux * vy - uy * vx];
    let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
    if len < 1e-12 {
        [0.0, 0.0, 1.0]
    } else {
        [n[0] / len, n[1] / len, n[2] / len]
    }
}

pub fn smooth_normals(mesh: &Mesh) -> Vec<[f32; 3]> {
    let mut acc = vec![[0.0f32; 3]; mesh.vertices.len()];
    for tri in mesh.indices.chunks_exact(3) {
        let a = mesh.vertices[tri[0] as usize];
        let b = mesh.vertices[tri[1] as usize];
        let c = mesh.vertices[tri[2] as usize];
        let n = face_normal(a, b, c);
        for id in tri {
            let v = &mut acc[*id as usize];
            v[0] += n[0];
            v[1] += n[1];
            v[2] += n[2];
        }
    }
    for n in &mut acc {
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        if len > 1e-8 {
            n[0] /= len;
            n[1] /= len;
            n[2] /= len;
        } else {
            *n = [0.0, 0.0, 1.0];
        }
    }
    acc
}

/// The empty inside of a hollow model: the surface moved in by `inset`,
/// closed flat at `z_lo` and `z_hi`, and wound so it subtracts from the shell.
///
/// The cut view draws this with the outside. The stencil cap then fills only
/// the wall, and the opening shows the cavity. Top and bottom caps stay solid
/// because the void stops at those planes.
pub fn cavity_shell(mesh: &Mesh, inset: f32, z_lo: f32, z_hi: f32) -> Option<Mesh> {
    if inset < 0.05 || z_hi < z_lo + 0.05 || mesh.indices.len() < 3 {
        return None;
    }
    let inner = inset_along_normals(mesh, inset)?;
    if inner.signed_volume_mm3() < 1.0 {
        return None;
    }
    let (below, _) = inner.split_at_z(z_hi);
    if below.triangle_count() == 0 {
        return None;
    }
    let (_, mut cavity) = below.split_at_z(z_lo);
    if cavity.signed_volume_mm3() < 1.0 {
        return None;
    }
    cavity.flip_winding();
    Some(cavity)
}

fn inset_along_normals(mesh: &Mesh, distance: f32) -> Option<Mesh> {
    let count = mesh.vertices.len();
    if count == 0 {
        return None;
    }
    let mut acc = vec![[0.0f32; 3]; count];
    for tri in mesh.indices.chunks_exact(3) {
        let a = mesh.vertices[tri[0] as usize];
        let b = mesh.vertices[tri[1] as usize];
        let c = mesh.vertices[tri[2] as usize];
        let ux = b[0] - a[0];
        let uy = b[1] - a[1];
        let uz = b[2] - a[2];
        let vx = c[0] - a[0];
        let vy = c[1] - a[1];
        let vz = c[2] - a[2];
        let cross = [uy * vz - uz * vy, uz * vx - ux * vz, ux * vy - uy * vx];
        for &index in tri {
            let slot = &mut acc[index as usize];
            slot[0] += cross[0];
            slot[1] += cross[1];
            slot[2] += cross[2];
        }
    }
    let mut vertices = Vec::with_capacity(count);
    for (point, normal) in mesh.vertices.iter().zip(acc.iter()) {
        let len = (normal[0] * normal[0] + normal[1] * normal[1] + normal[2] * normal[2]).sqrt();
        if len < 1e-8 {
            vertices.push(*point);
            continue;
        }
        let scale = distance / len;
        vertices.push([
            point[0] - normal[0] * scale,
            point[1] - normal[1] * scale,
            point[2] - normal[2] * scale,
        ]);
    }
    Some(Mesh {
        vertices,
        indices: mesh.indices.clone(),
    })
}

/// Shells that do not share an edge. Touching at a single corner stays split.
pub fn connected_shells(mesh: &Mesh) -> Vec<Mesh> {
    let mut welded = mesh.clone();
    welded.weld(1e-4);
    let faces = welded.indices.len() / 3;
    if faces == 0 {
        return Vec::new();
    }
    let mut edges: HashMap<(u32, u32), Vec<usize>> = HashMap::new();
    for (face, tri) in welded.indices.chunks_exact(3).enumerate() {
        for k in 0..3 {
            let a = tri[k];
            let b = tri[(k + 1) % 3];
            let key = if a < b { (a, b) } else { (b, a) };
            edges.entry(key).or_default().push(face);
        }
    }
    let mut next: Vec<Vec<usize>> = vec![Vec::new(); faces];
    for group in edges.values() {
        if group.len() < 2 {
            continue;
        }
        let first = group[0];
        for &other in group.iter().skip(1) {
            next[first].push(other);
            next[other].push(first);
        }
    }
    let mut seen = vec![false; faces];
    let mut shells = Vec::new();
    for start in 0..faces {
        if seen[start] {
            continue;
        }
        let mut stack = vec![start];
        seen[start] = true;
        let mut member = Vec::new();
        while let Some(face) = stack.pop() {
            member.push(face);
            for &other in &next[face] {
                if !seen[other] {
                    seen[other] = true;
                    stack.push(other);
                }
            }
        }
        let mut indices = Vec::with_capacity(member.len() * 3);
        for face in member {
            let i = face * 3;
            indices.extend_from_slice(&welded.indices[i..i + 3]);
        }
        let mut shell = Mesh {
            vertices: welded.vertices.clone(),
            indices,
        };
        compact_vertices(&mut shell);
        shells.push(shell);
    }
    shells
}

fn compact_vertices(mesh: &mut Mesh) {
    let mut used = vec![u32::MAX; mesh.vertices.len()];
    let mut vertices = Vec::new();
    for index in &mut mesh.indices {
        let slot = *index as usize;
        if slot >= used.len() {
            continue;
        }
        if used[slot] == u32::MAX {
            used[slot] = vertices.len() as u32;
            vertices.push(mesh.vertices[slot]);
        }
        *index = used[slot];
    }
    mesh.vertices = vertices;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BooleanOp {
    Union,
    Difference,
    Intersection,
}

/// Bake two closed meshes into one. The pitch stays near a quarter of a
/// millimetre and grows only when the pair would exceed the cell cap.
pub fn mesh_boolean(a: &Mesh, b: &Mesh, op: BooleanOp) -> Option<Mesh> {
    let (amin, amax) = a.bounds()?;
    let (bmin, bmax) = b.bounds()?;
    let min = [
        amin[0].min(bmin[0]),
        amin[1].min(bmin[1]),
        amin[2].min(bmin[2]),
    ];
    let max = [
        amax[0].max(bmax[0]),
        amax[1].max(bmax[1]),
        amax[2].max(bmax[2]),
    ];
    let span = [
        (max[0] - min[0]).max(0.2),
        (max[1] - min[1]).max(0.2),
        (max[2] - min[2]).max(0.2),
    ];
    let longest = span[0].max(span[1]).max(span[2]);
    let pitch = (longest / 128.0).max(0.25);
    let cells = |axis: usize| ((span[axis] / pitch).ceil() as usize).clamp(1, 160);
    let n = [cells(0), cells(1), cells(2)];
    let inside_a = occupancy(a, min, pitch, n);
    let inside_b = occupancy(b, min, pitch, n);
    let mut keep = vec![false; inside_a.len()];
    for i in 0..keep.len() {
        keep[i] = match op {
            BooleanOp::Union => inside_a[i] || inside_b[i],
            BooleanOp::Difference => inside_a[i] && !inside_b[i],
            BooleanOp::Intersection => inside_a[i] && inside_b[i],
        };
    }
    if !keep.iter().any(|cell| *cell) {
        return None;
    }
    let mut mesh = cells_to_mesh(&keep, min, pitch, n);
    mesh.weld(pitch * 0.2);
    if mesh.triangle_count() == 0 {
        return None;
    }
    if mesh.signed_volume_mm3() < 0.0 {
        mesh.flip_winding();
    }
    Some(mesh)
}

fn occupancy(mesh: &Mesh, origin: [f32; 3], pitch: f32, n: [usize; 3]) -> Vec<bool> {
    let (nx, ny, nz) = (n[0], n[1], n[2]);
    let mut inside = vec![false; nx * ny * nz];
    for iz in 0..nz {
        let z = origin[2] + (iz as f32 + 0.5) * pitch;
        let mut segs = Vec::new();
        for tri in mesh.indices.chunks_exact(3) {
            let a = mesh.vertices[tri[0] as usize];
            let b = mesh.vertices[tri[1] as usize];
            let c = mesh.vertices[tri[2] as usize];
            if let Some(seg) = clip_segment(a, b, c, z) {
                segs.push(seg);
            }
        }
        if segs.is_empty() {
            continue;
        }
        for iy in 0..ny {
            let y = origin[1] + (iy as f32 + 0.5) * pitch;
            let mut xs = Vec::new();
            for (a, b) in &segs {
                if let Some(x) = cross_y(*a, *b, y) {
                    xs.push(x);
                }
            }
            if xs.len() < 2 {
                continue;
            }
            xs.sort_by(|p, q| p.total_cmp(q));
            let mut unique = Vec::with_capacity(xs.len());
            for x in xs {
                if unique
                    .last()
                    .is_none_or(|prev: &f32| (x - *prev).abs() > 1e-3)
                {
                    unique.push(x);
                }
            }
            let mut i = 0;
            while i + 1 < unique.len() {
                let x0 = unique[i];
                let x1 = unique[i + 1];
                let start = ((x0 - origin[0]) / pitch - 0.5).ceil() as i32;
                let end = ((x1 - origin[0]) / pitch - 0.5).floor() as i32;
                let start = start.max(0) as usize;
                if end >= 0 {
                    let end = (end as usize).min(nx - 1);
                    if start <= end {
                        let row = (iz * ny + iy) * nx;
                        for ix in start..=end {
                            inside[row + ix] = true;
                        }
                    }
                }
                i += 2;
            }
        }
    }
    inside
}

fn clip_segment(v0: [f32; 3], v1: [f32; 3], v2: [f32; 3], z: f32) -> Option<([f32; 2], [f32; 2])> {
    let vs = [v0, v1, v2];
    let above = |v: [f32; 3]| v[2] >= z;
    let mut pts = Vec::with_capacity(2);
    for i in 0..3 {
        let a = vs[i];
        let b = vs[(i + 1) % 3];
        if above(a) == above(b) {
            continue;
        }
        let denom = b[2] - a[2];
        if denom.abs() < 1e-12 {
            continue;
        }
        let t = ((z - a[2]) / denom).clamp(0.0, 1.0);
        pts.push([a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1])]);
    }
    if pts.len() < 2 {
        return None;
    }
    let p0 = pts[0];
    let p1 = pts[pts.len() - 1];
    if (p0[0] - p1[0]).abs() + (p0[1] - p1[1]).abs() < 1e-5 {
        None
    } else {
        Some((p0, p1))
    }
}

fn cross_y(a: [f32; 2], b: [f32; 2], y: f32) -> Option<f32> {
    let (y0, y1) = (a[1], b[1]);
    let crosses = (y0 <= y && y < y1) || (y1 <= y && y < y0);
    if !crosses {
        return None;
    }
    let dy = y1 - y0;
    if dy.abs() < 1e-12 {
        return None;
    }
    let t = (y - y0) / dy;
    Some(a[0] + t * (b[0] - a[0]))
}

fn cells_to_mesh(inside: &[bool], origin: [f32; 3], pitch: f32, n: [usize; 3]) -> Mesh {
    let (nx, ny, nz) = (n[0], n[1], n[2]);
    let at = |x: usize, y: usize, z: usize| inside[(z * ny + y) * nx + x];
    let solid = |x: i32, y: i32, z: i32| {
        if x < 0 || y < 0 || z < 0 || x >= nx as i32 || y >= ny as i32 || z >= nz as i32 {
            false
        } else {
            at(x as usize, y as usize, z as usize)
        }
    };
    let mut mesh = Mesh::empty();
    for z in 0..nz {
        for y in 0..ny {
            for x in 0..nx {
                if !at(x, y, z) {
                    continue;
                }
                let x0 = origin[0] + x as f32 * pitch;
                let y0 = origin[1] + y as f32 * pitch;
                let z0 = origin[2] + z as f32 * pitch;
                let x1 = x0 + pitch;
                let y1 = y0 + pitch;
                let z1 = z0 + pitch;
                let xi = x as i32;
                let yi = y as i32;
                let zi = z as i32;
                if !solid(xi - 1, yi, zi) {
                    add_quad(
                        &mut mesh,
                        [x0, y0, z0],
                        [x0, y0, z1],
                        [x0, y1, z1],
                        [x0, y1, z0],
                    );
                }
                if !solid(xi + 1, yi, zi) {
                    add_quad(
                        &mut mesh,
                        [x1, y0, z0],
                        [x1, y1, z0],
                        [x1, y1, z1],
                        [x1, y0, z1],
                    );
                }
                if !solid(xi, yi - 1, zi) {
                    add_quad(
                        &mut mesh,
                        [x0, y0, z0],
                        [x1, y0, z0],
                        [x1, y0, z1],
                        [x0, y0, z1],
                    );
                }
                if !solid(xi, yi + 1, zi) {
                    add_quad(
                        &mut mesh,
                        [x0, y1, z0],
                        [x0, y1, z1],
                        [x1, y1, z1],
                        [x1, y1, z0],
                    );
                }
                if !solid(xi, yi, zi - 1) {
                    add_quad(
                        &mut mesh,
                        [x0, y0, z0],
                        [x0, y1, z0],
                        [x1, y1, z0],
                        [x1, y0, z0],
                    );
                }
                if !solid(xi, yi, zi + 1) {
                    add_quad(
                        &mut mesh,
                        [x0, y0, z1],
                        [x1, y0, z1],
                        [x1, y1, z1],
                        [x0, y1, z1],
                    );
                }
            }
        }
    }
    mesh
}

fn add_quad(mesh: &mut Mesh, a: [f32; 3], b: [f32; 3], c: [f32; 3], d: [f32; 3]) {
    let base = mesh.vertices.len() as u32;
    mesh.vertices.extend_from_slice(&[a, b, c, d]);
    mesh.indices
        .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damaged_models_are_refused_not_crashed_on() {
        let mesh = crate::shapes::sphere(6.0);
        let dir = std::env::temp_dir().join(format!("amber-hurt-models-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut text = String::from("solid ball\n");
        for t in mesh.indices.chunks_exact(3) {
            text += "facet normal 0 0 0\nouter loop\n";
            for &i in t {
                let [x, y, z] = mesh.vertices[i as usize];
                text += &format!("vertex {x} {y} {z}\n");
            }
            text += "endloop\nendfacet\n";
        }
        text += "endsolid ball\n";
        let saved = |ext: &str| {
            let path = dir.join(format!("good.{ext}"));
            save_parts(&[("ball".into(), mesh.clone())], &path).unwrap();
            std::fs::read(path).unwrap()
        };
        let three = saved("3mf");
        for (name, ext, bytes) in [
            ("binary STL", "stl", stl_bytes(&mesh)),
            ("text STL", "stl", text.into_bytes()),
            ("OBJ", "obj", saved("obj")),
            ("3MF", "3mf", three.clone()),
        ] {
            let path = dir.join(format!("hurt.{ext}"));
            let read = |bytes: &[u8]| {
                std::fs::write(&path, bytes).unwrap();
                for (_, mesh) in load_meshes(&path).unwrap_or_default() {
                    // What opens has only corners it has, at real places.
                    assert!(mesh.ensure_sound().is_ok());
                }
            };
            read(&bytes);
            assert!(load_meshes(&path).is_ok(), "{name}");
            crate::damage::check(name, &bytes, 160, read);
        }
        // Inside the 3MF, where the zip's checksums do not catch it first.
        let mut xml = Vec::new();
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(&three)).unwrap();
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i).unwrap();
            if entry.name().unwrap().ends_with(".model") {
                std::io::Read::read_to_end(&mut entry, &mut xml).unwrap();
            }
        }
        assert!(!xml.is_empty());
        let path = dir.join("hurt.3mf");
        crate::damage::check("3MF model part", &xml, 160, |bytes| {
            let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
            zip.start_file("3D/3dmodel.model", zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(bytes).unwrap();
            zip.finish().unwrap();
            let _ = load_meshes(&path);
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn wavy_grid() -> Mesh {
        let n = 200usize;
        let width = 0.01f32;
        let step = width / n as f32;
        let mut vertices = Vec::with_capacity((n + 1) * (n + 1));
        for iy in 0..=n {
            for ix in 0..=n {
                let x = ix as f32 * step;
                let y = iy as f32 * step;
                let z = 0.000_002 * ((ix as f32 * 0.2).sin() + (iy as f32 * 0.2).cos());
                vertices.push([x, y, z]);
            }
        }
        let mut indices = Vec::with_capacity(n * n * 6);
        for iy in 0..n {
            for ix in 0..n {
                let a = iy * (n + 1) + ix;
                let b = a + 1;
                let c = a + (n + 1);
                let d = c + 1;
                indices.extend([a, b, d, a, d, c].map(|i| i as u32));
            }
        }
        Mesh { vertices, indices }
    }

    #[test]
    fn units_are_set_before_corners_are_merged() {
        let path = std::env::temp_dir().join(format!("amber_units_{}.stl", std::process::id()));
        let mesh = wavy_grid();
        save_mesh(&mesh, &path).unwrap();
        let big = load_meshes_scaled(&path, 1000.0).unwrap();
        assert_eq!(big.len(), 1);
        let (_, scaled) = &big[0];
        assert_eq!(scaled.triangle_count(), 80_000);
        let (low, high) = scaled.bounds().expect("scaled mesh has bounds");
        assert!((high[0] - low[0] - 10.0).abs() < 0.01);
        match load_meshes(&path) {
            Ok(small) => {
                let count: usize = small.iter().map(|(_, m)| m.triangle_count()).sum();
                assert!(count < 80_000);
            }
            Err(_) => {}
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn units_are_asked_about_only_for_tiny_models() {
        let meshes = vec![("model".to_string(), box_mesh([0.0; 3], [0.1, 0.05, 0.02]))];
        let size = looks_too_small(Path::new("a.stl"), &meshes).expect("tiny model is small");
        assert!((size[0] - 0.1).abs() < 0.000_1);
        assert!(looks_too_small(Path::new("a.3MF"), &meshes).is_none());
        let big = vec![("model".to_string(), box_mesh([0.0; 3], [20.0, 10.0, 5.0]))];
        assert!(looks_too_small(Path::new("a.stl"), &big).is_none());
    }

    #[test]
    fn parts_save_as_3mf_objects_and_one_stl() {
        let dir = std::env::temp_dir().join(format!("amber-parts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cube = calibration_cube(100.0, 100.0);
        let mut moved = cube.clone();
        for v in &mut moved.vertices {
            v[0] += 30.0;
        }
        let parts = vec![
            ("Cube & co <1>".to_string(), cube.clone()),
            ("Supports".to_string(), moved),
        ];
        let three = dir.join("plate.3mf");
        save_parts(&parts, &three).unwrap();
        let back = load_meshes(&three).unwrap();
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].0, "Cube & co <1>");
        assert_eq!(back[1].0, "Supports");
        assert_eq!(back[0].1.triangle_count(), cube.triangle_count());
        let stl = dir.join("plate.stl");
        save_parts(&parts, &stl).unwrap();
        assert_eq!(
            load_mesh(&stl).unwrap().triangle_count(),
            2 * cube.triangle_count()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn binary_stls_with_odd_headers_still_open() {
        let dir = std::env::temp_dir().join(format!("amber-stl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cube.stl");
        save_mesh(&box_mesh([0.0; 3], [10.0; 3]), &path).unwrap();
        let good = std::fs::read(&path).unwrap();
        let load = |bytes: &[u8]| {
            std::fs::write(&path, bytes).unwrap();
            load_mesh(&path).map(|mesh| mesh.triangle_count())
        };
        assert_eq!(load(&good).unwrap(), 12);
        let set_count = |n: u32| {
            let mut bytes = good.clone();
            bytes[80..84].copy_from_slice(&n.to_le_bytes());
            bytes
        };
        // A header that starts like a text STL.
        let mut solid = good.clone();
        solid[..20].copy_from_slice(b"solid cube by a CAD ");
        assert_eq!(load(&solid).unwrap(), 12);
        // No count, a wrong count, and bytes after the last triangle.
        assert_eq!(load(&set_count(0)).unwrap(), 12);
        assert_eq!(load(&set_count(5)).unwrap(), 12);
        let mut tail = good.clone();
        tail.extend_from_slice(b"extra bytes");
        assert_eq!(load(&tail).unwrap(), 12);
        // A text STL still reads as text.
        let text = "solid t\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 1 0\nendloop\nendfacet\nendsolid t\n";
        assert_eq!(load(text.as_bytes()).unwrap(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn obj_corners_are_read_or_refused_with_their_line() {
        let dir = std::env::temp_dir().join(format!("amber-obj-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let load = |name: &str, text: &str| {
            let path = dir.join(name);
            std::fs::write(&path, text).unwrap();
            load_meshes(&path).map(|mut parts| parts.remove(0))
        };
        // Tabs, texture numbers, corners counted back from the last, and a
        // face before the corners it uses.
        let (name, mesh) = load(
            "tetra.obj",
            "f 1 3 2\nv\t0 0 0\nv 10 0 0\nv 0 10 0 1.0\nv 0 0 10\nf 1/1/1 2/2/2 4/3/3\nf -3 -2 -1\nf 1 4 3\n",
        )
        .unwrap();
        assert_eq!(name, "tetra");
        assert_eq!((mesh.vertices.len(), mesh.triangle_count()), (4, 4));
        for (file, text, says) in [
            ("zero.obj", "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 0 1 2\n", "line 4"),
            (
                "back.obj",
                "v 0 0 0\nv 1 0 0\nv 0 1 0\nf -1 -2 -4\n",
                "line 4",
            ),
            (
                "nan.obj",
                "v 0 0 0\nv nan 0 0\nv 0 1 0\nf 1 2 3\n",
                "line 2",
            ),
            ("short.obj", "v 0 0\n", "line 1"),
            (
                "word.obj",
                "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 two 3\n",
                "line 4",
            ),
            ("far.obj", "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 9\n", "corner"),
        ] {
            let err = load(file, text).unwrap_err();
            assert!(format!("{err:#}").contains(says), "{file}: {err:#}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_face_with_no_area_is_mended_without_opening_the_surface() {
        // A cube with one edge split at its middle on one side only, closed
        // by a cap: a face whose three corners lie on one line.
        let mut cube = box_mesh([0.0; 3], [10.0; 3]);
        let (x, y) = (0u32, 1u32);
        let f = (0..12)
            .find(|&f| {
                let t = &cube.indices[f * 3..f * 3 + 3];
                (0..3).any(|k| t[k] == x && t[(k + 1) % 3] == y)
            })
            .unwrap();
        let t = [
            cube.indices[f * 3],
            cube.indices[f * 3 + 1],
            cube.indices[f * 3 + 2],
        ];
        let k = (0..3).find(|&k| t[k] == x).unwrap();
        let z = t[(k + 2) % 3];
        let mid = cube.vertices.len() as u32;
        cube.vertices.push([5.0, 0.0, 0.0]);
        cube.indices[f * 3..f * 3 + 3].copy_from_slice(&[x, mid, z]);
        cube.indices.extend([mid, y, z, mid, x, y]);
        assert!(cube.health().closed());
        assert_eq!(cube.triangle_count(), 14);
        let dropped = cube.drop_bad_faces();
        assert_eq!(dropped.broken, 1);
        assert!(cube.health().closed(), "{:?}", cube.health());
        assert_eq!(
            cube.triangle_count(),
            14,
            "the cap's place went to the split face"
        );
        assert!((cube.signed_volume_mm3() - 1000.0).abs() < 1e-3);
        let faces: Vec<[u32; 3]> = cube
            .indices
            .chunks_exact(3)
            .map(|t| [t[0], t[1], t[2]])
            .collect();
        assert!(faces.iter().all(|&t| !flat_face(&cube.vertices, t)));
    }

    #[test]
    fn saved_stl_and_obj_read_back_the_same() {
        let dir = std::env::temp_dir().join(format!("amber-save-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ball = crate::shapes::sphere(7.0);
        for name in ["ball.stl", "ball.obj"] {
            let path = dir.join(name);
            save_mesh(&ball, &path).unwrap();
            let back = load_mesh(&path).unwrap();
            assert_eq!(back.triangle_count(), ball.triangle_count(), "{name}");
            assert_eq!(back.vertices.len(), ball.vertices.len(), "{name}");
            assert!(
                (back.volume_mm3() - ball.volume_mm3()).abs() < 1e-2,
                "{name}"
            );
            assert!(back.health().closed(), "{name}");
        }
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(names.len(), 2, "no staged files left: {names:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn repair_closes_holes_and_keeps_the_volume() {
        // A box with its top taken off.
        let mut open = box_mesh([0.0; 3], [10.0, 20.0, 30.0]);
        let whole = open.volume_mm3();
        let top: Vec<usize> = (0..open.triangle_count())
            .filter(|&t| (0..3).all(|k| open.vertices[open.indices[t * 3 + k] as usize][2] > 29.9))
            .collect();
        assert_eq!(top.len(), 2);
        let keep: Vec<u32> = open
            .indices
            .chunks_exact(3)
            .enumerate()
            .filter(|(t, _)| !top.contains(t))
            .flat_map(|(_, tri)| tri.iter().copied())
            .collect();
        open.indices = keep;
        assert!(!open.health().closed());
        let health = open.repair();
        assert_eq!(health.closed_holes, 1);
        assert!(health.closed(), "{health:?}");
        assert!(
            (open.volume_mm3() - whole).abs() < 1e-2,
            "{} vs {whole}",
            open.volume_mm3()
        );
        // A closed mesh has nothing to close.
        assert_eq!(open.close_holes(), 0);
    }

    fn closed_and_out(m: &Mesh) -> bool {
        let h = m.health();
        h.closed() && h.flipped == 0 && m.signed_volume_mm3() > 0.0
    }

    #[test]
    fn orient_turns_stray_faces_and_inside_out_shells() {
        let mut m = box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 10.0]);
        m.weld(1e-4);
        // Flip three faces, then the whole mesh.
        for f in [0usize, 3, 7] {
            m.indices.swap(f * 3 + 1, f * 3 + 2);
        }
        assert!(m.health().flipped > 0);
        let before = m.clone();
        let h = m.orient();
        assert_eq!(h.flipped, 3);
        assert!(closed_and_out(&m));
        let mut inside_out = before;
        inside_out.flip_winding();
        inside_out.orient();
        assert!(closed_and_out(&inside_out));
    }

    #[test]
    fn orient_keeps_the_winding_a_strip_with_a_twist_came_with() {
        // A ring of quads with half a twist: however it is wound, one edge
        // must disagree. The file's own winding already has just that one,
        // so nothing is turned, wherever a walk from face to face would
        // have ended.
        let n = 48;
        let mut m = Mesh::empty();
        for i in 0..n {
            let a = i as f32 / n as f32 * std::f32::consts::TAU;
            let radial = [a.cos(), a.sin(), 0.0];
            let (c, s) = ((a / 2.0).cos(), (a / 2.0).sin());
            let w = [radial[0] * c * 3.0, radial[1] * c * 3.0, s * 3.0];
            let mid = [a.cos() * 20.0, a.sin() * 20.0, 0.0];
            m.vertices
                .push([mid[0] + w[0], mid[1] + w[1], mid[2] + w[2]]);
            m.vertices
                .push([mid[0] - w[0], mid[1] - w[1], mid[2] - w[2]]);
        }
        for i in 0..n as u32 {
            let (a, b) = (2 * i, 2 * i + 1);
            // The last quad closes onto the first with its sides swapped.
            let (c, d) = if i + 1 < n as u32 {
                (2 * i + 2, 2 * i + 3)
            } else {
                (1, 0)
            };
            m.indices.extend_from_slice(&[a, b, d, a, d, c]);
        }
        let before = m.indices.clone();
        let h = m.orient();
        assert_eq!(h.flipped, 0);
        assert_eq!(m.indices, before);
    }

    #[test]
    fn orient_makes_every_edge_agree_and_twice_turns_nothing_more() {
        let mut m = crate::shapes::sphere(10.0);
        m.weld(1e-4);
        let faces = m.indices.len() / 3;
        // A third of the faces turned here and there, and a whole cap.
        let mut seed = 0x9e37_79b9u32;
        for f in 0..faces {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let t = &m.indices[f * 3..f * 3 + 3];
            let top = t.iter().all(|&v| m.vertices[v as usize][2] > 6.0);
            if seed % 3 == 0 || top {
                m.indices.swap(f * 3 + 1, f * 3 + 2);
            }
        }
        assert!(m.health().flipped > 0);
        m.orient();
        let h = m.health();
        assert_eq!(h.flipped, 0);
        assert!(h.closed());
        let full = 4.0 / 3.0 * std::f32::consts::PI * 1000.0;
        let vol = m.signed_volume_mm3();
        assert!(vol > 0.9 * full && vol < 1.01 * full, "{vol}");
        let again = m.clone();
        assert_eq!(m.orient().flipped, 0);
        assert_eq!(m.indices, again.indices);
    }

    #[test]
    fn orient_keeps_a_cavity_and_unions_bodies() {
        // A hollow box: the inner shell faces in and must stay that way.
        let mut m = box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 10.0]);
        let mut cavity = box_mesh([3.0, 3.0, 3.0], [7.0, 7.0, 7.0]);
        cavity.flip_winding();
        m.append(&cavity);
        m.weld(1e-4);
        // Even with every face of the file reversed.
        m.flip_winding();
        let h = m.orient();
        assert_eq!(h.shells, 2);
        assert!(h.closed());
        let vol = m.signed_volume_mm3();
        assert!((vol - (1000.0 - 64.0)).abs() < 1.0, "{vol}");
        // A second body that is inside out on its own turns to face out.
        let mut two = box_mesh([0.0, 0.0, 0.0], [4.0, 4.0, 4.0]);
        let mut other = box_mesh([10.0, 0.0, 0.0], [14.0, 4.0, 4.0]);
        other.flip_winding();
        two.append(&other);
        two.weld(1e-4);
        two.orient();
        assert!((two.signed_volume_mm3() - 128.0).abs() < 0.5);
    }

    #[test]
    fn orient_drops_repeats_and_internal_walls() {
        let mut m = box_mesh([0.0, 0.0, 0.0], [4.0, 4.0, 4.0]);
        m.weld(1e-4);
        let extra: Vec<u32> = m.indices[0..3].to_vec();
        m.indices.extend_from_slice(&extra);
        let h = m.orient();
        assert_eq!(h.removed, 1);
        assert!(closed_and_out(&m));
        // A face and its mirror image cancel out.
        let mut wall = box_mesh([0.0, 0.0, 0.0], [4.0, 4.0, 4.0]);
        wall.weld(1e-4);
        let t = [wall.indices[0], wall.indices[1], wall.indices[2]];
        wall.indices.extend_from_slice(&[t[0], t[2], t[1]]);
        let h = wall.orient();
        assert_eq!(h.removed, 2);
        assert!(!h.closed());
    }

    #[test]
    fn an_open_mesh_is_reported_open() {
        let mut m = box_mesh([0.0, 0.0, 0.0], [4.0, 4.0, 4.0]);
        m.weld(1e-4);
        m.indices.truncate(m.indices.len() - 3);
        let h = m.orient();
        assert!(!h.closed());
        assert_eq!(h.open_edges, 3);
    }

    #[test]
    fn cube_volume_is_one_millilitre_per_centimetre() {
        let mesh = box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 10.0]);
        let ml = mesh.volume_mm3() / 1000.0;
        assert!((ml - 1.0).abs() < 1e-3, "ml {ml}");
        assert_eq!(mesh.triangle_count(), 12);
    }

    #[test]
    fn a_box_cut_in_half_keeps_both_volumes() {
        let mesh = box_mesh([0.0, 0.0, 0.0], [10.0, 20.0, 8.0]);
        let (below, above) = mesh.split_at_z(3.0);
        let whole = mesh.signed_volume_mm3();
        let low = below.signed_volume_mm3();
        let high = above.signed_volume_mm3();
        assert!(low > 0.0, "lower piece inside out: {low}");
        assert!(high > 0.0, "upper piece inside out: {high}");
        assert!((low - 10.0 * 20.0 * 3.0).abs() < 2.0, "lower {low}");
        assert!((high - 10.0 * 20.0 * 5.0).abs() < 2.0, "upper {high}");
        assert!(
            (low + high - whole).abs() < 2.0,
            "sum {low}+{high} vs {whole}"
        );
    }

    #[test]
    fn a_hollow_box_cavity_sits_inside_and_stops_at_the_caps() {
        let mesh = box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 10.0]);
        let cavity = cavity_shell(&mesh, 2.0, 1.5, 8.5).expect("cavity");
        assert!(
            cavity.signed_volume_mm3() < 0.0,
            "the cavity should subtract, volume {}",
            cavity.signed_volume_mm3()
        );
        let (min, max) = cavity.bounds().unwrap();
        assert!(min[2] >= 1.4 && max[2] <= 8.6, "z bounds {min:?} {max:?}");
        assert!(min[0] > 0.3 && max[0] < 9.7, "the void should sit inside x");
        assert!(
            mesh_contains(&cavity, [5.0, 5.0, 5.0]),
            "the middle of the hollow is not empty"
        );
        assert!(
            !mesh_contains(&cavity, [0.4, 5.0, 5.0]),
            "the wall was carved out"
        );
        assert!(
            !mesh_contains(&cavity, [5.0, 5.0, 9.2]),
            "the top cap was hollowed"
        );
    }

    fn mesh_contains(mesh: &Mesh, origin: [f32; 3]) -> bool {
        let dir = [1.0, 0.017, 0.011];
        let mut hits = 0i32;
        for tri in mesh.indices.chunks_exact(3) {
            let a = mesh.vertices[tri[0] as usize];
            let b = mesh.vertices[tri[1] as usize];
            let c = mesh.vertices[tri[2] as usize];
            if ray_hits_triangle(origin, dir, a, b, c) {
                hits += 1;
            }
        }
        hits % 2 == 1
    }

    fn ray_hits_triangle(
        origin: [f32; 3],
        dir: [f32; 3],
        a: [f32; 3],
        b: [f32; 3],
        c: [f32; 3],
    ) -> bool {
        let e1 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let e2 = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let p = [
            dir[1] * e2[2] - dir[2] * e2[1],
            dir[2] * e2[0] - dir[0] * e2[2],
            dir[0] * e2[1] - dir[1] * e2[0],
        ];
        let det = e1[0] * p[0] + e1[1] * p[1] + e1[2] * p[2];
        if det.abs() < 1e-8 {
            return false;
        }
        let inv = 1.0 / det;
        let tvec = [origin[0] - a[0], origin[1] - a[1], origin[2] - a[2]];
        let u = (tvec[0] * p[0] + tvec[1] * p[1] + tvec[2] * p[2]) * inv;
        if !(0.0..=1.0).contains(&u) {
            return false;
        }
        let q = [
            tvec[1] * e1[2] - tvec[2] * e1[1],
            tvec[2] * e1[0] - tvec[0] * e1[2],
            tvec[0] * e1[1] - tvec[1] * e1[0],
        ];
        let v = (dir[0] * q[0] + dir[1] * q[1] + dir[2] * q[2]) * inv;
        if v < 0.0 || u + v > 1.0 {
            return false;
        }
        let t = (e2[0] * q[0] + e2[1] * q[1] + e2[2] * q[2]) * inv;
        t > 1e-4
    }

    #[test]
    fn two_separate_boxes_split_into_two_shells() {
        let mut mesh = box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 10.0]);
        mesh.append(&box_mesh([14.0, 0.0, 0.0], [20.0, 8.0, 6.0]));
        let shells = connected_shells(&mesh);
        assert_eq!(shells.len(), 2);
        let mut volumes: Vec<f32> = shells.iter().map(|s| s.volume_mm3()).collect();
        volumes.sort_by(|a, b| a.total_cmp(b));
        assert!((volumes[0] - 8.0 * 6.0 * 6.0).abs() < 1.0, "{}", volumes[0]);
        assert!((volumes[1] - 1000.0).abs() < 1.0, "{}", volumes[1]);
    }

    #[test]
    fn a_single_box_is_one_shell() {
        let mesh = box_mesh([0.0, 0.0, 0.0], [4.0, 5.0, 6.0]);
        assert_eq!(connected_shells(&mesh).len(), 1);
    }

    #[test]
    fn boolean_union_difference_and_intersection_keep_the_box_volumes() {
        let a = box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 10.0]);
        let b = box_mesh([5.0, 0.0, 0.0], [15.0, 10.0, 10.0]);
        let union = mesh_boolean(&a, &b, BooleanOp::Union).unwrap();
        let difference = mesh_boolean(&a, &b, BooleanOp::Difference).unwrap();
        let cut = box_mesh([3.0, 3.0, 3.0], [7.0, 7.0, 7.0]);
        let intersection = mesh_boolean(&a, &cut, BooleanOp::Intersection).unwrap();
        let near = |mesh: &Mesh, expect: f32| {
            let got = mesh.volume_mm3();
            assert!(
                (got - expect).abs() / expect < 0.08,
                "volume {got} expected {expect}"
            );
        };
        near(&union, 1500.0);
        near(&difference, 500.0);
        near(&intersection, 64.0);
        assert!(
            mesh_boolean(
                &a,
                &box_mesh([20.0, 0.0, 0.0], [24.0, 4.0, 4.0]),
                BooleanOp::Intersection
            )
            .is_none()
        );
    }
}
