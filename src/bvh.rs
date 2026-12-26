//! Bounding volume hierarchy over a triangle soup.
//!
//! Supports ask the mesh a lot of questions: where does a ray land, is this
//! branch clear of the model, how far is the nearest wall, is this point
//! inside. A linear scan answers each in O(triangles); the tree answers them
//! in roughly O(log triangles). It is built once per model pose with binned
//! surface-area heuristic splits, and large halves are built in parallel.

use glam::Vec3;

/// Ray hit on the mesh.
#[derive(Clone, Copy, Debug)]
pub struct Hit {
    /// Distance along the ray, in units of the ray direction's length.
    pub t: f32,
    /// Index of the triangle in the source mesh (index buffer order / 3).
    pub tri: u32,
    pub point: Vec3,
    /// Unit geometric normal, following the triangle's winding.
    pub normal: Vec3,
}

#[derive(Clone, Copy, Debug)]
struct Node {
    min: Vec3,
    max: Vec3,
    /// Leaf: first triangle. Inner: index of the left child (right is +1).
    first: u32,
    /// Leaf: triangle count. Inner: 0.
    count: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Bvh {
    nodes: Vec<Node>,
    /// Triangle corners in tree order.
    tris: Vec<[Vec3; 3]>,
    /// Source triangle index for each slot in `tris`.
    ids: Vec<u32>,
}

const LEAF: usize = 4;
const BINS: usize = 12;

#[derive(Clone, Copy)]
struct Prim {
    min: Vec3,
    max: Vec3,
    center: Vec3,
    id: u32,
}

struct Built {
    nodes: Vec<Node>,
    order: Vec<u32>,
}

impl Bvh {
    pub fn build(vertices: &[[f32; 3]], indices: &[u32]) -> Self {
        use rayon::prelude::*;

        let mut prims: Vec<Prim> = indices
            .par_chunks_exact(3)
            .enumerate()
            .filter_map(|(i, tri)| {
                let a = Vec3::from_array(*vertices.get(tri[0] as usize)?);
                let b = Vec3::from_array(*vertices.get(tri[1] as usize)?);
                let c = Vec3::from_array(*vertices.get(tri[2] as usize)?);
                if !(a.is_finite() && b.is_finite() && c.is_finite()) {
                    return None;
                }
                let min = a.min(b).min(c);
                let max = a.max(b).max(c);
                Some(Prim {
                    min,
                    max,
                    center: (min + max) * 0.5,
                    id: i as u32,
                })
            })
            .collect();
        if prims.is_empty() {
            return Self::default();
        }
        let built = build_node(&mut prims);
        let tris: Vec<[Vec3; 3]> = built
            .order
            .par_iter()
            .map(|&id| {
                let i = id as usize * 3;
                [
                    Vec3::from_array(vertices[indices[i] as usize]),
                    Vec3::from_array(vertices[indices[i + 1] as usize]),
                    Vec3::from_array(vertices[indices[i + 2] as usize]),
                ]
            })
            .collect();
        Self {
            nodes: built.nodes,
            tris,
            ids: built.order,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.tris.is_empty()
    }

    pub fn triangle_count(&self) -> usize {
        self.tris.len()
    }

    /// Bounds of the whole mesh.
    pub fn bounds(&self) -> Option<(Vec3, Vec3)> {
        self.nodes.first().map(|n| (n.min, n.max))
    }

    /// Nearest hit along `origin + dir * t` for `t` in `(0, t_max]`. Both faces count.
    pub fn raycast(&self, origin: Vec3, dir: Vec3, t_max: f32) -> Option<Hit> {
        if self.nodes.is_empty() {
            return None;
        }
        let inv = safe_inv(dir);
        let mut best_t = t_max;
        let mut best: Option<usize> = None;
        let mut stack = [0u32; 2 * MAX_DEPTH + 8];
        let mut sp = 1;
        stack[0] = 0;
        while sp > 0 {
            sp -= 1;
            let node = &self.nodes[stack[sp] as usize];
            if slab(node.min, node.max, origin, inv, best_t).is_none() {
                continue;
            }
            if node.count > 0 {
                let start = node.first as usize;
                for slot in start..start + node.count as usize {
                    let [a, b, c] = self.tris[slot];
                    if let Some(t) = ray_triangle(origin, dir, a, b, c)
                        && t > 1e-6
                        && t < best_t
                    {
                        best_t = t;
                        best = Some(slot);
                    }
                }
            } else {
                let l = node.first as usize;
                let near_l = slab(self.nodes[l].min, self.nodes[l].max, origin, inv, best_t);
                let near_r = slab(
                    self.nodes[l + 1].min,
                    self.nodes[l + 1].max,
                    origin,
                    inv,
                    best_t,
                );
                // Push the farther child first so the nearer one is tested first.
                match (near_l, near_r) {
                    (Some(tl), Some(tr)) => {
                        if sp + 2 > stack.len() {
                            continue;
                        }
                        if tl <= tr {
                            stack[sp] = l as u32 + 1;
                            stack[sp + 1] = l as u32;
                        } else {
                            stack[sp] = l as u32;
                            stack[sp + 1] = l as u32 + 1;
                        }
                        sp += 2;
                    }
                    (Some(_), None) if sp < stack.len() => {
                        stack[sp] = l as u32;
                        sp += 1;
                    }
                    (None, Some(_)) if sp < stack.len() => {
                        stack[sp] = l as u32 + 1;
                        sp += 1;
                    }
                    _ => {}
                }
            }
        }
        let slot = best?;
        let [a, b, c] = self.tris[slot];
        Some(Hit {
            t: best_t,
            tri: self.ids[slot],
            point: origin + dir * best_t,
            normal: (b - a).cross(c - a).normalize_or_zero(),
        })
    }

    /// True when anything lies on the ray before `t_max`.
    pub fn ray_any(&self, origin: Vec3, dir: Vec3, t_max: f32) -> bool {
        if self.nodes.is_empty() {
            return false;
        }
        let inv = safe_inv(dir);
        let mut stack = [0u32; 2 * MAX_DEPTH + 8];
        let mut sp = 1;
        while sp > 0 {
            sp -= 1;
            let node = &self.nodes[stack[sp] as usize];
            if slab(node.min, node.max, origin, inv, t_max).is_none() {
                continue;
            }
            if node.count > 0 {
                let start = node.first as usize;
                for slot in start..start + node.count as usize {
                    let [a, b, c] = self.tris[slot];
                    if let Some(t) = ray_triangle(origin, dir, a, b, c)
                        && t > 1e-6
                        && t <= t_max
                    {
                        return true;
                    }
                }
            } else if sp + 2 <= stack.len() {
                stack[sp] = node.first;
                stack[sp + 1] = node.first + 1;
                sp += 2;
            }
        }
        false
    }

    /// Every crossing of the ray, sorted by distance. Used for parity tests
    /// and to find the floor under a point.
    pub fn ray_all(&self, origin: Vec3, dir: Vec3, t_max: f32, out: &mut Vec<Hit>) {
        out.clear();
        if self.nodes.is_empty() {
            return;
        }
        let inv = safe_inv(dir);
        let mut stack = [0u32; 2 * MAX_DEPTH + 8];
        let mut sp = 1;
        while sp > 0 {
            sp -= 1;
            let node = &self.nodes[stack[sp] as usize];
            if slab(node.min, node.max, origin, inv, t_max).is_none() {
                continue;
            }
            if node.count > 0 {
                let start = node.first as usize;
                for slot in start..start + node.count as usize {
                    let [a, b, c] = self.tris[slot];
                    if let Some(t) = ray_triangle(origin, dir, a, b, c)
                        && t > 1e-6
                        && t <= t_max
                    {
                        out.push(Hit {
                            t,
                            tri: self.ids[slot],
                            point: origin + dir * t,
                            normal: (b - a).cross(c - a).normalize_or_zero(),
                        });
                    }
                }
            } else if sp + 2 <= stack.len() {
                stack[sp] = node.first;
                stack[sp + 1] = node.first + 1;
                sp += 2;
            }
        }
        out.sort_by(|a, b| a.t.total_cmp(&b.t));
    }

    /// Closest point on the mesh within `max_dist`. Returns distance, point,
    /// source triangle and that triangle's unit normal.
    pub fn closest_point(&self, p: Vec3, max_dist: f32) -> Option<(f32, Vec3, u32, Vec3)> {
        if self.nodes.is_empty() {
            return None;
        }
        let mut best_d2 = max_dist * max_dist;
        let mut best: Option<(Vec3, usize)> = None;
        let mut stack = [0u32; 2 * MAX_DEPTH + 8];
        let mut sp = 1;
        while sp > 0 {
            sp -= 1;
            let node = &self.nodes[stack[sp] as usize];
            if box_dist2(node.min, node.max, p) > best_d2 {
                continue;
            }
            if node.count > 0 {
                let start = node.first as usize;
                for slot in start..start + node.count as usize {
                    let [a, b, c] = self.tris[slot];
                    let q = closest_on_triangle(p, a, b, c);
                    let d2 = (q - p).length_squared();
                    if d2 < best_d2 {
                        best_d2 = d2;
                        best = Some((q, slot));
                    }
                }
            } else if sp + 2 <= stack.len() {
                let l = node.first as usize;
                let dl = box_dist2(self.nodes[l].min, self.nodes[l].max, p);
                let dr = box_dist2(self.nodes[l + 1].min, self.nodes[l + 1].max, p);
                if dl <= dr {
                    stack[sp] = l as u32 + 1;
                    stack[sp + 1] = l as u32;
                } else {
                    stack[sp] = l as u32;
                    stack[sp + 1] = l as u32 + 1;
                }
                sp += 2;
            }
        }
        let (q, slot) = best?;
        let [a, b, c] = self.tris[slot];
        Some((
            best_d2.sqrt(),
            q,
            self.ids[slot],
            (b - a).cross(c - a).normalize_or_zero(),
        ))
    }

    /// Every source triangle that comes within `radius` of `p`, unordered.
    pub fn triangles_near(&self, p: Vec3, radius: f32, out: &mut Vec<u32>) {
        out.clear();
        if self.nodes.is_empty() || radius.is_nan() || radius < 0.0 {
            return;
        }
        let r2 = radius * radius;
        let mut stack = [0u32; 2 * MAX_DEPTH + 8];
        let mut sp = 1;
        while sp > 0 {
            sp -= 1;
            let node = &self.nodes[stack[sp] as usize];
            if box_dist2(node.min, node.max, p) > r2 {
                continue;
            }
            if node.count > 0 {
                let start = node.first as usize;
                for slot in start..start + node.count as usize {
                    let [a, b, c] = self.tris[slot];
                    if (closest_on_triangle(p, a, b, c) - p).length_squared() <= r2 {
                        out.push(self.ids[slot]);
                    }
                }
            } else if sp + 2 <= stack.len() {
                stack[sp] = node.first;
                stack[sp + 1] = node.first + 1;
                sp += 2;
            }
        }
    }

    /// Every source triangle whose bounding box meets the box `min`–`max`,
    /// unordered.
    pub fn triangles_in_box(&self, min: Vec3, max: Vec3, out: &mut Vec<u32>) {
        out.clear();
        if self.nodes.is_empty() || !(min.is_finite() && max.is_finite()) {
            return;
        }
        let mut stack = [0u32; 2 * MAX_DEPTH + 8];
        let mut sp = 1;
        while sp > 0 {
            sp -= 1;
            let node = &self.nodes[stack[sp] as usize];
            if node.max.cmplt(min).any() || node.min.cmpgt(max).any() {
                continue;
            }
            if node.count > 0 {
                let start = node.first as usize;
                for slot in start..start + node.count as usize {
                    let [a, b, c] = self.tris[slot];
                    let lo = a.min(b).min(c);
                    let hi = a.max(b).max(c);
                    if !(hi.cmplt(min).any() || lo.cmpgt(max).any()) {
                        out.push(self.ids[slot]);
                    }
                }
            } else if sp + 2 <= stack.len() {
                stack[sp] = node.first;
                stack[sp + 1] = node.first + 1;
                sp += 2;
            }
        }
    }

    /// True when no triangle comes within `radius` of the segment `a`–`b`.
    /// This is the test a support branch runs before it is allowed to exist.
    pub fn segment_clear(&self, a: Vec3, b: Vec3, radius: f32) -> bool {
        if self.nodes.is_empty() {
            return true;
        }
        let r2 = radius * radius;
        let seg_min = a.min(b) - Vec3::splat(radius);
        let seg_max = a.max(b) + Vec3::splat(radius);
        let mut stack = [0u32; 2 * MAX_DEPTH + 8];
        let mut sp = 1;
        while sp > 0 {
            sp -= 1;
            let node = &self.nodes[stack[sp] as usize];
            if node.max.cmplt(seg_min).any() || node.min.cmpgt(seg_max).any() {
                continue;
            }
            // A box farther than the radius from the segment cannot matter.
            if segment_box_dist2(a, b, node.min, node.max) > r2 {
                continue;
            }
            if node.count > 0 {
                let start = node.first as usize;
                for slot in start..start + node.count as usize {
                    let [p, q, r] = self.tris[slot];
                    if segment_triangle_dist2(a, b, p, q, r) < r2 {
                        return false;
                    }
                }
            } else if sp + 2 <= stack.len() {
                stack[sp] = node.first;
                stack[sp + 1] = node.first + 1;
                sp += 2;
            }
        }
        true
    }

    /// Inside a closed mesh, by majority vote of three ray parities, so one
    /// ray grazing an edge cannot flip the answer.
    pub fn inside(&self, p: Vec3) -> bool {
        let dirs = [
            Vec3::new(0.0, 0.0, 1.0),
            Vec3::new(0.5773, 0.5774, -0.5773).normalize(),
            Vec3::new(-0.7, 0.1, 0.71).normalize(),
        ];
        let mut votes = 0;
        let mut hits = Vec::new();
        for dir in dirs {
            self.ray_all(p, dir, f32::MAX, &mut hits);
            // Drop duplicate crossings where a ray passes through a shared edge.
            let mut count = 0;
            let mut last = f32::NEG_INFINITY;
            for h in &hits {
                if h.t - last > 1e-5 {
                    count += 1;
                }
                last = h.t;
            }
            if count % 2 == 1 {
                votes += 1;
            }
        }
        votes >= 2
    }

    /// Inside the solid by winding number, for shells wound outward: a point
    /// inside two overlapping bodies of one file (an arm through a torso) is
    /// inside, where [`Bvh::inside`]'s parity would call it outside. All
    /// three rays must agree, so a crack in the mesh, or a ray grazing an
    /// edge, leaves the point outside. A mesh wound inside out has no
    /// inside at all.
    pub fn inside_wound(&self, p: Vec3) -> bool {
        self.wound_votes(p, 3)
    }

    /// [`Bvh::inside_wound`], when two of the three rays say so: for a
    /// question asked of many points, where one ray grazing an edge must
    /// not settle it.
    pub fn mostly_inside(&self, p: Vec3) -> bool {
        self.wound_votes(p, 2)
    }

    fn wound_votes(&self, p: Vec3, needed: usize) -> bool {
        let dirs = [
            Vec3::new(0.0, 0.0, 1.0),
            Vec3::new(0.5773, 0.5774, -0.5773).normalize(),
            Vec3::new(-0.7, 0.1, 0.71).normalize(),
        ];
        let mut hits = Vec::new();
        let mut left = dirs.len();
        let mut votes = 0;
        for &dir in &dirs {
            self.ray_all(p, dir, f32::MAX, &mut hits);
            let mut winding = 0i32;
            let mut last = (f32::NEG_INFINITY, 0i32);
            for h in &hits {
                // Leaving through a face that looks along the ray, entering
                // through one that looks back.
                let sign = if h.normal.dot(dir) > 0.0 { 1 } else { -1 };
                // A ray through an edge meets both faces at once: count it once.
                if h.t - last.0 > 1e-5 || sign != last.1 {
                    winding += sign;
                }
                last = (h.t, sign);
            }
            left -= 1;
            votes += usize::from(winding > 0);
            if votes >= needed || votes + left < needed {
                break;
            }
        }
        votes >= needed
    }
}

const PLACEHOLDER: Node = Node {
    min: Vec3::ZERO,
    max: Vec3::ZERO,
    first: 0,
    count: 0,
};

/// Deepest a branch may go before the rest of it becomes one leaf, so the
/// fixed traversal stacks can never overflow.
const MAX_DEPTH: usize = 56;

fn build_node(prims: &mut [Prim]) -> Built {
    build_root(prims, 0)
}

fn build_root(prims: &mut [Prim], depth: usize) -> Built {
    let mut nodes = Vec::with_capacity(prims.len() * 2 / LEAF + 1);
    nodes.push(PLACEHOLDER);
    let mut order = Vec::with_capacity(prims.len());
    build_at(prims, 0, depth, &mut nodes, &mut order);
    Built { nodes, order }
}

/// Fills `nodes[slot]` with the subtree for `prims`, appending its children.
fn build_at(
    prims: &mut [Prim],
    slot: usize,
    depth: usize,
    nodes: &mut Vec<Node>,
    order: &mut Vec<u32>,
) {
    let (min, max) = bounds_of(prims);
    if prims.len() <= LEAF || depth >= MAX_DEPTH {
        nodes[slot] = Node {
            min,
            max,
            first: order.len() as u32,
            count: prims.len() as u32,
        };
        order.extend(prims.iter().map(|p| p.id));
        return;
    }
    let mid = split(prims);
    // Children sit next to each other so a node only stores the left index.
    let l = nodes.len();
    nodes.push(PLACEHOLDER);
    nodes.push(PLACEHOLDER);
    nodes[slot] = Node {
        min,
        max,
        first: l as u32,
        count: 0,
    };
    let total = prims.len();
    let (left, right) = prims.split_at_mut(mid);
    if total > 20_000 {
        let (lb, rb) = rayon::join(
            || build_root(left, depth + 1),
            || build_root(right, depth + 1),
        );
        graft(nodes, order, l, lb);
        graft(nodes, order, l + 1, rb);
    } else {
        build_at(left, l, depth + 1, nodes, order);
        build_at(right, l + 1, depth + 1, nodes, order);
    }
}

/// Copies a separately built subtree into `nodes`, with its root at `slot`.
/// In the subtree the root is node 0 and everything else follows from 1.
fn graft(nodes: &mut Vec<Node>, order: &mut Vec<u32>, slot: usize, sub: Built) {
    let node_base = nodes.len() as u32;
    let tri_base = order.len() as u32;
    let fix = |n: &Node| -> Node {
        if n.count > 0 {
            Node {
                first: n.first + tri_base,
                ..*n
            }
        } else {
            Node {
                first: n.first - 1 + node_base,
                ..*n
            }
        }
    };
    nodes[slot] = fix(&sub.nodes[0]);
    for n in &sub.nodes[1..] {
        nodes.push(fix(n));
    }
    order.extend_from_slice(&sub.order);
}

fn bounds_of(prims: &[Prim]) -> (Vec3, Vec3) {
    let mut min = Vec3::splat(f32::MAX);
    let mut max = Vec3::splat(f32::MIN);
    for p in prims {
        min = min.min(p.min);
        max = max.max(p.max);
    }
    (min, max)
}

fn area(min: Vec3, max: Vec3) -> f32 {
    let d = (max - min).max(Vec3::ZERO);
    d.x * d.y + d.y * d.z + d.z * d.x
}

/// Partitions `prims` and returns the split index, by binned SAH.
fn split(prims: &mut [Prim]) -> usize {
    let mut cmin = Vec3::splat(f32::MAX);
    let mut cmax = Vec3::splat(f32::MIN);
    for p in prims.iter() {
        cmin = cmin.min(p.center);
        cmax = cmax.max(p.center);
    }
    let extent = cmax - cmin;
    let mut best = (f32::MAX, 0usize, 0usize);
    for axis in 0..3 {
        let ext = extent[axis];
        if ext <= 1e-9 {
            continue;
        }
        let mut bin_min = [Vec3::splat(f32::MAX); BINS];
        let mut bin_max = [Vec3::splat(f32::MIN); BINS];
        let mut bin_n = [0usize; BINS];
        let scale = BINS as f32 / ext;
        for p in prims.iter() {
            let b = (((p.center[axis] - cmin[axis]) * scale) as usize).min(BINS - 1);
            bin_n[b] += 1;
            bin_min[b] = bin_min[b].min(p.min);
            bin_max[b] = bin_max[b].max(p.max);
        }
        let mut left_area = [0.0f32; BINS];
        let mut left_n = [0usize; BINS];
        let mut lmin = Vec3::splat(f32::MAX);
        let mut lmax = Vec3::splat(f32::MIN);
        let mut n = 0;
        for i in 0..BINS {
            if bin_n[i] > 0 {
                lmin = lmin.min(bin_min[i]);
                lmax = lmax.max(bin_max[i]);
            }
            n += bin_n[i];
            left_n[i] = n;
            left_area[i] = if n > 0 { area(lmin, lmax) } else { 0.0 };
        }
        let mut rmin = Vec3::splat(f32::MAX);
        let mut rmax = Vec3::splat(f32::MIN);
        let mut rn = 0;
        for i in (1..BINS).rev() {
            if bin_n[i] > 0 {
                rmin = rmin.min(bin_min[i]);
                rmax = rmax.max(bin_max[i]);
            }
            rn += bin_n[i];
            let ln = left_n[i - 1];
            if ln == 0 || rn == 0 {
                continue;
            }
            let cost = left_area[i - 1] * ln as f32 + area(rmin, rmax) * rn as f32;
            if cost < best.0 {
                best = (cost, axis, i);
            }
        }
    }
    if best.0 == f32::MAX {
        // All centers coincide: split down the middle of the list.
        return prims.len() / 2;
    }
    let (_, axis, bin) = best;
    let scale = BINS as f32 / extent[axis];
    let mut i = 0;
    let mut j = prims.len();
    while i < j {
        let b = (((prims[i].center[axis] - cmin[axis]) * scale) as usize).min(BINS - 1);
        if b < bin {
            i += 1;
        } else {
            j -= 1;
            prims.swap(i, j);
        }
    }
    if i == 0 || i == prims.len() {
        prims.len() / 2
    } else {
        i
    }
}

fn safe_inv(dir: Vec3) -> Vec3 {
    let f = |v: f32| {
        if v.abs() < 1e-12 {
            if v.is_sign_negative() { -1e12 } else { 1e12 }
        } else {
            1.0 / v
        }
    };
    Vec3::new(f(dir.x), f(dir.y), f(dir.z))
}

/// Entry distance into the box, or `None` when the ray misses it before `t_max`.
fn slab(min: Vec3, max: Vec3, origin: Vec3, inv: Vec3, t_max: f32) -> Option<f32> {
    let t1 = (min - origin) * inv;
    let t2 = (max - origin) * inv;
    let tmin = t1.min(t2).max_element().max(0.0);
    let tmax = t1.max(t2).min_element().min(t_max);
    if tmin <= tmax { Some(tmin) } else { None }
}

fn box_dist2(min: Vec3, max: Vec3, p: Vec3) -> f32 {
    let d = (min - p).max(Vec3::ZERO).max(p - max);
    d.length_squared()
}

/// Lower bound on the squared distance from a segment to a box, by sampling
/// the segment against the box grown to cover the gaps between samples.
fn segment_box_dist2(a: Vec3, b: Vec3, min: Vec3, max: Vec3) -> f32 {
    let len = (b - a).length();
    let steps = ((len / ((max - min).max_element().max(0.5))).ceil() as usize).clamp(1, 16);
    let half_gap = len / steps as f32 * 0.5;
    let mut best = f32::MAX;
    for i in 0..=steps {
        let p = a + (b - a) * (i as f32 / steps as f32);
        let d = box_dist2(min, max, p).sqrt() - half_gap;
        best = best.min(d.max(0.0));
        if best == 0.0 {
            return 0.0;
        }
    }
    best * best
}

/// Möller–Trumbore, two-sided. Returns `t` on a hit.
pub fn ray_triangle(origin: Vec3, dir: Vec3, a: Vec3, b: Vec3, c: Vec3) -> Option<f32> {
    let e1 = b - a;
    let e2 = c - a;
    let p = dir.cross(e2);
    let det = e1.dot(p);
    if det.abs() < 1e-12 {
        return None;
    }
    let inv = 1.0 / det;
    let s = origin - a;
    let u = s.dot(p) * inv;
    if !(-1e-7..=1.0 + 1e-7).contains(&u) {
        return None;
    }
    let q = s.cross(e1);
    let v = dir.dot(q) * inv;
    if v < -1e-7 || u + v > 1.0 + 1e-7 {
        return None;
    }
    let t = e2.dot(q) * inv;
    Some(t)
}

/// Closest point on triangle `abc` to `p` (Ericson, Real-Time Collision Detection 5.1.5).
pub fn closest_on_triangle(p: Vec3, a: Vec3, b: Vec3, c: Vec3) -> Vec3 {
    let ab = b - a;
    let ac = c - a;
    let ap = p - a;
    let d1 = ab.dot(ap);
    let d2 = ac.dot(ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return a;
    }
    let bp = p - b;
    let d3 = ab.dot(bp);
    let d4 = ac.dot(bp);
    if d3 >= 0.0 && d4 <= d3 {
        return b;
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        return a + ab * v;
    }
    let cp = p - c;
    let d5 = ab.dot(cp);
    let d6 = ac.dot(cp);
    if d6 >= 0.0 && d5 <= d6 {
        return c;
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        return a + ac * w;
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return b + (c - b) * w;
    }
    let denom = 1.0 / (va + vb + vc);
    let v = vb * denom;
    let w = vc * denom;
    a + ab * v + ac * w
}

/// Squared distance between segments `p1q1` and `p2q2` (Ericson 5.1.9).
pub fn segment_segment_dist2(p1: Vec3, q1: Vec3, p2: Vec3, q2: Vec3) -> f32 {
    let d1 = q1 - p1;
    let d2 = q2 - p2;
    let r = p1 - p2;
    let a = d1.dot(d1);
    let e = d2.dot(d2);
    let f = d2.dot(r);
    let (s, t);
    if a <= 1e-12 && e <= 1e-12 {
        return r.length_squared();
    }
    if a <= 1e-12 {
        s = 0.0;
        t = (f / e).clamp(0.0, 1.0);
    } else {
        let c = d1.dot(r);
        if e <= 1e-12 {
            t = 0.0;
            s = (-c / a).clamp(0.0, 1.0);
        } else {
            let b = d1.dot(d2);
            let denom = a * e - b * b;
            let mut s0 = if denom > 1e-12 {
                ((b * f - c * e) / denom).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let mut t0 = (b * s0 + f) / e;
            if t0 < 0.0 {
                t0 = 0.0;
                s0 = (-c / a).clamp(0.0, 1.0);
            } else if t0 > 1.0 {
                t0 = 1.0;
                s0 = ((b - c) / a).clamp(0.0, 1.0);
            }
            s = s0;
            t = t0;
        }
    }
    let c1 = p1 + d1 * s;
    let c2 = p2 + d2 * t;
    (c1 - c2).length_squared()
}

/// Squared distance between segment `pq` and triangle `abc`.
pub fn segment_triangle_dist2(p: Vec3, q: Vec3, a: Vec3, b: Vec3, c: Vec3) -> f32 {
    let dir = q - p;
    if let Some(t) = ray_triangle(p, dir, a, b, c)
        && (0.0..=1.0).contains(&t)
    {
        return 0.0;
    }
    let mut best = (closest_on_triangle(p, a, b, c) - p).length_squared();
    best = best.min((closest_on_triangle(q, a, b, c) - q).length_squared());
    best = best.min(segment_segment_dist2(p, q, a, b));
    best = best.min(segment_segment_dist2(p, q, b, c));
    best = best.min(segment_segment_dist2(p, q, c, a));
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cube(size: f32) -> (Vec<[f32; 3]>, Vec<u32>) {
        let s = size;
        let v = vec![
            [0.0, 0.0, 0.0],
            [s, 0.0, 0.0],
            [s, s, 0.0],
            [0.0, s, 0.0],
            [0.0, 0.0, s],
            [s, 0.0, s],
            [s, s, s],
            [0.0, s, s],
        ];
        let i = vec![
            0, 2, 1, 0, 3, 2, // bottom
            4, 5, 6, 4, 6, 7, // top
            0, 1, 5, 0, 5, 4, // front
            1, 2, 6, 1, 6, 5, // right
            2, 3, 7, 2, 7, 6, // back
            3, 0, 4, 3, 4, 7, // left
        ];
        (v, i)
    }

    fn sphere(r: f32, n: usize) -> (Vec<[f32; 3]>, Vec<u32>) {
        let mut v = Vec::new();
        let mut idx = Vec::new();
        for i in 0..=n {
            let phi = std::f32::consts::PI * i as f32 / n as f32;
            for j in 0..=n * 2 {
                let th = std::f32::consts::TAU * j as f32 / (n * 2) as f32;
                v.push([
                    r * phi.sin() * th.cos(),
                    r * phi.sin() * th.sin(),
                    r * phi.cos(),
                ]);
            }
        }
        let row = (n * 2 + 1) as u32;
        for i in 0..n as u32 {
            for j in 0..(n * 2) as u32 {
                let a = i * row + j;
                let b = a + row;
                idx.extend_from_slice(&[a, b, a + 1, b, b + 1, a + 1]);
            }
        }
        (v, idx)
    }

    #[test]
    fn ray_hits_the_near_face_of_a_cube() {
        let (v, i) = cube(10.0);
        let bvh = Bvh::build(&v, &i);
        let hit = bvh
            .raycast(Vec3::new(5.0, 5.0, 30.0), Vec3::new(0.0, 0.0, -1.0), 100.0)
            .unwrap();
        assert!((hit.point.z - 10.0).abs() < 1e-4);
        assert!(hit.normal.z > 0.99);
        assert!(
            bvh.raycast(Vec3::new(15.0, 5.0, 30.0), -Vec3::Z, 100.0)
                .is_none()
        );
        assert!(bvh.ray_any(Vec3::new(5.0, 5.0, -5.0), Vec3::Z, 100.0));
        assert!(!bvh.ray_any(Vec3::new(5.0, 5.0, -5.0), Vec3::Z, 4.0));
    }

    #[test]
    fn large_mesh_matches_brute_force() {
        let (v, i) = sphere(20.0, 60);
        let bvh = Bvh::build(&v, &i);
        assert_eq!(bvh.triangle_count(), i.len() / 3);
        let mut seed = 7u32;
        let mut rnd = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as f32 / (1u32 << 24) as f32
        };
        for _ in 0..300 {
            let o = Vec3::new(
                rnd() * 80.0 - 40.0,
                rnd() * 80.0 - 40.0,
                rnd() * 80.0 - 40.0,
            );
            let d = Vec3::new(rnd() - 0.5, rnd() - 0.5, rnd() - 0.5).normalize();
            let mut brute = f32::MAX;
            for tri in i.chunks_exact(3) {
                let a = Vec3::from_array(v[tri[0] as usize]);
                let b = Vec3::from_array(v[tri[1] as usize]);
                let c = Vec3::from_array(v[tri[2] as usize]);
                if let Some(t) = ray_triangle(o, d, a, b, c)
                    && t > 1e-6
                    && t < brute
                {
                    brute = t;
                }
            }
            let got = bvh.raycast(o, d, f32::MAX).map(|h| h.t).unwrap_or(f32::MAX);
            assert!(
                (got - brute).abs() < 1e-3 || (got == f32::MAX && brute == f32::MAX),
                "{got} vs {brute}"
            );
            let p = o * 0.6;
            let (dist, _, _, _) = bvh.closest_point(p, f32::MAX).unwrap();
            let expect = (p.length() - 20.0).abs();
            assert!((dist - expect).abs() < 0.2, "{dist} vs {expect}");
        }
    }

    #[test]
    fn segments_know_when_they_scrape_the_model() {
        let (v, i) = cube(10.0);
        let bvh = Bvh::build(&v, &i);
        // A pillar beside the cube with room to spare.
        assert!(bvh.segment_clear(Vec3::new(12.0, 5.0, 20.0), Vec3::new(12.0, 5.0, 0.0), 1.0));
        // The same pillar is too fat.
        assert!(!bvh.segment_clear(Vec3::new(12.0, 5.0, 20.0), Vec3::new(12.0, 5.0, 0.0), 2.5));
        // Straight through the cube.
        assert!(!bvh.segment_clear(Vec3::new(5.0, 5.0, 20.0), Vec3::new(5.0, 5.0, -5.0), 0.1));
        // Over the top, clear by a millimetre.
        assert!(bvh.segment_clear(Vec3::new(-5.0, 5.0, 11.5), Vec3::new(15.0, 5.0, 11.5), 1.0));
        assert!(!bvh.segment_clear(Vec3::new(-5.0, 5.0, 11.5), Vec3::new(15.0, 5.0, 11.5), 2.0));
    }

    #[test]
    fn inside_test_agrees_with_geometry() {
        let (v, i) = sphere(10.0, 32);
        let bvh = Bvh::build(&v, &i);
        assert!(bvh.inside(Vec3::new(0.0, 0.0, 0.0)));
        assert!(bvh.inside(Vec3::new(5.0, 3.0, -2.0)));
        assert!(!bvh.inside(Vec3::new(11.0, 0.0, 0.0)));
        assert!(!bvh.inside(Vec3::new(0.0, 0.0, 30.0)));
    }

    #[test]
    fn triangles_near_matches_brute_force() {
        let (v, i) = sphere(10.0, 32);
        let bvh = Bvh::build(&v, &i);
        let mut near = Vec::new();
        for (p, r) in [
            (Vec3::new(10.0, 0.0, 0.0), 2.0),
            (Vec3::ZERO, 9.5),
            (Vec3::new(0.0, 0.0, 30.0), 3.0),
        ] {
            bvh.triangles_near(p, r, &mut near);
            near.sort_unstable();
            let mut want = Vec::new();
            for (f, t) in i.chunks_exact(3).enumerate() {
                let [a, b, c] = [0, 1, 2].map(|k| Vec3::from_array(v[t[k] as usize]));
                if (closest_on_triangle(p, a, b, c) - p).length_squared() <= r * r {
                    want.push(f as u32);
                }
            }
            assert_eq!(near, want, "{p} {r}");
        }
    }

    #[test]
    fn segment_triangle_distance_cases() {
        let a = Vec3::new(0.0, 0.0, 0.0);
        let b = Vec3::new(10.0, 0.0, 0.0);
        let c = Vec3::new(0.0, 10.0, 0.0);
        // Crossing the face.
        assert_eq!(
            segment_triangle_dist2(Vec3::new(2.0, 2.0, 1.0), Vec3::new(2.0, 2.0, -1.0), a, b, c),
            0.0
        );
        // Hovering 3 mm above the face.
        let d = segment_triangle_dist2(Vec3::new(1.0, 1.0, 3.0), Vec3::new(3.0, 3.0, 3.0), a, b, c);
        assert!((d - 9.0).abs() < 1e-4);
        // Beside the hypotenuse, in plane.
        let d = segment_triangle_dist2(Vec3::new(8.0, 8.0, 0.0), Vec3::new(9.0, 9.0, 0.0), a, b, c);
        let expect = ((8.0f32 + 8.0 - 10.0) / 2.0f32.sqrt()).powi(2);
        assert!((d - expect).abs() < 1e-3, "{d} vs {expect}");
    }
}
