//! Unrolls a curved surface onto the plane, the way Blender's Unwrap does,
//! so a texture can follow it without the streaks a projection leaves.
//!
//! The surface is cut into charts that each turn less than a set angle, and
//! each chart is flattened by least squares conformal maps (Lévy, Petitjean,
//! Ray and Maillot, 2002): every triangle keeps its angles as nearly as the
//! whole allows, so a pattern laid on the flat chart comes back onto the
//! surface with its squares still square. The flattening starts from the
//! chart seen straight on, which also sets which way is up, and is then
//! scaled so a millimetre on the chart is a millimetre on the surface on
//! average.

use glam::{DVec2, Vec2, Vec3};
use std::collections::HashMap;

/// How far a chart may turn from its average direction before it is cut.
pub const CHART_LIMIT_DEG: f32 = 55.0;

/// Where each corner of each face lands on the flat, in millimetres, for
/// the faces that are `on`; `None` for the rest. `up` is the direction
/// that should read as up in the flattened charts where it can.
pub fn unwrap(
    points: &[Vec3],
    faces: &[[u32; 3]],
    on: &[bool],
    up: Vec3,
) -> Vec<Option<[Vec2; 3]>> {
    let mut out = vec![None; faces.len()];
    let normal = |f: usize| {
        let [a, b, c] = faces[f].map(|i| points[i as usize]);
        (b - a).cross(c - a)
    };
    // Faces that share an edge, among those to unwrap. An edge with more
    // than two faces on it is a fold, and charts do not cross it.
    let mut edges: HashMap<(u32, u32), Vec<u32>> = HashMap::new();
    for (f, t) in faces.iter().enumerate() {
        if !on[f] {
            continue;
        }
        for k in 0..3 {
            let (a, b) = (t[k], t[(k + 1) % 3]);
            edges
                .entry((a.min(b), a.max(b)))
                .or_default()
                .push(f as u32);
        }
    }
    let limit = CHART_LIMIT_DEG.to_radians().cos();
    let mut chart_of = vec![u32::MAX; faces.len()];
    let mut charts: Vec<Vec<u32>> = Vec::new();
    for seed in 0..faces.len() {
        if !on[seed] || chart_of[seed] != u32::MAX {
            continue;
        }
        let id = charts.len() as u32;
        let mut members = vec![seed as u32];
        chart_of[seed] = id;
        let mut sum = normal(seed);
        let mut queue = std::collections::VecDeque::from([seed as u32]);
        while let Some(f) = queue.pop_front() {
            let t = faces[f as usize];
            for k in 0..3 {
                let (a, b) = (t[k], t[(k + 1) % 3]);
                let Some(next) = edges.get(&(a.min(b), a.max(b))) else {
                    continue;
                };
                if next.len() != 2 {
                    continue;
                }
                for &g in next {
                    if chart_of[g as usize] != u32::MAX {
                        continue;
                    }
                    let n = normal(g as usize);
                    let (Some(n1), Some(avg)) = (n.try_normalize(), sum.try_normalize()) else {
                        // A sliver goes with its neighbour.
                        chart_of[g as usize] = id;
                        members.push(g);
                        queue.push_back(g);
                        continue;
                    };
                    if n1.dot(avg) >= limit {
                        chart_of[g as usize] = id;
                        members.push(g);
                        sum += n;
                        queue.push_back(g);
                    }
                }
            }
        }
        charts.push(members);
    }
    for members in &charts {
        let flat = flatten(points, faces, members, up);
        for (&f, uv) in members.iter().zip(flat) {
            out[f as usize] = Some(uv);
        }
    }
    // The seam that has to jump ends up across from where the lining up
    // starts, so start from the biggest charts facing the usual view, from
    // the front right: the jump goes round the back.
    let toward = Vec3::new(0.5, -0.85, 0.0).normalize();
    let score: Vec<f32> = charts
        .iter()
        .map(|members| {
            let sum = members
                .iter()
                .fold(Vec3::ZERO, |acc, &f| acc + normal(f as usize));
            let facing = sum.try_normalize().map_or(0.0, |n| n.dot(toward));
            members.len() as f32 * (1.5 + facing)
        })
        .collect();
    line_up(&mut out, faces, &chart_of, &charts, &score);
    out
}

/// Slides the charts so the pattern runs on across the seams where they
/// meet: from the best `score` outwards, each one joins the placed chart
/// it shares the longest seam with, matched where their shared corners
/// lie on average. Only a seam that closes a loop, such as the last one
/// round a tube, is left to jump.
fn line_up(
    out: &mut [Option<[Vec2; 3]>],
    faces: &[[u32; 3]],
    chart_of: &[u32],
    charts: &[Vec<u32>],
    score: &[f32],
) {
    if charts.len() < 2 {
        return;
    }
    // Where each corner lies in each chart it belongs to.
    let mut at: HashMap<(u32, u32), Vec2> = HashMap::new();
    for (f, uv) in out.iter().enumerate() {
        let Some(uv) = uv else {
            continue;
        };
        for k in 0..3 {
            at.entry((faces[f][k], chart_of[f])).or_insert(uv[k]);
        }
    }
    let mut charts_at: HashMap<u32, Vec<(u32, Vec2)>> = HashMap::new();
    for (&(v, c), &uv) in &at {
        charts_at.entry(v).or_default().push((c, uv));
    }
    // For each pair of charts that meet: how many corners they share, and
    // how far apart those corners lie on the flat, summed.
    let mut seams: HashMap<(u32, u32), (DVec2, u32)> = HashMap::new();
    for list in charts_at.values() {
        for (i, &(a, ua)) in list.iter().enumerate() {
            for &(b, ub) in &list[i + 1..] {
                let entry = seams.entry((a, b)).or_insert((DVec2::ZERO, 0));
                entry.0 += (ua - ub).as_dvec2();
                entry.1 += 1;
                let entry = seams.entry((b, a)).or_insert((DVec2::ZERO, 0));
                entry.0 += (ub - ua).as_dvec2();
                entry.1 += 1;
            }
        }
    }
    let mut next: Vec<Vec<u32>> = vec![Vec::new(); charts.len()];
    for &(a, b) in seams.keys() {
        next[a as usize].push(b);
    }
    let mut shift: Vec<Option<DVec2>> = vec![None; charts.len()];
    let mut order: Vec<usize> = (0..charts.len()).collect();
    order.sort_by(|&a, &b| score[b].total_cmp(&score[a]));
    for seed in order {
        if shift[seed].is_some() {
            continue;
        }
        shift[seed] = Some(DVec2::ZERO);
        let mut heap = std::collections::BinaryHeap::new();
        let reach = |heap: &mut std::collections::BinaryHeap<(u32, u32, u32)>, from: u32| {
            for &to in &next[from as usize] {
                heap.push((seams[&(from, to)].1, from, to));
            }
        };
        reach(&mut heap, seed as u32);
        while let Some((_, from, to)) = heap.pop() {
            if shift[to as usize].is_some() {
                continue;
            }
            // Where `to` should sit so its shared corners land on `from`'s.
            let (sum, count) = seams[&(from, to)];
            let gap = sum / f64::from(count);
            shift[to as usize] = Some(shift[from as usize].unwrap_or_default() + gap);
            reach(&mut heap, to);
        }
    }
    for (f, uv) in out.iter_mut().enumerate() {
        let Some(uv) = uv else {
            continue;
        };
        if let Some(by) = shift[chart_of[f] as usize] {
            let by = by.as_vec2();
            for p in uv.iter_mut() {
                *p += by;
            }
        }
    }
}

/// Flattens one chart: corner positions on the flat for each of its faces.
fn flatten(points: &[Vec3], faces: &[[u32; 3]], members: &[u32], up: Vec3) -> Vec<[Vec2; 3]> {
    // The chart's own numbering of its corners.
    let mut local: HashMap<u32, usize> = HashMap::new();
    let mut corners: Vec<Vec3> = Vec::new();
    let tris: Vec<[usize; 3]> = members
        .iter()
        .map(|&f| {
            faces[f as usize].map(|i| {
                *local.entry(i).or_insert_with(|| {
                    corners.push(points[i as usize]);
                    corners.len() - 1
                })
            })
        })
        .collect();
    let n = corners.len();
    // Seen straight on: the chart's average direction, with up as up.
    let mut sum = Vec3::ZERO;
    let mut area3 = 0.0f64;
    for t in &tris {
        let [a, b, c] = t.map(|i| corners[i]);
        let cross = (b - a).cross(c - a);
        sum += cross;
        area3 += f64::from(cross.length()) * 0.5;
    }
    let normal = sum.try_normalize().unwrap_or(Vec3::Z);
    // Up on a wall reads as up on the flat. A chart facing up or down is
    // seen as from above instead, with the way ahead as up, so floors and
    // roofs line up with the planar mappings.
    let ahead = {
        let a = if up.y.abs() < 0.9 { Vec3::Y } else { Vec3::X };
        (a - up * a.dot(up)).normalize()
    };
    let reference = if normal.dot(up).abs() > 0.7 {
        ahead
    } else {
        up
    };
    let mut e2 = reference - normal * reference.dot(normal);
    if e2.length_squared() < 1e-6 {
        e2 = normal.any_orthonormal_vector();
    }
    // Across is up × normal, so the chart reads the right way from outside.
    let e2 = e2.normalize();
    let e1 = e2.cross(normal).normalize();
    let start: Vec<DVec2> = corners
        .iter()
        .map(|p| DVec2::new(f64::from(p.dot(e1)), f64::from(p.dot(e2))))
        .collect();
    if n < 3 || tris.len() < 2 {
        return tris.iter().map(|t| t.map(|i| start[i].as_vec2())).collect();
    }
    // Pin the two corners farthest apart across the view, where they are
    // seen; the rest settle round them.
    let (mut lo, mut hi) = (0, 0);
    for (i, s) in start.iter().enumerate() {
        if s.x < start[lo].x {
            lo = i;
        }
        if s.x > start[hi].x {
            hi = i;
        }
    }
    if lo == hi {
        return tris.iter().map(|t| t.map(|i| start[i].as_vec2())).collect();
    }
    let mut uv = solve_lscm(&corners, &tris, &start, [lo, hi]);
    // A millimetre on the flat is a millimetre on the surface, on average.
    let mut area2 = 0.0f64;
    for t in &tris {
        let [a, b, c] = t.map(|i| uv[i]);
        area2 += ((b - a).perp_dot(c - a) * 0.5).abs();
    }
    // The pins stay where the chart was first seen, which turns a curved
    // chart a little when they sit at different heights: turn it back so
    // up on the surface reads as up on the flat, on average.
    let pointing = mapped_direction(&corners, &tris, &uv, reference);
    let turn = if pointing.length_squared() > 1e-18 {
        std::f64::consts::FRAC_PI_2 - pointing.y.atan2(pointing.x)
    } else {
        0.0
    };
    let scale = if area2 > 1e-12 && area3 > 1e-12 {
        (area3 / area2).sqrt()
    } else {
        1.0
    };
    let middle = uv.iter().fold(DVec2::ZERO, |acc, p| acc + *p) / n as f64;
    let spin = DVec2::from_angle(turn) * scale;
    for p in &mut uv {
        *p = middle + spin.rotate(*p - middle);
    }
    tris.iter().map(|t| t.map(|i| uv[i].as_vec2())).collect()
}

/// Which way `reference` points on the flat, averaged over the chart's
/// faces by area and by how much of it lies in each face.
fn mapped_direction(corners: &[Vec3], tris: &[[usize; 3]], uv: &[DVec2], reference: Vec3) -> DVec2 {
    let mut sum = DVec2::ZERO;
    for t in tris {
        let [a, b, c] = t.map(|i| corners[i].as_dvec3());
        let (ab, ac) = (b - a, c - a);
        let cross = ab.cross(ac);
        let double_area = cross.length();
        if double_area < 1e-12 {
            continue;
        }
        let n = cross / double_area;
        let r = reference.as_dvec3();
        let r = r - n * r.dot(n);
        // The reference as a mix of the face's two edges, carried over to
        // the same mix of the edges on the flat.
        let (g11, g12, g22) = (ab.dot(ab), ab.dot(ac), ac.dot(ac));
        let det = g11 * g22 - g12 * g12;
        if det.abs() < 1e-18 {
            continue;
        }
        let (r1, r2) = (r.dot(ab), r.dot(ac));
        let (alpha, beta) = ((r1 * g22 - r2 * g12) / det, (r2 * g11 - r1 * g12) / det);
        let [ua, ub, uc] = t.map(|i| uv[i]);
        let d = (ub - ua) * alpha + (uc - ua) * beta;
        sum += d.normalize_or_zero() * double_area * r.length();
    }
    sum
}

/// One row of the least squares system: up to six unknowns and their
/// weights. Columns 0..n are across, n..2n up.
type Row = [(usize, f64); 6];

/// Least squares conformal map of the chart, with two corners held where
/// `start` puts them, solved by conjugate gradients from `start`.
fn solve_lscm(
    corners: &[Vec3],
    tris: &[[usize; 3]],
    start: &[DVec2],
    pins: [usize; 2],
) -> Vec<DVec2> {
    let n = corners.len();
    let pinned = |i: usize| pins.contains(&i);
    let mut rows: Vec<Row> = Vec::with_capacity(tris.len() * 2);
    for t in tris {
        let [a, b, c] = t.map(|i| corners[i].as_dvec3());
        let ab = b - a;
        let len = ab.length();
        let cross = ab.cross(c - a);
        let double_area = cross.length();
        if len < 1e-12 || double_area < 1e-12 {
            continue;
        }
        // The triangle in its own plane, turning the same way as seen from
        // outside.
        let x = ab / len;
        let y = (cross / double_area).cross(x);
        let local = [
            DVec2::ZERO,
            DVec2::new(len, 0.0),
            DVec2::new((c - a).dot(x), (c - a).dot(y)),
        ];
        let weight = (double_area * 0.5).sqrt();
        // How each corner's value tilts the triangle's slope.
        let slope = |j: usize| {
            let e = local[(j + 2) % 3] - local[(j + 1) % 3];
            DVec2::new(-e.y, e.x) / double_area
        };
        let g = [slope(0), slope(1), slope(2)];
        // Angles kept: the slope of up is the slope of across turned a
        // quarter, u_x = v_y and u_y = -v_x.
        let mut first: Row = [(0, 0.0); 6];
        let mut second: Row = [(0, 0.0); 6];
        for j in 0..3 {
            let i = t[j];
            first[j] = (i, weight * g[j].x);
            first[j + 3] = (n + i, -weight * g[j].y);
            second[j] = (i, weight * g[j].y);
            second[j + 3] = (n + i, weight * g[j].x);
        }
        rows.push(first);
        rows.push(second);
    }
    let mut x: Vec<f64> = start
        .iter()
        .map(|p| p.x)
        .chain(start.iter().map(|p| p.y))
        .collect();
    let free = |col: usize| !pinned(col % n);
    // Residual b - A x, where the pinned corners' share is the known part.
    let apply = |x: &[f64], out: &mut Vec<f64>| {
        out.clear();
        out.extend(
            rows.iter()
                .map(|row| row.iter().map(|&(c, w)| w * x[c]).sum::<f64>()),
        );
    };
    let apply_t = |r: &[f64], out: &mut Vec<f64>| {
        out.clear();
        out.resize(2 * n, 0.0);
        for (row, &value) in rows.iter().zip(r) {
            for &(c, w) in row {
                out[c] += w * value;
            }
        }
        for (c, v) in out.iter_mut().enumerate() {
            if !free(c) {
                *v = 0.0;
            }
        }
    };
    let mut ax = Vec::new();
    apply(&x, &mut ax);
    let mut r: Vec<f64> = ax.iter().map(|v| -v).collect();
    let mut s = Vec::new();
    apply_t(&r, &mut s);
    let mut p = s.clone();
    let mut gamma: f64 = s.iter().map(|v| v * v).sum();
    let first_gamma = gamma;
    let mut q = Vec::new();
    for _ in 0..3000 {
        if gamma <= first_gamma * 1e-14 || gamma < 1e-30 {
            break;
        }
        apply(&p, &mut q);
        let qq: f64 = q.iter().map(|v| v * v).sum();
        if qq < 1e-300 {
            break;
        }
        let alpha = gamma / qq;
        for (xi, pi) in x.iter_mut().zip(&p) {
            *xi += alpha * pi;
        }
        for (ri, qi) in r.iter_mut().zip(&q) {
            *ri -= alpha * qi;
        }
        apply_t(&r, &mut s);
        let next: f64 = s.iter().map(|v| v * v).sum();
        let beta = next / gamma;
        gamma = next;
        for (pi, si) in p.iter_mut().zip(&s) {
            *pi = si + beta * *pi;
        }
    }
    (0..n).map(|i| DVec2::new(x[i], x[n + i])).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A strip of a cylinder of radius `r`, `turn` radians round and
    /// `height` tall, in `around` × `up` quads.
    fn cylinder_strip(
        r: f32,
        turn: f32,
        height: f32,
        around: usize,
        up: usize,
    ) -> (Vec<Vec3>, Vec<[u32; 3]>) {
        let mut points = Vec::new();
        for j in 0..=up {
            for i in 0..=around {
                let a = turn * i as f32 / around as f32;
                points.push(Vec3::new(
                    r * a.cos(),
                    r * a.sin(),
                    height * j as f32 / up as f32,
                ));
            }
        }
        let w = around as u32 + 1;
        let mut faces = Vec::new();
        for j in 0..up as u32 {
            for i in 0..around as u32 {
                let (a, b, c, d) = (
                    j * w + i,
                    j * w + i + 1,
                    (j + 1) * w + i + 1,
                    (j + 1) * w + i,
                );
                faces.push([a, b, c]);
                faces.push([a, c, d]);
            }
        }
        (points, faces)
    }

    #[test]
    fn a_curved_strip_unrolls_to_its_true_size() {
        // Ninety degrees of a 20 mm cylinder: 31.4 mm round, 20 mm tall.
        let (points, faces) = cylinder_strip(20.0, std::f32::consts::FRAC_PI_2, 20.0, 24, 8);
        let on = vec![true; faces.len()];
        let uv = unwrap(&points, &faces, &on, Vec3::Z);
        assert!(uv.iter().all(Option::is_some));
        // One chart: the strip turns 90°, within the limit either side of
        // its middle.
        let all: Vec<Vec2> = uv
            .iter()
            .flatten()
            .flat_map(|t| t.iter().copied())
            .collect();
        let (lo, hi) = all.iter().fold((Vec2::MAX, Vec2::MIN), |(lo, hi), p| {
            (lo.min(*p), hi.max(*p))
        });
        let size = hi - lo;
        let round = 20.0 * std::f32::consts::FRAC_PI_2;
        assert!((size.x - round).abs() < 0.03 * round, "{size}");
        assert!((size.y - 20.0).abs() < 0.03 * 20.0, "{size}");
        // Up the cylinder is up on the flat.
        let [a, _, c] = uv[0].unwrap();
        assert!(c.y > a.y);
        // Every triangle keeps its shape: right angles stay right.
        for (t, flat) in faces.iter().zip(&uv) {
            let flat = flat.unwrap();
            let [a, b, c] = t.map(|i| points[i as usize]);
            let true_angle = (b - a).angle_between(c - a);
            let flat_angle = (flat[1] - flat[0]).angle_to(flat[2] - flat[0]).abs();
            assert!(
                (true_angle - flat_angle).abs() < 0.05,
                "{true_angle} {flat_angle}"
            );
        }
    }

    #[test]
    fn a_slanting_strip_still_stands_upright() {
        // A strip that climbs as it goes round, like a thread: the corners
        // held while it is flattened sit at different heights, and up on
        // the wall must still read as up on the flat.
        let (mut points, faces) = cylinder_strip(15.0, 1.6, 10.0, 24, 6);
        for p in &mut points {
            p.z += 6.0 * p.y.atan2(p.x);
        }
        let on = vec![true; faces.len()];
        let uv = unwrap(&points, &faces, &on, Vec3::Z);
        for (k, flat) in uv.iter().enumerate().filter(|(k, _)| k % 2 == 1) {
            // [a, c, d]: a to d runs straight up the wall.
            let [a, _, d] = flat.unwrap();
            let rise = d - a;
            assert!(
                rise.y > 0.0 && rise.x.abs() < 0.03 * rise.y,
                "face {k}: {rise}"
            );
        }
    }

    #[test]
    fn floors_read_like_the_view_from_above() {
        // A square floor facing up: across is X and up is Y, as planar from
        // above lays it, and the floor's size is kept.
        let points = vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(10.0, 0.0, 0.0),
            Vec3::new(10.0, 10.0, 0.0),
            Vec3::new(0.0, 10.0, 0.0),
        ];
        let faces = vec![[0, 1, 2], [0, 2, 3]];
        let uv = unwrap(&points, &faces, &[true, true], Vec3::Z);
        let [a, b, c] = uv[0].unwrap();
        let (x, y) = (b - a, c - b);
        assert!((x - Vec2::new(10.0, 0.0)).length() < 1e-3, "{x}");
        assert!((y - Vec2::new(0.0, 10.0)).length() < 1e-3, "{y}");
    }

    #[test]
    fn a_whole_tube_is_cut_into_charts() {
        let (points, faces) = cylinder_strip(10.0, std::f32::consts::TAU, 10.0, 48, 4);
        let on = vec![true; faces.len()];
        let uv = unwrap(&points, &faces, &on, Vec3::Z);
        assert!(uv.iter().all(Option::is_some));
        // Each chart still keeps lengths along the surface: the edge round
        // the tube is about as long on the flat.
        for (t, flat) in faces.iter().zip(&uv) {
            let flat = flat.unwrap();
            let [a, b, _] = t.map(|i| points[i as usize]);
            let ratio = (flat[1] - flat[0]).length() / (b - a).length();
            assert!(ratio > 0.8 && ratio < 1.25, "{ratio}");
        }
    }

    #[test]
    fn charts_line_up_where_they_meet() {
        // Two squares side by side, each its own chart, flattened apart:
        // the second slides over to meet the first along their shared edge.
        let faces = [[0, 1, 4], [0, 4, 3], [1, 2, 5], [1, 5, 4]];
        let v = Vec2::new;
        let mut out = vec![
            Some([v(0.0, 0.0), v(1.0, 0.0), v(1.0, 1.0)]),
            Some([v(0.0, 0.0), v(1.0, 1.0), v(0.0, 1.0)]),
            Some([v(10.0, 5.0), v(11.0, 5.0), v(11.0, 6.0)]),
            Some([v(10.0, 5.0), v(11.0, 6.0), v(10.0, 6.0)]),
        ];
        line_up(
            &mut out,
            &faces,
            &[0, 0, 1, 1],
            &[vec![0, 1], vec![2, 3]],
            &[2.0, 2.0],
        );
        assert_eq!(out[0].unwrap()[0], Vec2::ZERO);
        for (got, want) in out[2]
            .unwrap()
            .iter()
            .zip([v(1.0, 0.0), v(2.0, 0.0), v(2.0, 1.0)])
        {
            assert!((*got - want).length() < 1e-5, "{got} against {want}");
        }
    }

    #[test]
    fn round_a_closed_tube_only_the_last_seam_jumps() {
        let around = 48u32;
        let (points, mut faces) =
            cylinder_strip(10.0, std::f32::consts::TAU, 10.0, around as usize, 4);
        // Close the tube: the last column is the first.
        for t in &mut faces {
            for v in t.iter_mut() {
                if *v % (around + 1) == around {
                    *v -= around;
                }
            }
        }
        let on = vec![true; faces.len()];
        let uv = unwrap(&points, &faces, &on, Vec3::Z);
        let mut seen: HashMap<u32, Vec<Vec2>> = HashMap::new();
        for (t, flat) in faces.iter().zip(&uv) {
            for (&v, p) in t.iter().zip(flat.unwrap()) {
                seen.entry(v).or_default().push(p);
            }
        }
        let jumps = seen
            .values()
            .filter(|at| at.iter().any(|p| (*p - at[0]).length() > 0.05))
            .count();
        // One column of five corners: the seam that closes the loop, where
        // the way round comes back 62.8 mm on.
        assert_eq!(jumps, 5);
    }

    #[test]
    fn faces_left_out_stay_out() {
        let (points, faces) = cylinder_strip(10.0, 1.0, 10.0, 4, 2);
        let mut on = vec![true; faces.len()];
        on[0] = false;
        let uv = unwrap(&points, &faces, &on, Vec3::Z);
        assert!(uv[0].is_none());
        assert!(uv[1..].iter().all(Option::is_some));
    }
}
