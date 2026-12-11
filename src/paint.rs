//! Paint on a model's surface: where supports must go or must not go, and
//! where a texture is pressed into the surface.
//!
//! Paint lives on the model's own triangles. A brush splits a triangle into
//! four, and those again, only where the rim of the brush crosses it, so a
//! big flat face takes a round dab without the model gaining a triangle.
//! Each piece holds one small state with a few bits per kind of paint.

use crate::bvh::closest_on_triangle;
use crate::mesh::Mesh;
use glam::{Mat4, Vec3};
use std::collections::{BTreeMap, HashMap, VecDeque};

/// Supports must go here.
pub const ENFORCE: u8 = 1;
/// No support may touch here.
pub const BLOCK: u8 = 2;
/// Both support states.
pub const SUPPORTS: u8 = ENFORCE | BLOCK;
/// A texture is pressed in here.
pub const TEXTURE: u8 = 4;
/// Every bit paint uses.
pub const ALL: u8 = SUPPORTS | TEXTURE;

/// How many times a triangle may be split: 4^12 pieces would be the most.
const DEEPEST: u8 = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Node {
    Leaf(u8),
    /// Four children stored one after another from this index: the corner
    /// pieces at the first, second and third corner, then the middle one.
    Split(u32),
}

/// The paint on one model.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Paint {
    /// Triangles in the mesh the paint was laid on. Paint does not carry
    /// over to a different mesh.
    faces: u32,
    roots: BTreeMap<u32, u32>,
    nodes: Vec<Node>,
}

fn corners(mesh: &Mesh, face: usize) -> [Vec3; 3] {
    let t = &mesh.indices[face * 3..face * 3 + 3];
    [0, 1, 2].map(|k| Vec3::from_array(mesh.vertices[t[k] as usize]))
}

fn children(tri: [Vec3; 3]) -> [[Vec3; 3]; 4] {
    let [a, b, c] = tri;
    let (ab, bc, ca) = ((a + b) * 0.5, (b + c) * 0.5, (c + a) * 0.5);
    [[a, ab, ca], [ab, b, bc], [ca, bc, c], [ab, bc, ca]]
}

/// Barycentric weights of `p` (projected onto the plane) in `tri`.
fn barycentric(tri: [Vec3; 3], p: Vec3) -> [f32; 3] {
    let [a, b, c] = tri;
    let (v0, v1, v2) = (b - a, c - a, p - a);
    let (d00, d01, d11) = (v0.dot(v0), v0.dot(v1), v1.dot(v1));
    let (d20, d21) = (v2.dot(v0), v2.dot(v1));
    let denom = d00 * d11 - d01 * d01;
    if denom.abs() < 1e-20 {
        return [1.0, 0.0, 0.0];
    }
    let v = (d11 * d20 - d01 * d21) / denom;
    let w = (d00 * d21 - d01 * d20) / denom;
    [1.0 - v - w, v, w]
}

impl Paint {
    pub fn new(mesh: &Mesh) -> Paint {
        Paint {
            faces: (mesh.indices.len() / 3) as u32,
            ..Paint::default()
        }
    }

    /// Whether this paint was laid on `mesh`.
    pub fn fits(&self, mesh: &Mesh) -> bool {
        self.faces as usize == mesh.indices.len() / 3
    }

    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    /// Whether any piece carries paint in the bits `mask`.
    pub fn has(&self, mask: u8) -> bool {
        self.roots
            .values()
            .any(|&root| self.subtree_has(root, mask))
    }

    fn subtree_has(&self, node: u32, mask: u8) -> bool {
        match self.nodes[node as usize] {
            Node::Leaf(state) => state & mask != 0,
            Node::Split(first) => (0..4).any(|k| self.subtree_has(first + k, mask)),
        }
    }

    /// The paint at barycentric weights `bary` on face `face`.
    pub fn state(&self, face: u32, bary: [f32; 3]) -> u8 {
        let Some(&root) = self.roots.get(&face) else {
            return 0;
        };
        let [mut u, mut v, mut w] = bary;
        let mut node = root;
        loop {
            match self.nodes[node as usize] {
                Node::Leaf(state) => return state,
                Node::Split(first) => {
                    let (k, nu, nv, nw) = if u >= 0.5 {
                        (0, 2.0 * u - 1.0, 2.0 * v, 2.0 * w)
                    } else if v >= 0.5 {
                        (1, 2.0 * u, 2.0 * v - 1.0, 2.0 * w)
                    } else if w >= 0.5 {
                        (2, 2.0 * u, 2.0 * v, 2.0 * w - 1.0)
                    } else {
                        (3, 1.0 - 2.0 * w, 1.0 - 2.0 * u, 1.0 - 2.0 * v)
                    };
                    node = first + k;
                    (u, v, w) = (nu, nv, nw);
                }
            }
        }
    }

    /// The paint where `p` lies on face `face`, whose corners are `tri` in
    /// the same frame as `p`.
    pub fn state_at(&self, face: u32, tri: [Vec3; 3], p: Vec3) -> u8 {
        if !self.roots.contains_key(&face) {
            return 0;
        }
        self.state(face, barycentric(tri, p))
    }

    /// Sets the bits `mask` to `value` on every piece of `mesh` within
    /// `radius` of `center`. The rim is followed to about a tenth of the
    /// radius. Returns whether anything changed.
    pub fn brush(&mut self, mesh: &Mesh, center: Vec3, radius: f32, mask: u8, value: u8) -> bool {
        let faces: Vec<u32> = (0..(mesh.indices.len() / 3) as u32).collect();
        self.brush_faces(mesh, &faces, Mat4::IDENTITY, center, radius, mask, value)
    }

    /// [`Paint::brush`] over the listed faces only, with the mesh placed by
    /// `place` and the dab given in that placed frame, so a stretched model
    /// still takes a round dab.
    #[allow(clippy::too_many_arguments)]
    pub fn brush_faces(
        &mut self,
        mesh: &Mesh,
        faces: &[u32],
        place: Mat4,
        center: Vec3,
        radius: f32,
        mask: u8,
        value: u8,
    ) -> bool {
        if !self.fits(mesh) {
            *self = Paint::new(mesh);
        }
        if !(radius.is_finite() && radius > 0.0) || !center.is_finite() {
            return false;
        }
        let r2 = radius * radius;
        // Thin triangles split into thin pieces, so the rim is followed
        // closely: a coarser rim leaves hairs along the edge of the paint.
        let finest = (radius * 0.1).max(0.01);
        let lo = center - Vec3::splat(radius);
        let hi = center + Vec3::splat(radius);
        let mut changed = false;
        for &face in faces {
            if face >= self.faces {
                continue;
            }
            let tri = corners(mesh, face as usize).map(|p| place.transform_point3(p));
            let (min, max) = (
                tri[0].min(tri[1]).min(tri[2]),
                tri[0].max(tri[1]).max(tri[2]),
            );
            if min.cmpgt(hi).any() || max.cmplt(lo).any() {
                continue;
            }
            if (closest_on_triangle(center, tri[0], tri[1], tri[2]) - center).length_squared() > r2
            {
                continue;
            }
            let root = match self.roots.get(&face) {
                Some(&root) => root,
                // Taking paint off bare surface changes nothing.
                None if value & mask == 0 => continue,
                None => {
                    self.nodes.push(Node::Leaf(0));
                    let root = (self.nodes.len() - 1) as u32;
                    self.roots.insert(face, root);
                    root
                }
            };
            changed |= self.brush_node(root, tri, 0, center, r2, finest, mask, value);
            if self.nodes[root as usize] == Node::Leaf(0) {
                self.roots.remove(&face);
            }
        }
        self.tidy();
        changed
    }

    #[allow(clippy::too_many_arguments)]
    fn brush_node(
        &mut self,
        node: u32,
        tri: [Vec3; 3],
        depth: u8,
        center: Vec3,
        r2: f32,
        finest: f32,
        mask: u8,
        value: u8,
    ) -> bool {
        if tri.iter().all(|p| (*p - center).length_squared() <= r2) {
            return self.set_all(node, mask, value);
        }
        if (closest_on_triangle(center, tri[0], tri[1], tri[2]) - center).length_squared() > r2 {
            return false;
        }
        let longest = (tri[0] - tri[1])
            .length_squared()
            .max((tri[1] - tri[2]).length_squared())
            .max((tri[2] - tri[0]).length_squared())
            .sqrt();
        if longest <= finest || depth >= DEEPEST {
            let middle = (tri[0] + tri[1] + tri[2]) / 3.0;
            if (middle - center).length_squared() <= r2 {
                return self.set_all(node, mask, value);
            }
            return false;
        }
        let first = match self.nodes[node as usize] {
            Node::Split(first) => first,
            // Already painted this way all over: nothing to split.
            Node::Leaf(state) if state & mask == value & mask => return false,
            Node::Leaf(state) => {
                let first = self.nodes.len() as u32;
                self.nodes.extend([Node::Leaf(state); 4]);
                self.nodes[node as usize] = Node::Split(first);
                first
            }
        };
        let mut changed = false;
        for (k, child) in children(tri).into_iter().enumerate() {
            changed |= self.brush_node(
                first + k as u32,
                child,
                depth + 1,
                center,
                r2,
                finest,
                mask,
                value,
            );
        }
        self.collapse(node);
        changed
    }

    fn set_all(&mut self, node: u32, mask: u8, value: u8) -> bool {
        match self.nodes[node as usize] {
            Node::Leaf(state) => {
                let next = (state & !mask) | (value & mask);
                self.nodes[node as usize] = Node::Leaf(next);
                next != state
            }
            Node::Split(first) => {
                let mut changed = false;
                for k in 0..4 {
                    changed |= self.set_all(first + k, mask, value);
                }
                self.collapse(node);
                changed
            }
        }
    }

    /// Merges four children that ended up alike.
    fn collapse(&mut self, node: u32) {
        if let Node::Split(first) = self.nodes[node as usize]
            && let Node::Leaf(state) = self.nodes[first as usize]
            && (1..4).all(|k| self.nodes[(first + k) as usize] == Node::Leaf(state))
        {
            self.nodes[node as usize] = Node::Leaf(state);
        }
    }

    /// Paints whole faces.
    pub fn fill(&mut self, mesh: &Mesh, faces: &[u32], mask: u8, value: u8) -> bool {
        if !self.fits(mesh) {
            *self = Paint::new(mesh);
        }
        let mut changed = false;
        for &face in faces {
            if face >= self.faces {
                continue;
            }
            let root = match self.roots.get(&face) {
                Some(&root) => root,
                None if value & mask == 0 => continue,
                None => {
                    self.nodes.push(Node::Leaf(0));
                    let root = (self.nodes.len() - 1) as u32;
                    self.roots.insert(face, root);
                    root
                }
            };
            changed |= self.set_all(root, mask, value);
            if self.nodes[root as usize] == Node::Leaf(0) {
                self.roots.remove(&face);
            }
        }
        self.tidy();
        changed
    }

    /// Takes the paint in bits `mask` off everywhere.
    pub fn clear(&mut self, mask: u8) -> bool {
        let faces: Vec<u32> = self.roots.keys().copied().collect();
        let mut changed = false;
        for face in faces {
            let root = self.roots[&face];
            changed |= self.set_all(root, mask, 0);
            if self.nodes[root as usize] == Node::Leaf(0) {
                self.roots.remove(&face);
            }
        }
        self.tidy();
        changed
    }

    /// Every painted piece with any of the bits `mask`, as its corners in
    /// the mesh's frame, its face, and its state.
    pub fn pieces(&self, mesh: &Mesh, mask: u8, mut each: impl FnMut([Vec3; 3], u32, u8)) {
        if !self.fits(mesh) {
            return;
        }
        for (&face, &root) in &self.roots {
            self.walk(root, corners(mesh, face as usize), &mut |tri, state| {
                if state & mask != 0 {
                    each(tri, face, state);
                }
            });
        }
    }

    fn walk(&self, node: u32, tri: [Vec3; 3], each: &mut impl FnMut([Vec3; 3], u8)) {
        match self.nodes[node as usize] {
            Node::Leaf(state) => each(tri, state),
            Node::Split(first) => {
                for (k, child) in children(tri).into_iter().enumerate() {
                    self.walk(first + k as u32, child, each);
                }
            }
        }
    }

    /// Drops pieces nothing points at any more, once they pile up.
    fn tidy(&mut self) {
        let live = self.roots.values().map(|&r| self.count(r)).sum::<usize>();
        if self.nodes.len() < 1024 || self.nodes.len() < live * 2 {
            return;
        }
        let mut nodes = Vec::with_capacity(live);
        let roots: Vec<(u32, u32)> = self.roots.iter().map(|(&f, &r)| (f, r)).collect();
        for (face, root) in roots {
            nodes.push(Node::Leaf(0));
            let at = (nodes.len() - 1) as u32;
            self.copy_into(root, at, &mut nodes);
            self.roots.insert(face, at);
        }
        self.nodes = nodes;
    }

    fn count(&self, node: u32) -> usize {
        match self.nodes[node as usize] {
            Node::Leaf(_) => 1,
            Node::Split(first) => 1 + (0..4).map(|k| self.count(first + k)).sum::<usize>(),
        }
    }

    fn copy_into(&self, from: u32, to: u32, nodes: &mut Vec<Node>) {
        match self.nodes[from as usize] {
            Node::Leaf(state) => nodes[to as usize] = Node::Leaf(state),
            Node::Split(first) => {
                let fresh = nodes.len() as u32;
                nodes.extend([Node::Leaf(0); 4]);
                nodes[to as usize] = Node::Split(fresh);
                for k in 0..4 {
                    self.copy_into(first + k, fresh + k, nodes);
                }
            }
        }
    }

    /// A compact form for saving: a header, then each painted face and its
    /// pieces depth first, one byte each (a state, or 0x80 for a split).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"APNT");
        out.push(1);
        out.extend_from_slice(&self.faces.to_le_bytes());
        out.extend_from_slice(&(self.roots.len() as u32).to_le_bytes());
        for (&face, &root) in &self.roots {
            out.extend_from_slice(&face.to_le_bytes());
            self.write(root, &mut out);
        }
        out
    }

    fn write(&self, node: u32, out: &mut Vec<u8>) {
        match self.nodes[node as usize] {
            Node::Leaf(state) => out.push(state & 0x7f),
            Node::Split(first) => {
                out.push(0x80);
                for k in 0..4 {
                    self.write(first + k, out);
                }
            }
        }
    }

    pub fn from_bytes(raw: &[u8]) -> Option<Paint> {
        if raw.len() < 13 || &raw[..4] != b"APNT" || raw[4] != 1 {
            return None;
        }
        let faces = u32::from_le_bytes(raw[5..9].try_into().ok()?);
        let count = u32::from_le_bytes(raw[9..13].try_into().ok()?);
        let mut paint = Paint {
            faces,
            ..Paint::default()
        };
        let mut at = 13;
        for _ in 0..count {
            let face = u32::from_le_bytes(raw.get(at..at + 4)?.try_into().ok()?);
            at += 4;
            if face >= faces {
                return None;
            }
            paint.nodes.push(Node::Leaf(0));
            let root = (paint.nodes.len() - 1) as u32;
            paint.read(raw, &mut at, root, 0)?;
            paint.roots.insert(face, root);
        }
        (at == raw.len()).then_some(paint)
    }

    fn read(&mut self, raw: &[u8], at: &mut usize, node: u32, depth: u8) -> Option<()> {
        let byte = *raw.get(*at)?;
        *at += 1;
        if byte & 0x80 == 0 {
            self.nodes[node as usize] = Node::Leaf(byte & ALL);
            return Some(());
        }
        if depth >= DEEPEST {
            return None;
        }
        let first = self.nodes.len() as u32;
        self.nodes.extend([Node::Leaf(0); 4]);
        self.nodes[node as usize] = Node::Split(first);
        for k in 0..4 {
            self.read(raw, at, first + k, depth + 1)?;
        }
        Some(())
    }
}

/// The faces of `faces` joined to `seed` through edges shared among them:
/// the patch of surface a brush touches, without the far side of a thin
/// wall that also falls inside its reach.
pub fn joined(mesh: &Mesh, faces: &[u32], seed: u32) -> Vec<u32> {
    if !faces.contains(&seed) {
        return faces.to_vec();
    }
    let key = |i: u32| mesh.vertices[i as usize].map(|c| (c * 1.0e4).round() as i64);
    let mut by_edge: HashMap<([i64; 3], [i64; 3]), Vec<u32>> =
        HashMap::with_capacity(faces.len() * 3);
    let edges = |f: u32| {
        let t = &mesh.indices[f as usize * 3..f as usize * 3 + 3];
        [0, 1, 2].map(|k| {
            let (a, b) = (key(t[k]), key(t[(k + 1) % 3]));
            if a <= b { (a, b) } else { (b, a) }
        })
    };
    for &f in faces {
        for edge in edges(f) {
            by_edge.entry(edge).or_default().push(f);
        }
    }
    let mut seen: std::collections::HashSet<u32> = std::collections::HashSet::from([seed]);
    let mut queue = VecDeque::from([seed]);
    let mut out = Vec::new();
    while let Some(f) = queue.pop_front() {
        out.push(f);
        for edge in edges(f) {
            for &g in by_edge.get(&edge).map(Vec::as_slice).unwrap_or(&[]) {
                if seen.insert(g) {
                    queue.push_back(g);
                }
            }
        }
    }
    out
}

/// Which faces share an edge, with corners welded by position so the
/// faces of an unwelded (STL) mesh find each other. Built once per mesh, so
/// a fill does not weld the whole model again.
#[derive(Clone, Debug, Default)]
pub struct Links {
    start: Vec<u32>,
    list: Vec<u32>,
}

impl Links {
    pub fn build(mesh: &Mesh) -> Links {
        let faces = mesh.indices.len() / 3;
        let mut ids: HashMap<[i64; 3], u32> = HashMap::with_capacity(mesh.vertices.len());
        let welded: Vec<u32> = mesh
            .vertices
            .iter()
            .map(|v| {
                let next = ids.len() as u32;
                *ids.entry(v.map(|c| (c * 1.0e4).round() as i64))
                    .or_insert(next)
            })
            .collect();
        let mut edges: Vec<(u64, u32)> = Vec::with_capacity(faces * 3);
        for f in 0..faces {
            let t = &mesh.indices[f * 3..f * 3 + 3];
            for k in 0..3 {
                let (a, b) = (welded[t[k] as usize], welded[t[(k + 1) % 3] as usize]);
                if a != b {
                    edges.push(((u64::from(a.min(b)) << 32) | u64::from(a.max(b)), f as u32));
                }
            }
        }
        edges.sort_unstable();
        let mut pairs: Vec<(u32, u32)> = Vec::with_capacity(edges.len());
        let mut i = 0;
        while i < edges.len() {
            let mut j = i + 1;
            while j < edges.len() && edges[j].0 == edges[i].0 {
                j += 1;
            }
            // Two faces on a sound edge; a few more where the mesh is
            // non-manifold, but never a runaway fan.
            let group = &edges[i..j.min(i + 8)];
            for (x, &(_, f)) in group.iter().enumerate() {
                for &(_, g) in &group[x + 1..] {
                    if f != g {
                        pairs.push((f, g));
                        pairs.push((g, f));
                    }
                }
            }
            i = j;
        }
        pairs.sort_unstable();
        pairs.dedup();
        let mut start = vec![0u32; faces + 1];
        for &(f, _) in &pairs {
            start[f as usize + 1] += 1;
        }
        for f in 0..faces {
            start[f + 1] += start[f];
        }
        Links {
            start,
            list: pairs.into_iter().map(|(_, g)| g).collect(),
        }
    }

    /// Whether these links were built for `mesh`.
    pub fn fits(&self, mesh: &Mesh) -> bool {
        self.start.len() == mesh.indices.len() / 3 + 1
    }

    fn of(&self, face: u32) -> &[u32] {
        let f = face as usize;
        match (self.start.get(f), self.start.get(f + 1)) {
            (Some(&a), Some(&b)) => &self.list[a as usize..b as usize],
            _ => &[],
        }
    }
}

/// Faces reachable from `seed` across shared edges whose normals stay within
/// `angle_deg` of the seed's: a flat face and anything gently curved with it.
pub fn similar_faces(mesh: &Mesh, links: &Links, seed: u32, angle_deg: f32) -> Vec<u32> {
    let faces = mesh.indices.len() / 3;
    if seed as usize >= faces || !links.fits(mesh) {
        return Vec::new();
    }
    let normal = |f: u32| {
        let [a, b, c] = corners(mesh, f as usize);
        (b - a).cross(c - a).normalize_or_zero()
    };
    let target = normal(seed);
    let limit = angle_deg.clamp(0.0, 180.0).to_radians().cos();
    let mut seen = vec![false; faces];
    seen[seed as usize] = true;
    let mut queue = VecDeque::from([seed]);
    let mut out = Vec::new();
    while let Some(f) = queue.pop_front() {
        out.push(f);
        for &g in links.of(f) {
            if !seen[g as usize] && normal(g).dot(target) >= limit - 1e-6 {
                seen[g as usize] = true;
                queue.push_back(g);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::box_mesh;

    fn painted_area(paint: &Paint, mesh: &Mesh, mask: u8) -> f32 {
        let mut area = 0.0;
        paint.pieces(mesh, mask, |[a, b, c], _, _| {
            area += (b - a).cross(c - a).length() * 0.5
        });
        area
    }

    #[test]
    fn a_round_dab_on_a_big_face_comes_out_round() {
        let mesh = box_mesh([0.0; 3], [100.0, 100.0, 10.0]);
        let mut paint = Paint::new(&mesh);
        // A 10 mm dab in the middle of the 100 mm top, made of two triangles.
        assert!(paint.brush(&mesh, Vec3::new(50.0, 50.0, 10.0), 10.0, SUPPORTS, BLOCK));
        let area = painted_area(&paint, &mesh, BLOCK);
        let circle = std::f32::consts::PI * 100.0;
        assert!((area - circle).abs() < circle * 0.08, "{area} vs {circle}");
        // Inside and outside the dab, through the query.
        let top = (0..mesh.indices.len() / 3)
            .find(|&f| {
                let [a, b, c] = corners(&mesh, f);
                a.z > 9.9 && b.z > 9.9 && c.z > 9.9
            })
            .unwrap();
        let tri = corners(&mesh, top);
        for (p, want) in [
            (Vec3::new(50.0, 50.0, 10.0), BLOCK),
            (Vec3::new(5.0, 95.0, 10.0), 0),
        ] {
            let (face, tri) = (0..mesh.indices.len() / 3)
                .map(|f| (f as u32, corners(&mesh, f)))
                .find(|(_, t)| {
                    let b = barycentric(*t, p);
                    t.iter().all(|v| v.z > 9.9) && b.iter().all(|&x| x >= -1e-4)
                })
                .unwrap();
            assert_eq!(paint.state_at(face, tri, p), want, "{p}");
        }
        let _ = tri;
        // The model has not gained a triangle.
        assert_eq!(mesh.indices.len(), 36);
    }

    #[test]
    fn channels_paint_and_erase_on_their_own() {
        let mesh = box_mesh([0.0; 3], [20.0, 20.0, 20.0]);
        let mut paint = Paint::new(&mesh);
        let centre = Vec3::new(10.0, 10.0, 20.0);
        paint.brush(&mesh, centre, 4.0, SUPPORTS, ENFORCE);
        paint.brush(&mesh, centre, 3.0, TEXTURE, TEXTURE);
        assert!(paint.has(ENFORCE) && paint.has(TEXTURE) && !paint.has(BLOCK));
        // Blocking over enforcing replaces it; the texture stays.
        paint.brush(&mesh, centre, 4.0, SUPPORTS, BLOCK);
        assert!(!paint.has(ENFORCE) && paint.has(BLOCK) && paint.has(TEXTURE));
        // Erasing supports leaves the texture.
        paint.brush(&mesh, centre, 5.0, SUPPORTS, 0);
        assert!(!paint.has(SUPPORTS) && paint.has(TEXTURE));
        assert!(paint.clear(TEXTURE));
        assert!(paint.is_empty());
        assert!(!paint.clear(TEXTURE));
    }

    #[test]
    fn painting_the_same_spot_twice_changes_nothing() {
        let mesh = box_mesh([0.0; 3], [20.0, 20.0, 20.0]);
        let mut paint = Paint::new(&mesh);
        let centre = Vec3::new(10.0, 10.0, 20.0);
        assert!(paint.brush(&mesh, centre, 4.0, SUPPORTS, BLOCK));
        let before = paint.clone();
        assert!(!paint.brush(&mesh, centre, 4.0, SUPPORTS, BLOCK));
        assert_eq!(
            painted_area(&paint, &mesh, BLOCK),
            painted_area(&before, &mesh, BLOCK)
        );
    }

    #[test]
    fn a_dab_over_an_edge_paints_both_faces() {
        let mesh = box_mesh([0.0; 3], [20.0, 20.0, 20.0]);
        let mut paint = Paint::new(&mesh);
        paint.brush(&mesh, Vec3::new(10.0, 0.0, 20.0), 3.0, TEXTURE, TEXTURE);
        // A quarter ball on the top and a quarter on the front: two half discs.
        let area = painted_area(&paint, &mesh, TEXTURE);
        let expect = std::f32::consts::PI * 9.0;
        assert!((area - expect).abs() < expect * 0.1, "{area} vs {expect}");
    }

    #[test]
    fn saving_and_loading_keeps_every_piece() {
        let mesh = box_mesh([0.0; 3], [40.0, 40.0, 40.0]);
        let mut paint = Paint::new(&mesh);
        paint.brush(&mesh, Vec3::new(20.0, 20.0, 40.0), 6.0, SUPPORTS, ENFORCE);
        paint.brush(&mesh, Vec3::new(0.0, 20.0, 20.0), 9.0, TEXTURE, TEXTURE);
        paint.brush(&mesh, Vec3::new(0.0, 25.0, 20.0), 3.0, TEXTURE, 0);
        let bytes = paint.to_bytes();
        let back = Paint::from_bytes(&bytes).unwrap();
        assert_eq!(back.to_bytes(), bytes);
        for mask in [ENFORCE, TEXTURE] {
            assert!(
                (painted_area(&back, &mesh, mask) - painted_area(&paint, &mesh, mask)).abs() < 1e-3
            );
        }
        assert!(Paint::from_bytes(&bytes[..bytes.len() - 1]).is_none());
        assert!(Paint::from_bytes(b"nope").is_none());
    }

    #[test]
    fn paint_does_not_carry_over_to_another_mesh() {
        let mesh = box_mesh([0.0; 3], [20.0, 20.0, 20.0]);
        let mut paint = Paint::new(&mesh);
        paint.brush(&mesh, Vec3::new(10.0, 10.0, 20.0), 4.0, SUPPORTS, BLOCK);
        let mut other = mesh.clone();
        other.append(&box_mesh([30.0; 3], [31.0; 3]));
        assert!(!paint.fits(&other));
        let mut count = 0;
        paint.pieces(&other, ALL, |_, _, _| count += 1);
        assert_eq!(count, 0);
    }

    #[test]
    fn smart_fill_stops_at_sharp_edges() {
        let mesh = box_mesh([0.0; 3], [20.0, 20.0, 20.0]);
        let top = (0..12u32)
            .find(|&f| corners(&mesh, f as usize).iter().all(|v| v.z > 19.9))
            .unwrap();
        let links = Links::build(&mesh);
        assert!(links.fits(&mesh));
        assert_eq!(similar_faces(&mesh, &links, top, 30.0).len(), 2);
        assert_eq!(similar_faces(&mesh, &links, top, 91.0).len(), 10);
        let mut paint = Paint::new(&mesh);
        paint.fill(
            &mesh,
            &similar_faces(&mesh, &links, top, 30.0),
            SUPPORTS,
            BLOCK,
        );
        assert!((painted_area(&paint, &mesh, BLOCK) - 400.0).abs() < 1e-2);
    }

    #[test]
    fn a_dab_stays_on_the_side_it_touches() {
        // A 1 mm plate: a 3 mm dab on top reaches the underside too, but
        // only the top is joined to the spot under the brush.
        let mesh = box_mesh([0.0; 3], [20.0, 20.0, 1.0]);
        let near: Vec<u32> = (0..12).collect();
        let top = (0..12u32)
            .find(|&f| corners(&mesh, f as usize).iter().all(|v| v.z > 0.9))
            .unwrap();
        let patch = joined(&mesh, &near, top);
        // Everything is joined through the sides when they are in reach.
        assert_eq!(patch.len(), 12);
        let no_sides: Vec<u32> = (0..12u32)
            .filter(|&f| {
                let c = corners(&mesh, f as usize);
                c.iter().all(|v| v.z > 0.9) || c.iter().all(|v| v.z < 0.1)
            })
            .collect();
        let patch = joined(&mesh, &no_sides, top);
        assert_eq!(patch.len(), 2);
        assert!(
            patch
                .iter()
                .all(|&f| corners(&mesh, f as usize).iter().all(|v| v.z > 0.9))
        );
    }

    #[test]
    fn heavy_painting_stays_tidy() {
        let mesh = box_mesh([0.0; 3], [50.0, 50.0, 10.0]);
        let mut paint = Paint::new(&mesh);
        for i in 0..200 {
            let x = 5.0 + (i % 40) as f32;
            paint.brush(
                &mesh,
                Vec3::new(x, 25.0, 10.0),
                2.0,
                TEXTURE,
                if i % 3 == 0 { 0 } else { TEXTURE },
            );
        }
        let live: usize = paint.roots.values().map(|&r| paint.count(r)).sum();
        assert!(
            paint.nodes.len() <= live * 2 + 1024,
            "{} nodes, {live} live",
            paint.nodes.len()
        );
    }
}
