//! Skate rafts: pads under the pillars that reach the bed, joined where
//! they sit close together, with a flared lip a scraper can get under.

use crate::mesh::Mesh;
use std::collections::HashMap;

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
    let thickness = thickness.clamp(0.2, 5.0);
    let oversize = oversize.clamp(0.0, 30.0);
    let flare = thickness * angle_deg.clamp(0.0, 70.0).to_radians().tan();
    let half = (foot_diam_mm.max(0.8) * 0.5 + oversize).clamp(1.0, 40.0);
    let pillars: Vec<(f32, f32)> = bed_points.to_vec();
    if pillars.is_empty() {
        return None;
    }
    let cell = 0.25_f32;
    let pad = half + flare + cell * 2.0;
    let mut min_x = f32::MAX;
    let mut min_y = f32::MAX;
    let mut max_x = f32::MIN;
    let mut max_y = f32::MIN;
    for &(x, y) in &pillars {
        min_x = min_x.min(x - half);
        min_y = min_y.min(y - half);
        max_x = max_x.max(x + half);
        max_y = max_y.max(y + half);
    }
    let origin_x = min_x - pad;
    let origin_y = min_y - pad;
    let w = ((max_x - min_x + pad * 2.0) / cell).ceil() as usize + 2;
    let h = ((max_y - min_y + pad * 2.0) / cell).ceil() as usize + 2;
    if w < 2 || h < 2 || w.saturating_mul(h) > 4_000_000 {
        return None;
    }
    let mut solid = vec![false; w * h];
    for &(cx, cy) in &pillars {
        stamp_square(&mut solid, origin_x, origin_y, cell, w, h, cx, cy, half);
    }
    let link = half * 3.2;
    for i in 0..pillars.len() {
        for j in (i + 1)..pillars.len() {
            let (ax, ay) = pillars[i];
            let (bx, by) = pillars[j];
            let dx = bx - ax;
            let dy = by - ay;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist < 0.2 || dist > link {
                continue;
            }
            let steps = ((dist / (cell * 0.5)).ceil() as i32).max(1);
            for s in 0..=steps {
                let t = s as f32 / steps as f32;
                stamp_square(
                    &mut solid,
                    origin_x,
                    origin_y,
                    cell,
                    w,
                    h,
                    ax + dx * t,
                    ay + dy * t,
                    half,
                );
            }
        }
    }
    fill_mask_holes(&mut solid, w, h);
    let loops = trace_loops(&solid, w, h, origin_x, origin_y, cell);
    let mesh = extrude_skates(&loops, thickness, flare);
    if mesh.triangle_count() == 0 {
        None
    } else {
        Some(mesh)
    }
}

fn stamp_square(
    solid: &mut [bool],
    origin_x: f32,
    origin_y: f32,
    cell: f32,
    w: usize,
    h: usize,
    cx: f32,
    cy: f32,
    half: f32,
) {
    let x0 = ((cx - half - origin_x) / cell).floor() as isize;
    let x1 = ((cx + half - origin_x) / cell).ceil() as isize;
    let y0 = ((cy - half - origin_y) / cell).floor() as isize;
    let y1 = ((cy + half - origin_y) / cell).ceil() as isize;
    for y in y0.max(0)..=y1.min(h as isize - 1) {
        for x in x0.max(0)..=x1.min(w as isize - 1) {
            let px = origin_x + (x as f32 + 0.5) * cell;
            let py = origin_y + (y as f32 + 0.5) * cell;
            if (px - cx).abs() <= half + cell * 0.5 && (py - cy).abs() <= half + cell * 0.5 {
                solid[y as usize * w + x as usize] = true;
            }
        }
    }
}

fn fill_mask_holes(mask: &mut [bool], w: usize, h: usize) {
    let mut outside = vec![false; mask.len()];
    let mut stack = Vec::new();
    for x in 0..w {
        stack.push(x);
        if h > 1 {
            stack.push((h - 1) * w + x);
        }
    }
    for y in 0..h {
        stack.push(y * w);
        if w > 1 {
            stack.push(y * w + (w - 1));
        }
    }
    while let Some(i) = stack.pop() {
        if i >= mask.len() || outside[i] || mask[i] {
            continue;
        }
        outside[i] = true;
        let x = i % w;
        let y = i / w;
        if x > 0 {
            stack.push(i - 1);
        }
        if x + 1 < w {
            stack.push(i + 1);
        }
        if y > 0 {
            stack.push(i - w);
        }
        if y + 1 < h {
            stack.push(i + w);
        }
    }
    for (bit, out) in mask.iter_mut().zip(outside.iter()) {
        if !out {
            *bit = true;
        }
    }
}

fn trace_loops(
    solid: &[bool],
    w: usize,
    h: usize,
    origin_x: f32,
    origin_y: f32,
    cell: f32,
) -> Vec<Vec<[f32; 2]>> {
    let mut edges: HashMap<(i32, i32), Vec<(i32, i32)>> = HashMap::new();
    let add = |edges: &mut HashMap<(i32, i32), Vec<(i32, i32)>>, a: (i32, i32), b: (i32, i32)| {
        edges.entry(a).or_default().push(b);
    };
    let inside = |x: i32, y: i32| -> bool {
        x >= 0
            && y >= 0
            && (x as usize) < w
            && (y as usize) < h
            && solid[y as usize * w + x as usize]
    };
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            if !inside(x, y) {
                continue;
            }
            if !inside(x, y - 1) {
                add(&mut edges, (x, y), (x + 1, y));
            }
            if !inside(x + 1, y) {
                add(&mut edges, (x + 1, y), (x + 1, y + 1));
            }
            if !inside(x, y + 1) {
                add(&mut edges, (x + 1, y + 1), (x, y + 1));
            }
            if !inside(x - 1, y) {
                add(&mut edges, (x, y + 1), (x, y));
            }
        }
    }
    let starts: Vec<(i32, i32)> = edges.keys().copied().collect();
    let mut loops = Vec::new();
    for start in starts {
        while edges.get(&start).is_some_and(|v| !v.is_empty()) {
            let mut cur = start;
            let mut pts = Vec::new();
            for _ in 0..edges.len() + 4 {
                let Some(next) = edges.get_mut(&cur).and_then(|v| {
                    if v.is_empty() {
                        None
                    } else {
                        Some(v.remove(0))
                    }
                }) else {
                    break;
                };
                pts.push(cur);
                if next == start {
                    break;
                }
                cur = next;
            }
            let poly = simplify_loop(pts, origin_x, origin_y, cell);
            if poly.len() >= 3 {
                loops.push(poly);
            }
        }
    }
    loops
}

fn simplify_loop(pts: Vec<(i32, i32)>, origin_x: f32, origin_y: f32, cell: f32) -> Vec<[f32; 2]> {
    if pts.len() < 3 {
        return Vec::new();
    }
    let mut poly: Vec<[f32; 2]> = pts
        .into_iter()
        .map(|(x, y)| [origin_x + x as f32 * cell, origin_y + y as f32 * cell])
        .collect();
    let mut changed = true;
    let mut guard = 0;
    while changed && poly.len() >= 4 && guard < 8 {
        guard += 1;
        changed = false;
        let n = poly.len();
        let mut next = Vec::with_capacity(n);
        for i in 0..n {
            let a = poly[(i + n - 1) % n];
            let b = poly[i];
            let c = poly[(i + 1) % n];
            let abx = b[0] - a[0];
            let aby = b[1] - a[1];
            let bcx = c[0] - b[0];
            let bcy = c[1] - b[1];
            let cross = (abx * bcy - aby * bcx).abs();
            let scale = abx.hypot(aby) + bcx.hypot(bcy);
            if cross < 0.02 * scale.max(0.25) {
                changed = true;
                continue;
            }
            next.push(b);
        }
        if next.len() >= 3 {
            poly = next;
        } else {
            break;
        }
    }
    let area = polygon_area(&poly);
    if area.abs() < 0.4 {
        return Vec::new();
    }
    if area < 0.0 {
        poly.reverse();
    }
    poly
}

fn polygon_area(poly: &[[f32; 2]]) -> f32 {
    let mut acc = 0.0f32;
    for i in 0..poly.len() {
        let a = poly[i];
        let b = poly[(i + 1) % poly.len()];
        acc += a[0] * b[1] - b[0] * a[1];
    }
    acc * 0.5
}

fn extrude_skates(loops: &[Vec<[f32; 2]>], thickness: f32, flare: f32) -> Mesh {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for top in loops {
        if top.len() < 3 {
            continue;
        }
        // The traced loop is the bed footprint. Offset the top outward so
        // the skate overhangs the plate instead of wedging onto it.
        let lip = offset_polygon(top, flare);
        if lip.len() != top.len() {
            continue;
        }
        let top_i = vertices.len() as u32;
        for p in &lip {
            vertices.push([p[0], p[1], thickness]);
        }
        let bot_i = vertices.len() as u32;
        for p in top {
            vertices.push([p[0], p[1], 0.0]);
        }
        for tri in triangulate(&lip) {
            indices.extend_from_slice(&[top_i + tri[0], top_i + tri[1], top_i + tri[2]]);
        }
        for tri in triangulate(top) {
            indices.extend_from_slice(&[bot_i + tri[0], bot_i + tri[2], bot_i + tri[1]]);
        }
        let n = top.len() as u32;
        for i in 0..n {
            let j = (i + 1) % n;
            indices.extend_from_slice(&[
                top_i + i,
                bot_i + i,
                bot_i + j,
                top_i + i,
                bot_i + j,
                top_i + j,
            ]);
        }
    }
    Mesh { vertices, indices }
}

fn offset_polygon(poly: &[[f32; 2]], dist: f32) -> Vec<[f32; 2]> {
    if dist < 0.02 {
        return poly.to_vec();
    }
    let n = poly.len();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let prev = poly[(i + n - 1) % n];
        let curr = poly[i];
        let next = poly[(i + 1) % n];
        let e0 = unit2(curr[0] - prev[0], curr[1] - prev[1]);
        let e1 = unit2(next[0] - curr[0], next[1] - curr[1]);
        let n0 = [e0[1], -e0[0]];
        let n1 = [e1[1], -e1[0]];
        let mut bx = n0[0] + n1[0];
        let mut by = n0[1] + n1[1];
        let len = bx.hypot(by);
        if len < 1e-5 {
            bx = n0[0];
            by = n0[1];
        } else {
            bx /= len;
            by /= len;
        }
        let denom = (bx * n0[0] + by * n0[1]).abs().max(0.35);
        let scale = (dist / denom).min(dist * 3.0);
        out.push([curr[0] + bx * scale, curr[1] + by * scale]);
    }
    out
}

fn unit2(x: f32, y: f32) -> [f32; 2] {
    let len = x.hypot(y);
    if len < 1e-8 {
        [1.0, 0.0]
    } else {
        [x / len, y / len]
    }
}

fn triangulate(poly: &[[f32; 2]]) -> Vec<[u32; 3]> {
    let mut idx: Vec<usize> = (0..poly.len()).collect();
    let mut tris = Vec::new();
    let mut guard = 0;
    let limit = poly.len() * poly.len() + 4;
    while idx.len() > 3 && guard < limit {
        guard += 1;
        let n = idx.len();
        let mut clipped = false;
        for i in 0..n {
            let ia = idx[(i + n - 1) % n];
            let ib = idx[i];
            let ic = idx[(i + 1) % n];
            if !convex_corner(poly[ia], poly[ib], poly[ic]) {
                continue;
            }
            let mut blocked = false;
            for &j in &idx {
                if j == ia || j == ib || j == ic {
                    continue;
                }
                if point_in_tri2(poly[j], poly[ia], poly[ib], poly[ic]) {
                    blocked = true;
                    break;
                }
            }
            if blocked {
                continue;
            }
            tris.push([ia as u32, ib as u32, ic as u32]);
            idx.remove(i);
            clipped = true;
            break;
        }
        if !clipped {
            break;
        }
    }
    if idx.len() == 3 {
        tris.push([idx[0] as u32, idx[1] as u32, idx[2] as u32]);
    }
    tris
}

fn convex_corner(a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> bool {
    let cross = (b[0] - a[0]) * (c[1] - b[1]) - (b[1] - a[1]) * (c[0] - b[0]);
    cross > 1e-5
}

fn point_in_tri2(p: [f32; 2], a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> bool {
    let c0 = (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]);
    let c1 = (c[0] - b[0]) * (p[1] - b[1]) - (c[1] - b[1]) * (p[0] - b[0]);
    let c2 = (a[0] - c[0]) * (p[1] - c[1]) - (a[1] - c[1]) * (p[0] - c[0]);
    c0 > 1e-4 && c1 > 1e-4 && c2 > 1e-4
}
