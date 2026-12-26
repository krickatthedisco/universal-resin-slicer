//! Fins drawn by hand: a thin wall under an edge the user picks, such as the
//! lower edge of a wing. Unlike the edge fins found by themselves, which suit
//! dice and other shapes with flat faces, these stand only where they are
//! drawn and leave every other support alone.

use super::EdgeFin;
use super::detect::{FinLine, extrude_fins, fin_clearance_at};
use crate::bvh::{Bvh, Hit};
use crate::mesh::Mesh;
use glam::Vec3;

/// How far apart the points of a fin are kept. Between them the wall follows
/// the surface, so they only need to be close enough to erase part of it.
pub const POINT_GAP_MM: f32 = 1.5;
/// How closely the wall follows the surface between two points.
const STEP_MM: f32 = 0.6;
/// How far a straight stretch may stray from the surface, less than a layer.
const STRAIGHT_MM: f32 = 0.025;

/// Faces this far down count as an underside.
const UNDER: f32 = -0.25;

/// Where a fin would hold a model.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    pub pos: Vec3,
    pub normal: Vec3,
    /// It is a lower edge, not a place someone picked inside an underside.
    pub edge: bool,
}

/// The underside a fin would hold at a point someone picked. On an underside
/// it is the lower edge of that side when one is within `reach`, and else
/// the point itself. On a wall or a slope it is just inside the rim the
/// surface runs down to, so a line drawn on a wing holds the wing's lower
/// edge. Where it runs down to no rim, it is the lowest skin straight below.
pub fn spot(bvh: &Bvh, point: Vec3, normal: Vec3, reach: f32) -> Option<Spot> {
    let n = normal.normalize_or_zero();
    if n == Vec3::ZERO {
        return None;
    }
    if n.z < UNDER {
        let edge = lower_edge(bvh, point, n, reach);
        let (pos, normal) = edge.unwrap_or((point, n));
        return Some(Spot {
            pos,
            normal,
            edge: edge.is_some(),
        });
    }
    let (rim, rim_n) = run_down(bvh, point, n);
    let at_rim = below(bvh, rim, rim_n).filter(|(p, _)| rim.z - p.z < 1.5);
    let (pos, normal) = at_rim.or_else(|| below(bvh, point, n))?;
    Some(Spot {
        pos,
        normal,
        edge: at_rim.is_some(),
    })
}

/// The way downhill on a surface with this normal. `None` where it is level.
fn downhill(n: Vec3) -> Option<Vec3> {
    let down = -Vec3::Z + n * n.z;
    (down.length() > 0.1).then(|| down.normalize())
}

/// One step across a surface. `None` past an edge: the surface is no longer
/// where the step ends, and what is nearest may lie anywhere along the edge.
fn step_on(bvh: &Bvh, at: Vec3, way: Vec3, step: f32) -> Option<(Vec3, Vec3)> {
    let to = at + way * step;
    let (off, q, _, n) = bvh.closest_point(to, step)?;
    (off < step * 0.45 && q.z < at.z).then_some((q, n))
}

/// Follow a surface downhill from a point on it until it turns under or
/// levels out.
fn run_down(bvh: &Bvh, mut at: Vec3, mut n: Vec3) -> (Vec3, Vec3) {
    let mut step = 1.0;
    for _ in 0..200 {
        let Some(way) = downhill(n).filter(|_| step > 0.04) else {
            break;
        };
        match step_on(bvh, at, way, step) {
            Some((q, qn)) if qn.z >= UNDER => (at, n) = (q, qn),
            _ => step *= 0.5,
        }
    }
    (at, n)
}

/// The lower edge of a slanting underside, straight downhill from a point on
/// it and at most `reach` away. A level underside has none.
fn lower_edge(bvh: &Bvh, from: Vec3, normal: Vec3, reach: f32) -> Option<(Vec3, Vec3)> {
    let first = downhill(normal)?;
    let (mut at, mut n, mut step) = (from, normal, 0.5f32);
    while step > 0.03 {
        // Once the way down turns aside it runs along the edge, not to it.
        let next = downhill(n)
            .filter(|way| way.dot(first) > 0.6)
            .and_then(|way| step_on(bvh, at, way, step))
            .filter(|(_, qn)| qn.z < 0.0 && downhill(*qn).is_some_and(|w| w.dot(first) > 0.6));
        match next {
            Some(next) => (at, n) = next,
            None => step *= 0.5,
        }
        if at.distance(from) > reach {
            return None;
        }
    }
    // A hair back from the edge, for the wall to have something above it.
    bvh.closest_point(at - first * 0.15, 0.5)
        .filter(|(.., n)| n.z < 0.0)
        .map(|(_, q, _, n)| (q, n))
}

/// The lower edge between two places on it, in order and about a millimetre
/// apart. `near` is what a look along the straight line between them found:
/// where the edge bows, some places are found twice or out of turn and
/// others not at all.
pub fn along_edge(bvh: &Bvh, from: Spot, to: Spot, near: &[Spot]) -> Vec<Spot> {
    let way = (to.pos - from.pos).truncate();
    let length = way.length();
    let mut line = vec![from];
    if length > 1.0 {
        let way = way / length;
        let along = |p: Vec3| (p - from.pos).truncate().dot(way);
        let pieces = length.ceil() as usize;
        let gap = length / pieces as f32;
        for k in 1..pieces {
            let (here, last) = (k as f32 * gap, line[line.len() - 1].pos);
            let fits = |s: &Spot| {
                let at = along(s.pos);
                s.edge && (at - here).abs() <= gap * 0.5 && at > along(last) + gap * 0.25
            };
            let found = near.iter().copied().filter(fits).min_by(|a, b| {
                let far = |s: &Spot| s.pos.distance_squared(last);
                far(a).total_cmp(&far(b))
            });
            // Else the edge nearest where it should pass.
            let found = found.or_else(|| {
                let guess = last.lerp(to.pos, 1.0 / (pieces - k + 1) as f32);
                let (_, q, _, n) = bvh.closest_point(guess, 12.0)?;
                // A curve moves what is nearest a little along the edge.
                spot(bvh, q, n, 12.0).filter(|s| {
                    let ahead = along(s.pos) - along(last);
                    s.edge && ahead > gap * 0.25 && along(s.pos) < here + gap * 1.5
                })
            });
            line.extend(found);
        }
    }
    line.push(to);
    // Where the edge drops steeply the way down runs along it and finds no
    // place on it. The underside straight between its neighbours will do.
    let mut whole = vec![line[0]];
    let mut hits = Vec::new();
    for pair in line.windows(2) {
        let (a, b) = (pair[0].pos, pair[1].pos);
        let across = a.truncate().distance(b.truncate());
        let steps = if across > 1.5 { across.ceil() } else { 1.0 };
        for k in 1..steps as usize {
            let at = a.lerp(b, k as f32 / steps);
            if let Some((pos, normal)) = underside_near(bvh, at, 4.0, &mut hits) {
                whole.push(Spot {
                    pos,
                    normal,
                    edge: false,
                });
            }
        }
        whole.push(pair[1]);
    }
    whole
}

/// The lowest skin straight below a point, just inside the model.
fn below(bvh: &Bvh, point: Vec3, n: Vec3) -> Option<(Vec3, Vec3)> {
    // Halfway into a thin part, so the way down stays inside it.
    let deep = bvh
        .raycast(point - n * 1e-3, -n, 0.6)
        .map_or(0.6, |hit| hit.t);
    let inside = point - n * (deep * 0.5);
    let (lo, _) = bvh.bounds()?;
    let hit = bvh.raycast(inside, -Vec3::Z, inside.z - lo.z + 1.0)?;
    (hit.normal.z < 0.0).then_some((hit.point, hit.normal))
}

/// The underside nearest `at` in its plate column, at most `reach` away.
fn underside_near(bvh: &Bvh, at: Vec3, reach: f32, hits: &mut Vec<Hit>) -> Option<(Vec3, Vec3)> {
    bvh.ray_all(at - Vec3::Z * reach, Vec3::Z, reach * 2.0, hits);
    hits.iter()
        .filter(|h| h.normal.z < -0.02)
        .min_by(|a, b| {
            (a.point.z - at.z)
                .abs()
                .total_cmp(&(b.point.z - at.z).abs())
        })
        .map(|h| (h.point, h.normal))
}

/// True where the underside jumps between two neighbours, as from a wing to
/// the body behind it. One wall cannot follow that.
fn jumps(a: Vec3, b: Vec3) -> bool {
    let rise = (a.z - b.z).abs();
    let across = a.truncate().distance(b.truncate());
    across > 5.0 || (rise > 1.0 && rise > across * 4.0)
}

/// Turns the undersides found along a drawn line into fins: each a row of
/// points [`POINT_GAP_MM`] apart or closer. `None` is a place where the line
/// left the model, and ends one fin.
pub fn rows(bvh: &Bvh, found: &[Option<Spot>]) -> Vec<Vec<(Vec3, Vec3)>> {
    let mut runs: Vec<Vec<(Vec3, Vec3)>> = vec![Vec::new()];
    for spot in found.iter().map(|s| s.map(|s| (s.pos, s.normal))) {
        let run = runs.last_mut().expect("starts with one");
        match (spot, run.last()) {
            (None, None) => {}
            (None, Some(_)) => runs.push(Vec::new()),
            (Some(p), Some(last)) if jumps(last.0, p.0) => runs.push(vec![p]),
            // A line up a wall holds one spot of its lower edge.
            (Some(p), Some(last)) if last.0.truncate().distance(p.0.truncate()) < 0.05 => {}
            (Some(p), _) => run.push(p),
        }
    }
    let mut hits = Vec::new();
    runs.iter()
        .filter_map(|run| {
            let total: f32 = run.windows(2).map(|w| w[0].0.distance(w[1].0)).sum();
            if total < 0.5 {
                return None;
            }
            let pieces = (total / POINT_GAP_MM).ceil().max(1.0) as usize;
            let gap = total / pieces as f32;
            let mut row = vec![run[0]];
            let (mut gone, mut next) = (0.0, gap);
            for w in run.windows(2) {
                let len = w[0].0.distance(w[1].0);
                while row.len() < pieces && next <= gone + len {
                    let t = (next - gone) / len.max(1e-6);
                    let at = w[0].0.lerp(w[1].0, t);
                    row.push(
                        underside_near(bvh, at, len.max(1.0), &mut hits).unwrap_or((at, w[0].1)),
                    );
                    next += gap;
                }
                gone += len;
            }
            row.push(*run.last().expect("has a length"));
            Some(row)
        })
        .collect()
}

/// One point of a fin drawn by hand.
#[derive(Clone, Copy, Debug)]
pub struct Point {
    /// Its place along the fin. Points whose places follow one another are
    /// joined, so taking one out leaves a gap.
    pub place: u32,
    pub pos: Vec3,
    pub normal: Vec3,
}

/// A fin worked out.
pub struct Made {
    pub mesh: Mesh,
    pub bed: Vec<glam::Vec2>,
    /// Points, by index, that the wall cannot reach from below.
    pub failed: Vec<usize>,
    /// Points, by index, left without a neighbour to make a wall with.
    pub alone: Vec<usize>,
}

/// The wall under a row of points. Its shape is the model's own fin shape,
/// whether or not the model finds edge fins by itself.
pub fn build(points: &[Point], bvh: &Bvh, fin: &EdgeFin, platform_only: bool, bed_z: f32) -> Made {
    let fin = fin.sanitized();
    let mut order: Vec<usize> = (0..points.len()).collect();
    order.sort_by_key(|&i| points[i].place);
    let mut lines: Vec<FinLine> = Vec::new();
    let mut failed = Vec::new();
    let mut alone = Vec::new();
    let mut hits = Vec::new();
    let joined = |a: usize, b: usize| {
        points[a].place.checked_add(1) == Some(points[b].place)
            && !jumps(points[a].pos, points[b].pos)
    };
    let mut rest = order.as_slice();
    while !rest.is_empty() {
        let end = (1..rest.len())
            .find(|&k| !joined(rest[k - 1], rest[k]))
            .unwrap_or(rest.len());
        let (run, after) = rest.split_at(end);
        rest = after;
        let mut path: Vec<(Vec3, Vec3)> = Vec::new();
        for pair in run.windows(2) {
            let (a, b) = (points[pair[0]], points[pair[1]]);
            let gap = a.pos.distance(b.pos);
            let steps = (gap / STEP_MM).ceil().max(1.0) as usize;
            path.push((a.pos, a.normal));
            for k in 1..steps {
                let at = a.pos.lerp(b.pos, k as f32 / steps as f32);
                path.push(
                    underside_near(bvh, at, gap.clamp(0.5, 3.0), &mut hits)
                        .unwrap_or((at, a.normal)),
                );
            }
        }
        let last = points[run[run.len() - 1]];
        path.push((last.pos, last.normal));
        let width: f32 = path
            .windows(2)
            .map(|w| w[0].0.truncate().distance(w[1].0.truncate()))
            .sum();
        if width < 0.3 {
            alone.extend_from_slice(run);
            continue;
        }
        let clear: Vec<bool> = run
            .iter()
            .map(|&i| fin_clearance_at(points[i].pos, bvh, platform_only, bed_z).is_some())
            .collect();
        for k in 0..run.len() {
            // The wall is carried over a spot its neighbours both hold.
            let held = clear[k] || (k > 0 && k + 1 < run.len() && clear[k - 1] && clear[k + 1]);
            if !held {
                failed.push(run[k]);
            }
        }
        // Straight down: a fin drawn by hand never steps aside of its line.
        let line = straighten(&path)
            .into_iter()
            .map(|p| (p, -Vec3::Z))
            .collect();
        lines.push((line, false));
    }
    let (mesh, bed) = extrude_fins(lines, bvh, &fin, platform_only, bed_z);
    Made {
        mesh,
        bed,
        failed,
        alone,
    }
}

/// The path without the points a straight line passes close to, so a straight
/// edge becomes one clean wall with room for a vent under it.
fn straighten(path: &[(Vec3, Vec3)]) -> Vec<Vec3> {
    let mut keep = vec![false; path.len()];
    keep[0] = true;
    keep[path.len() - 1] = true;
    let mut spans = vec![(0, path.len() - 1)];
    while let Some((a, b)) = spans.pop() {
        let (from, to) = (path[a].0, path[b].0);
        let along = to - from;
        let far = (a + 1..b)
            .map(|k| {
                let p = path[k].0 - from;
                let t = (p.dot(along) / along.length_squared().max(1e-9)).clamp(0.0, 1.0);
                (k, p.distance(along * t))
            })
            .max_by(|x, y| x.1.total_cmp(&y.1));
        if let Some((k, off)) = far
            && off > STRAIGHT_MM
        {
            keep[k] = true;
            spans.push((a, k));
            spans.push((k, b));
        }
    }
    path.iter()
        .zip(keep)
        .filter_map(|(p, keep)| keep.then_some(p.0))
        .collect()
}

/// True for dice and other shapes made of flat faces, which the edge fins
/// found by themselves are for. Figures and other curved shapes have few
/// straight edges for them to find.
pub fn suits_edge_fins(mesh: &Mesh) -> bool {
    flat_share(mesh) >= 0.4
}

/// How much of a model's surface lies in flat faces, from 0 to 1. A face
/// counts from 0.3 % of the surface, so a whole set of dice in one file does.
fn flat_share(mesh: &Mesh) -> f32 {
    // A sample is plenty for a sculpt of millions of triangles.
    let every = (mesh.indices.len() / 3 / 200_000).max(1);
    let mut faces: std::collections::HashMap<[i8; 3], f32> = Default::default();
    let mut total = 0.0;
    for tri in mesh.indices.chunks_exact(3).step_by(every) {
        let [a, b, c] = [0, 1, 2].map(|k| Vec3::from_array(mesh.vertices[tri[k] as usize]));
        let across = (b - a).cross(c - a);
        let area = across.length();
        if !area.is_normal() {
            continue;
        }
        let n = (across / area * 24.0).round();
        *faces.entry([n.x as i8, n.y as i8, n.z as i8]).or_default() += area;
        total += area;
    }
    if total <= 0.0 {
        return 0.0;
    }
    faces.values().filter(|&&a| a >= total * 0.003).sum::<f32>() / total
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::box_mesh;

    /// A wing standing on edge: 1 mm thick, 40 mm long, its lower edge bowed
    /// from 8 mm up at the ends to 5 mm in the middle.
    fn wing() -> Mesh {
        let mut mesh = Mesh::empty();
        let n = 40u32;
        for i in 0..=n {
            let x = i as f32;
            let low = 5.0 + 3.0 * ((x - 20.0) / 20.0).powi(2);
            for (y, z) in [(0.0, low), (1.0, low), (1.0, 25.0), (0.0, 25.0)] {
                mesh.vertices.push([x, y, z]);
            }
        }
        for i in 0..n {
            for k in 0..4 {
                let (a, b) = (i * 4 + k, i * 4 + (k + 1) % 4);
                mesh.indices.extend([a, b, a + 4, b, b + 4, a + 4]);
            }
        }
        mesh.indices.extend([0, 2, 1, 0, 3, 2]);
        let e = n * 4;
        mesh.indices.extend([e, e + 1, e + 2, e, e + 2, e + 3]);
        assert!(mesh.signed_volume_mm3() > 0.0);
        mesh
    }

    fn bvh(mesh: &Mesh) -> Bvh {
        Bvh::build(&mesh.vertices, &mesh.indices)
    }

    /// A line across the wing's side, well above its lower edge.
    fn drawn(bvh: &Bvh, from: f32, to: f32) -> Vec<Option<Spot>> {
        (0..=200)
            .map(|k| {
                let x = from + (to - from) * k as f32 / 200.0;
                let origin = Vec3::new(x, -20.0, 12.0);
                let hit = bvh.raycast(origin, Vec3::Y, 100.0)?;
                spot(bvh, hit.point, hit.normal, 0.0)
            })
            .collect()
    }

    fn points(row: &[(Vec3, Vec3)]) -> Vec<Point> {
        row.iter()
            .enumerate()
            .map(|(k, &(pos, normal))| Point {
                place: k as u32 + 1,
                pos,
                normal,
            })
            .collect()
    }

    #[test]
    fn a_line_on_the_side_of_a_wing_holds_its_lower_edge() {
        let wing = wing();
        let bvh = bvh(&wing);
        let rows = rows(&bvh, &drawn(&bvh, 3.0, 37.0));
        assert_eq!(rows.len(), 1);
        for (p, n) in &rows[0] {
            let low = 5.0 + 3.0 * ((p.x - 20.0) / 20.0).powi(2);
            assert!((p.z - low).abs() < 0.05, "{p}: the edge is at {low}");
            assert!(p.y > 0.0 && p.y < 1.0 && n.z < 0.0);
        }
        for pair in rows[0].windows(2) {
            assert!(pair[0].0.distance(pair[1].0) <= POINT_GAP_MM * 1.05);
        }
        let made = build(&points(&rows[0]), &bvh, &EdgeFin::default(), true, 0.0);
        assert!(made.failed.is_empty() && made.alone.is_empty());
        assert!(!made.bed.is_empty());
        let health = made.mesh.health();
        assert_eq!((health.open_edges, health.nonmanifold_edges), (0, 0));
        assert!(made.mesh.signed_volume_mm3() > 0.0);
        // It stands on the plate and reaches just into the edge everywhere.
        let wall = Bvh::build(&made.mesh.vertices, &made.mesh.indices);
        let (lo, hi) = wall.bounds().unwrap();
        assert!(lo.z.abs() < 1e-4 && hi.z < 8.3);
        for x in [5.0f32, 12.0, 20.0, 27.3, 35.0] {
            let low = 5.0 + 3.0 * ((x - 20.0) / 20.0).powi(2);
            let y = rows[0][0].0.y;
            let top = wall
                .raycast(Vec3::new(x, y, 20.0), -Vec3::Z, 30.0)
                .expect("a wall under the edge")
                .point
                .z;
            assert!(top > low + 0.03 && top < low + 0.25, "{x}: {top} for {low}");
        }
    }

    #[test]
    fn a_leaning_wing_is_held_at_its_rim_not_its_middle() {
        // A plate 1.5 mm thick leaning 45°, its lower rim along y = 0.
        let mut mesh = box_mesh([0.0, 0.0, 0.0], [30.0, 1.5, 30.0]);
        let (s, c) = std::f32::consts::FRAC_PI_4.sin_cos();
        for v in &mut mesh.vertices {
            let (y, z) = (v[1], v[2]);
            *v = [v[0], y * c + z * s, z * c - y * s + 8.0];
        }
        let plate = bvh(&mesh);
        // Its upper face, seen from above, 4 and 14 mm up from the rim.
        for y in [4.0f32, 14.0] {
            let hit = plate
                .raycast(Vec3::new(12.0, y, 60.0), -Vec3::Z, 100.0)
                .unwrap();
            assert!(hit.normal.z > 0.5);
            let s = spot(&plate, hit.point, hit.normal, 0.0).unwrap();
            let (p, n) = (s.pos, s.normal);
            assert!(s.edge);
            let rim = mesh.vertices.iter().map(|v| v[2]).fold(99.0, f32::min);
            assert!((p.x - 12.0).abs() < 0.05, "{p}");
            assert!(p.z - rim < 1.2 && n.z < 0.0, "{p}: the rim is at {rim}");
        }
        // Seen from below, a point well inside the underside is taken as it
        // is, and one near its lower edge is moved onto the edge.
        let low = mesh
            .vertices
            .iter()
            .copied()
            .map(Vec3::from_array)
            .min_by(|a, b| a.z.total_cmp(&b.z))
            .unwrap();
        for (inside, moved) in [(12.0f32, false), (1.2, true)] {
            let up = plate
                .raycast(Vec3::new(12.0, low.y + inside, -5.0), Vec3::Z, 100.0)
                .unwrap();
            assert!(up.normal.z < UNDER);
            let Spot { pos: p, edge, .. } = spot(&plate, up.point, up.normal, 3.0).unwrap();
            assert_eq!(edge, moved);
            if moved {
                assert!((p.x - 12.0).abs() < 0.05, "{p}");
                assert!(p.z - low.z < 0.2, "{p}: the edge is at {low}");
            } else {
                assert_eq!(p, up.point);
            }
        }
    }

    #[test]
    fn a_round_lower_edge_counts_as_an_edge_all_over() {
        // A log is all rounded: anywhere near its lowest line is that line.
        let mut log = crate::shapes::cylinder(4.0, 30.0);
        for v in &mut log.vertices {
            *v = [v[0], -v[2], v[1] + 14.0];
        }
        let round = bvh(&log);
        for x in [-1.5f32, 1.0, 1.8] {
            let up = round
                .raycast(Vec3::new(x, -15.0, 0.0), Vec3::Z, 100.0)
                .unwrap();
            let s = spot(&round, up.point, up.normal, 3.0).unwrap();
            assert!(s.edge, "{x}");
            assert!(s.pos.x.abs() < 0.7, "{x}: {}", s.pos);
        }
    }

    #[test]
    fn a_bowed_edge_is_followed_in_order_from_click_to_click() {
        // The upright wing bent into an arc, so that its lower edge leaves
        // the straight line between two clicks by several millimetres.
        let mut mesh = wing();
        for v in &mut mesh.vertices {
            v[1] += 7.0 * (1.0 - ((v[0] - 20.0) / 20.0).powi(2));
        }
        let bent = bvh(&mesh);
        let at = |x: f32| {
            let hit = bent
                .raycast(Vec3::new(x, -20.0, 14.0), Vec3::Y, 100.0)
                .unwrap();
            spot(&bent, hit.point, hit.normal, 3.0).unwrap()
        };
        let (from, to) = (at(2.0), at(38.0));
        // What was seen: out of turn, the same place again, and nothing for
        // a stretch in the middle.
        let near: Vec<Spot> = [30.0, 6.0, 5.0, 6.0, 9.0, 8.0, 33.0, 28.0, 33.0]
            .map(at)
            .into();
        let line = along_edge(&bent, from, to, &near);
        assert!(line.windows(2).all(|w| w[1].pos.x > w[0].pos.x));
        for s in &line {
            let u = (s.pos.x - 20.0) / 20.0;
            assert!((s.pos.z - 5.0 - 3.0 * u * u).abs() < 0.15, "{s:?}");
            let y = s.pos.y - 7.0 * (1.0 - u * u);
            assert!((-0.05..1.05).contains(&y), "{s:?}");
        }
        let found: Vec<_> = line.into_iter().map(Some).collect();
        assert_eq!(rows(&bent, &found).len(), 1);
    }

    #[test]
    fn a_stretch_of_edge_not_found_is_held_from_its_underside() {
        // Nothing seen between the clicks, and an edge too far from the
        // straight line for a guess: the wall still runs all the way.
        let bar = bvh(&box_mesh([0.0, 0.0, 6.0], [24.0, 2.0, 12.0]));
        let at = |x: f32| Spot {
            pos: Vec3::new(x, 1.0, 6.0),
            normal: -Vec3::Z,
            edge: true,
        };
        let line = along_edge(&bar, at(1.0), at(23.0), &[]);
        assert!(line.windows(2).all(|w| {
            let step = w[1].pos.x - w[0].pos.x;
            step > 0.0 && step < 1.6
        }));
        assert!(line.iter().all(|s| (s.pos.z - 6.0).abs() < 1e-3));
    }

    #[test]
    fn an_edge_that_climbs_is_held_where_it_was_picked() {
        // An upright blade whose lower edge climbs at 45°. The way down must
        // not slide along the edge to its low end.
        let mut mesh = box_mesh([0.0, 0.0, 0.0], [30.0, 1.0, 60.0]);
        for v in &mut mesh.vertices {
            if v[2] < 1.0 {
                v[2] = 8.0 + v[0];
            }
        }
        let blade = bvh(&mesh);
        for x in [6.0f32, 15.0, 24.0] {
            let hit = blade
                .raycast(Vec3::new(x, -9.0, 45.0), Vec3::Y, 100.0)
                .unwrap();
            let p = spot(&blade, hit.point, hit.normal, 3.0).unwrap().pos;
            assert!((p.x - x).abs() < 0.3, "{x}: {p}");
            assert!((p.z - 8.0 - x).abs() < 0.3, "{x}: {p}");
        }
    }

    #[test]
    fn taking_out_the_middle_leaves_two_walls() {
        let wing = wing();
        let bvh = bvh(&wing);
        let row = rows(&bvh, &drawn(&bvh, 3.0, 37.0)).remove(0);
        let mut some = points(&row);
        some.retain(|p| !(17.0..23.0).contains(&p.pos.x));
        let made = build(&some, &bvh, &EdgeFin::default(), true, 0.0);
        let wall = Bvh::build(&made.mesh.vertices, &made.mesh.indices);
        let under = |x: f32| {
            wall.raycast(Vec3::new(x, row[0].0.y, 20.0), -Vec3::Z, 30.0)
                .is_some()
        };
        assert!(under(10.0) && !under(20.0) && under(30.0));
        // One point on its own cannot be a wall.
        let lone = build(&some[..1], &bvh, &EdgeFin::default(), true, 0.0);
        assert_eq!(lone.alone, [0]);
        assert!(lone.mesh.indices.is_empty());
    }

    #[test]
    fn a_fin_ends_where_the_line_leaves_the_edge() {
        // Two bars at one height with a gap, and a floor far below the gap.
        let mut mesh = box_mesh([0.0, 0.0, 10.0], [10.0, 2.0, 12.0]);
        mesh.append(&box_mesh([14.0, 0.0, 10.0], [24.0, 2.0, 12.0]));
        let split = bvh(&mesh);
        let found: Vec<_> = (0..=240)
            .map(|k| {
                let up = Vec3::new(k as f32 * 0.1, 1.0, -5.0);
                split
                    .raycast(up, Vec3::Z, 100.0)
                    .and_then(|h| spot(&split, h.point, h.normal, 3.0))
            })
            .collect();
        assert_eq!(rows(&split, &found).len(), 2);
        // A step in the underside ends one wall and starts the next.
        let mut mesh = box_mesh([0.0, 0.0, 10.0], [10.0, 2.0, 12.0]);
        mesh.append(&box_mesh([10.0, 0.0, 4.0], [20.0, 2.0, 12.0]));
        let step = bvh(&mesh);
        let found: Vec<_> = (0..=190)
            .map(|k| {
                let up = Vec3::new(k as f32 * 0.1 + 0.05, 1.0, -5.0);
                step.raycast(up, Vec3::Z, 100.0)
                    .and_then(|h| spot(&step, h.point, h.normal, 3.0))
            })
            .collect();
        assert_eq!(rows(&step, &found).len(), 2);
    }

    #[test]
    fn a_fin_that_cannot_reach_the_plate_says_so() {
        // A bar over a shelf, with supports kept to the plate.
        let mut mesh = box_mesh([0.0, 0.0, 10.0], [20.0, 2.0, 12.0]);
        mesh.append(&box_mesh([0.0, -5.0, 0.0], [20.0, 7.0, 2.0]));
        let bvh = bvh(&mesh);
        let line: Vec<_> = [(4.0, 1), (5.0, 2), (6.0, 3)]
            .map(|(x, place)| Point {
                place,
                pos: Vec3::new(x, 1.0, 10.0),
                normal: -Vec3::Z,
            })
            .into();
        let made = build(&line, &bvh, &EdgeFin::default(), true, 0.0);
        assert_eq!(made.failed, [0, 1, 2]);
        assert!(made.mesh.indices.is_empty());
        // Where a model may be stood on, the wall lands on the shelf.
        let made = build(&line, &bvh, &EdgeFin::default(), false, 0.0);
        assert!(made.failed.is_empty() && made.bed.is_empty());
        let low = made.mesh.vertices.iter().map(|v| v[2]).fold(9.0, f32::min);
        assert!((1.8..2.05).contains(&low), "{low}");
    }

    #[test]
    fn edge_fins_suit_flat_faces_only() {
        assert!(suits_edge_fins(&box_mesh([0.0; 3], [10.0; 3])));
        assert!(!suits_edge_fins(&crate::shapes::sphere(10.0)));
        assert!(!suits_edge_fins(&crate::shapes::torus(9.0, 2.5)));
    }
}
