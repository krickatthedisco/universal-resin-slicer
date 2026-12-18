//! Finding the way up that needs the fewest supports.
//!
//! A way up is scored by what supports would have to hold: the overhanging
//! area as seen from below, at the support style's angle; each low point
//! that would hang in the air, at the area one tip holds; and the height,
//! which costs print time. About four hundred directions spread evenly over
//! the sphere are scored, along with the model's current way up and its
//! largest flat faces, and the best is then refined in smaller steps.

use crate::mesh::Mesh;
use glam::Vec3;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};

/// Directions tried before refining.
const SPREAD: usize = 400;
/// Faces this much less steep than the support angle still count a little,
/// so the chosen way up keeps a margin instead of balancing on the angle.
const MARGIN_DEG: f32 = 5.0;
/// Each millimetre of height costs as much as this much overhang: enough to
/// choose between ways up that need about the same supports.
const HEIGHT_COST: f32 = 1.0;
/// A new way up has to save this share of the cost to be worth a turn.
const WORTH: f32 = 0.03;

/// What supports would hold with one way up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cost {
    /// Overhanging area seen from below, mm².
    pub overhang_mm2: f32,
    /// Low points with nothing under them, each needing a tip of its own.
    pub low_points: usize,
    pub height_mm: f32,
    pub total: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct Orientation {
    /// The direction, in the model's current placement, that should point
    /// down.
    pub down: Vec3,
    pub before: Cost,
    pub after: Cost,
    /// False when the current way up was kept.
    pub turned: bool,
}

/// The mesh as faces and welded points with their neighbours.
struct Shape {
    /// Unit normal and area of each face.
    faces: Vec<(Vec3, f32)>,
    points: Vec<Vec3>,
    /// Area-weighted normal at each point.
    normals: Vec<Vec3>,
    offsets: Vec<u32>,
    neighbours: Vec<u32>,
}

impl Shape {
    fn new(mesh: &Mesh) -> Self {
        // Corners in one place are one point: sorted by where they sit, on
        // every core, instead of looked up one by one.
        let mut keyed: Vec<([i32; 3], u32)> = mesh
            .vertices
            .par_iter()
            .enumerate()
            .map(|(i, p)| (p.map(|c| (c * 1e4).round() as i32), i as u32))
            .collect();
        keyed.par_sort_unstable();
        let mut welded = vec![0u32; mesh.vertices.len()];
        let mut points = Vec::new();
        for run in keyed.chunk_by(|a, b| a.0 == b.0) {
            let id = points.len() as u32;
            points.push(Vec3::from_array(mesh.vertices[run[0].1 as usize]));
            for &(_, i) in run {
                welded[i as usize] = id;
            }
        }
        drop(keyed);
        let mut faces = Vec::with_capacity(mesh.indices.len() / 3);
        let mut normals = vec![Vec3::ZERO; points.len()];
        let mut edges = Vec::with_capacity(mesh.indices.len() * 2);
        for tri in mesh.indices.chunks_exact(3) {
            let [a, b, c] = [0, 1, 2].map(|k| welded[tri[k] as usize]);
            if a == b || b == c || c == a {
                continue;
            }
            let (pa, pb, pc) = (points[a as usize], points[b as usize], points[c as usize]);
            let cross = (pb - pa).cross(pc - pa);
            let twice = cross.length();
            if twice <= 1e-12 {
                continue;
            }
            faces.push((cross / twice, twice * 0.5));
            for v in [a, b, c] {
                normals[v as usize] += cross;
            }
            for (u, v) in [(a, b), (b, c), (c, a)] {
                edges.push((u, v));
                edges.push((v, u));
            }
        }
        edges.par_sort_unstable();
        edges.dedup();
        let mut offsets = vec![0u32; points.len() + 1];
        for &(u, _) in &edges {
            offsets[u as usize + 1] += 1;
        }
        for i in 0..points.len() {
            offsets[i + 1] += offsets[i];
        }
        let neighbours = edges.into_iter().map(|(_, v)| v).collect();
        for n in &mut normals {
            *n = n.normalize_or_zero();
        }
        Self {
            faces,
            points,
            normals,
            offsets,
            neighbours,
        }
    }

    /// Normals of the largest flat areas, largest first.
    fn flats(&self, count: usize) -> Vec<Vec3> {
        let mut bins: HashMap<[i32; 3], (Vec3, f32)> = HashMap::new();
        for &(n, area) in &self.faces {
            let key = (n * 20.0).round().as_ivec3().to_array();
            let bin = bins.entry(key).or_insert((Vec3::ZERO, 0.0));
            bin.0 += n * area;
            bin.1 += area;
        }
        let mut flats: Vec<(Vec3, f32)> = bins.into_values().collect();
        flats.sort_by(|a, b| b.1.total_cmp(&a.1));
        flats
            .into_iter()
            .take(count)
            .filter_map(|(sum, _)| sum.try_normalize())
            .collect()
    }

    fn cost(&self, up: Vec3, rule: &Rule) -> Cost {
        let mut overhang = 0.0f32;
        for &(n, area) in &self.faces {
            let below = -n.dot(up);
            if below <= 0.02 {
                continue;
            }
            // Slope from vertical, as the supports measure it.
            let slope = below.min(1.0).asin().to_degrees();
            let weight =
                ((slope + 0.05 - (rule.angle_deg - MARGIN_DEG)) / MARGIN_DEG).clamp(0.0, 1.0);
            overhang += area * below * weight;
        }
        let heights: Vec<f32> = self.points.iter().map(|p| p.dot(up)).collect();
        let (low, high) = heights
            .iter()
            .fold((f32::MAX, f32::MIN), |(lo, hi), &h| (lo.min(h), hi.max(h)));
        // A point lower than all its neighbours, on a surface facing down,
        // hangs in the air. Low points closer together than the tip spacing
        // share a tip.
        let mut cells = HashSet::new();
        for (v, &h) in heights.iter().enumerate() {
            if self.normals[v].dot(up) > -0.1 {
                continue;
            }
            let around = &self.neighbours[self.offsets[v] as usize..self.offsets[v + 1] as usize];
            if !around.is_empty() && around.iter().all(|&u| heights[u as usize] > h + 1e-6) {
                let cell = (self.points[v] / rule.spacing_mm).floor().as_ivec3();
                cells.insert(cell.to_array());
            }
        }
        let height = (high - low).max(0.0);
        let low_points = cells.len();
        Cost {
            overhang_mm2: overhang,
            low_points,
            height_mm: height,
            total: overhang
                + low_points as f32 * rule.spacing_mm * rule.spacing_mm
                + height * HEIGHT_COST,
        }
    }
}

struct Rule {
    angle_deg: f32,
    spacing_mm: f32,
}

/// The way up with the fewest supports for faces steeper than
/// `overhang_deg` and tips `spacing_mm` apart. `None` for a mesh with no
/// faces.
pub fn best_down(mesh: &Mesh, overhang_deg: f32, spacing_mm: f32) -> Option<Orientation> {
    let shape = Shape::new(mesh);
    if shape.faces.is_empty() {
        return None;
    }
    let rule = Rule {
        angle_deg: overhang_deg.clamp(1.0, 89.0),
        spacing_mm: spacing_mm.max(0.5),
    };
    let before = shape.cost(Vec3::Z, &rule);
    // A sculpt of millions of faces is searched on a lighter copy of
    // itself, its corners joined on a fine grid; the way up found there is
    // then judged on the whole model, so it turns only when that pays.
    let search =
        (shape.faces.len() > SEARCH_FACES).then(|| Shape::new(&lighter(mesh, SEARCH_FACES)));
    let up = best_up(search.as_ref().unwrap_or(&shape), &rule);
    let best = shape.cost(up, &rule);
    let turned = best.total < before.total * (1.0 - WORTH);
    Some(if turned {
        Orientation {
            down: -up,
            before,
            after: best,
            turned,
        }
    } else {
        Orientation {
            down: Vec3::NEG_Z,
            before,
            after: before,
            turned,
        }
    })
}

/// Faces past which the search for a way up runs on a lighter copy.
const SEARCH_FACES: usize = 400_000;

/// The way up with the least cost for `shape`: the current way, the largest
/// flats and some four hundred directions, then smaller and smaller turns
/// round the best.
fn best_up(shape: &Shape, rule: &Rule) -> Vec3 {
    let mut tried = vec![
        Vec3::Z,
        Vec3::NEG_Z,
        Vec3::X,
        Vec3::NEG_X,
        Vec3::Y,
        Vec3::NEG_Y,
    ];
    for n in shape.flats(12) {
        tried.push(n);
        tried.push(-n);
    }
    tried.extend(spread(SPREAD));
    let costs: Vec<Cost> = tried.par_iter().map(|&up| shape.cost(up, rule)).collect();
    let Some((mut up, mut best)) = tried
        .iter()
        .zip(costs)
        .min_by(|a, b| a.1.total.total_cmp(&b.1.total))
        .map(|(&up, cost)| (up, cost))
    else {
        return Vec3::Z;
    };
    // Smaller and smaller turns around the best so far.
    for step in [6.0f32, 3.0, 1.5, 0.75] {
        for _ in 0..8 {
            let around = ring(up, step.to_radians());
            let costs: Vec<Cost> = around.par_iter().map(|&u| shape.cost(u, rule)).collect();
            let Some((next, cost)) = around
                .into_iter()
                .zip(costs)
                .min_by(|a, b| a.1.total.total_cmp(&b.1.total))
            else {
                break;
            };
            if cost.total >= best.total - 1e-3 {
                break;
            }
            up = next;
            best = cost;
        }
    }
    up
}

/// `count` directions spread evenly over the sphere.
/// A lighter copy of `mesh` with about `faces` faces: its corners joined
/// on a grid fine enough for that many, each where its corners sat on
/// average. Its overhangs and low points are those of the model, without
/// the finest detail.
fn lighter(mesh: &Mesh, faces: usize) -> Mesh {
    let area: f64 = mesh
        .indices
        .par_chunks_exact(3)
        .map(|t| {
            let [a, b, c] = [0, 1, 2].map(|k| Vec3::from_array(mesh.vertices[t[k] as usize]));
            f64::from((b - a).cross(c - a).length() * 0.5)
        })
        .sum();
    let cell = ((area / (faces as f64 * 0.5)).sqrt() as f32).max(1e-4);
    let Some((lo, _)) = mesh.bounds() else {
        return mesh.clone();
    };
    let lo = Vec3::from_array(lo);
    let key = |p: [f32; 3]| -> u64 {
        let q = ((Vec3::from_array(p) - lo) / cell).floor().as_uvec3();
        (u64::from(q.x) & 0x1f_ffff)
            | (u64::from(q.y) & 0x1f_ffff) << 21
            | (u64::from(q.z) & 0x1f_ffff) << 42
    };
    let mut keyed: Vec<(u64, u32)> = mesh
        .vertices
        .par_iter()
        .enumerate()
        .map(|(i, p)| (key(*p), i as u32))
        .collect();
    keyed.par_sort_unstable();
    let mut joined = vec![0u32; mesh.vertices.len()];
    let mut vertices = Vec::new();
    for run in keyed.chunk_by(|a, b| a.0 == b.0) {
        let mut sum = Vec3::ZERO;
        for &(_, i) in run {
            sum += Vec3::from_array(mesh.vertices[i as usize]);
            joined[i as usize] = vertices.len() as u32;
        }
        vertices.push((sum / run.len() as f32).to_array());
    }
    let indices: Vec<u32> = mesh
        .indices
        .par_chunks_exact(3)
        .filter_map(|t| {
            let [a, b, c] = [0, 1, 2].map(|k| joined[t[k] as usize]);
            (a != b && b != c && c != a).then_some([a, b, c])
        })
        .flatten()
        .collect();
    Mesh { vertices, indices }
}

fn spread(count: usize) -> Vec<Vec3> {
    let golden = std::f32::consts::PI * (3.0 - 5f32.sqrt());
    (0..count)
        .map(|i| {
            let z = 1.0 - 2.0 * (i as f32 + 0.5) / count as f32;
            let r = (1.0 - z * z).max(0.0).sqrt();
            let t = golden * i as f32;
            Vec3::new(r * t.cos(), r * t.sin(), z)
        })
        .collect()
}

/// Eight directions `angle` away from `up`, around it.
fn ring(up: Vec3, angle: f32) -> Vec<Vec3> {
    let side = up.any_orthonormal_vector();
    let other = up.cross(side);
    (0..8)
        .map(|k| {
            let turn = k as f32 * std::f32::consts::FRAC_PI_4;
            let toward = side * turn.cos() + other * turn.sin();
            (up * angle.cos() + toward * angle.sin()).normalize()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::box_mesh;
    use glam::Quat;

    fn turned(mesh: &Mesh, down: Vec3) -> Mesh {
        let q = Quat::from_rotation_arc(down.normalize(), Vec3::NEG_Z);
        mesh.transformed(|p| (q * Vec3::from_array(p)).to_array())
    }

    #[test]
    fn a_cube_stands_on_a_corner() {
        let cube = box_mesh([0.0, 0.0, 0.0], [20.0, 20.0, 20.0]);
        let found = best_down(&cube, 45.0, 3.0).unwrap();
        assert!(found.turned);
        // Lying on a face, the face under it is all overhang.
        assert!((found.before.overhang_mm2 - 400.0).abs() < 1.0);
        // On a corner its faces are 35° from vertical, under the 45° limit
        // with room to spare, and only the corner needs a tip.
        assert!(found.after.overhang_mm2 < 1.0, "{:?}", found.after);
        assert_eq!(found.after.low_points, 1);
        // Near the diagonal: a little off it is lower, and still clear.
        let diagonal = found.down.abs().dot(Vec3::ONE.normalize());
        assert!(diagonal > 15f32.to_radians().cos(), "{:?}", found.down);
    }

    #[test]
    fn a_second_try_keeps_the_way_up() {
        let cube = box_mesh([0.0, 0.0, 0.0], [20.0, 20.0, 20.0]);
        let first = best_down(&cube, 45.0, 3.0).unwrap();
        let again = best_down(&turned(&cube, first.down), 45.0, 3.0).unwrap();
        assert!(!again.turned, "{:?} then {:?}", first.after, again.after);
        assert_eq!(again.down, Vec3::NEG_Z);
    }

    #[test]
    fn a_cone_comes_off_its_base() {
        // Standing on its base, the base is all overhang. Turned, one tip
        // holds it.
        let cone = crate::shapes::cone(5.0, 30.0);
        let found = best_down(&cone, 45.0, 3.0).unwrap();
        assert!(found.turned);
        assert!(found.before.overhang_mm2 > 70.0, "{:?}", found.before);
        assert!(found.after.overhang_mm2 < 5.0, "{:?}", found.after);
        assert_eq!(found.after.low_points, 1, "{:?}", found.after);
    }

    #[test]
    fn a_benchy_needs_less_support_after() {
        let benchy = crate::shapes::benchy();
        let found = best_down(&benchy, 45.0, 3.0).unwrap();
        assert!(
            found.after.total < found.before.total,
            "{:?} then {:?}",
            found.before,
            found.after
        );
    }
}
