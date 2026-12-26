//! The face of a cut: a smooth sheet across a closed line, as heights over
//! the plane the line lies along best. Its rim is the line itself, point
//! for point, so it closes both pieces without a gap.

use glam::{Vec2, Vec3};
use manifold_rust::linalg::Vec2 as KVec2;
use rayon::prelude::*;
use std::collections::HashMap;

const CELLS: usize = 40;

#[derive(Clone, Debug, Default)]
pub(super) struct Sheet {
    /// The rim's points first, in the line's order.
    pub points: Vec<Vec2>,
    pub z: Vec<f32>,
    /// Counterclockwise on the plane.
    pub tris: Vec<[u32; 3]>,
    pub rim: usize,
    lo: Vec2,
    hi: Vec2,
    cells: Vec<Vec<u32>>,
}

fn turn(a: Vec2, b: Vec2, c: Vec2) -> f32 {
    (b - a).perp_dot(c - a)
}

/// Whether two stretches of a line cross.
fn cross(a: Vec2, b: Vec2, c: Vec2, d: Vec2) -> bool {
    (turn(a, b, c) > 0.0) != (turn(a, b, d) > 0.0) && (turn(c, d, a) > 0.0) != (turn(c, d, b) > 0.0)
}

/// Whether a closed line stays clear of itself.
pub(super) fn simple(line: &[Vec2]) -> bool {
    let n = line.len();
    !(0..n).into_par_iter().any(|i| {
        let (a, b) = (line[i], line[(i + 1) % n]);
        let (lo, hi) = (a.min(b), a.max(b));
        (i + 2..n).filter(|j| (j + 1) % n != i).any(|j| {
            let (c, d) = (line[j], line[(j + 1) % n]);
            c.max(d).cmpge(lo).all() && c.min(d).cmple(hi).all() && cross(a, b, c, d)
        })
    })
}

impl Sheet {
    /// The sheet across `line`, places on a plane and heights over it.
    /// None when the line crosses itself there.
    pub fn across(line: &[Vec3]) -> Option<Sheet> {
        let n = line.len();
        let points: Vec<Vec2> = line.iter().map(|p| p.truncate()).collect();
        if n < 3 || !simple(&points) {
            return None;
        }
        let area: f32 = (0..n)
            .map(|i| points[i].perp_dot(points[(i + 1) % n]))
            .sum();
        let order: Vec<usize> = if area > 0.0 {
            (0..n).collect()
        } else {
            (0..n).rev().collect()
        };
        let polygon = order
            .iter()
            .map(|&i| KVec2::new(f64::from(points[i].x), f64::from(points[i].y)))
            .collect();
        let filled = manifold_rust::polygon::triangulate(&vec![polygon], -1.0, false);
        if filled.len() + 2 != n {
            return None;
        }
        let tris = filled
            .iter()
            .map(|t| [t.x, t.y, t.z].map(|i| order[i as usize] as u32))
            .collect();
        let mut sheet = Sheet {
            points,
            z: line.iter().map(|p| p.z).collect(),
            tris,
            rim: n,
            ..Sheet::default()
        };
        sheet.fill_out();
        sheet.settle();
        sheet.index();
        Some(sheet)
    }

    fn is_rim(&self, a: u32, b: u32) -> bool {
        let (a, b) = (a.min(b) as usize, a.max(b) as usize);
        b < self.rim && (b - a == 1 || (a == 0 && b + 1 == self.rim))
    }

    /// Puts points inside, spread evenly enough to bend smoothly.
    fn fill_out(&mut self) {
        let (mut lo, mut hi) = (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN));
        for p in &self.points {
            lo = lo.min(*p);
            hi = hi.max(*p);
        }
        let most = (hi - lo).max_element() / 26.0;
        for _ in 0..14 {
            self.flip();
            let mut mids: HashMap<(u32, u32), u32> = HashMap::new();
            for t in &self.tris.clone() {
                for k in 0..3 {
                    let (a, b) = (t[k].min(t[(k + 1) % 3]), t[k].max(t[(k + 1) % 3]));
                    let [p, q] = [a, b].map(|i| self.points[i as usize]);
                    if !self.is_rim(a, b)
                        && p.distance(q) > most * 1.5
                        && !mids.contains_key(&(a, b))
                    {
                        mids.insert((a, b), self.points.len() as u32);
                        self.points.push((p + q) * 0.5);
                        let z = (self.z[a as usize] + self.z[b as usize]) * 0.5;
                        self.z.push(z);
                    }
                }
            }
            if mids.is_empty() {
                break;
            }
            self.tris = super::split_edges(&self.tris, &mids);
        }
        self.flip();
    }

    /// Turns edges inside so faces are as even as they can be.
    fn flip(&mut self) {
        for _ in 0..24 {
            let mut over: HashMap<(u32, u32), (u32, u32)> =
                HashMap::with_capacity(self.tris.len() * 2);
            for (f, t) in self.tris.iter().enumerate() {
                for k in 0..3 {
                    let (a, b) = (t[k], t[(k + 1) % 3]);
                    over.entry((a.min(b), a.max(b)))
                        .and_modify(|e| e.1 = f as u32)
                        .or_insert((f as u32, u32::MAX));
                }
            }
            let mut touched = vec![false; self.tris.len()];
            let mut turned = 0;
            let mut edges: Vec<_> = over.into_iter().collect();
            edges.sort_unstable();
            for ((a, b), (f, g)) in edges {
                if g == u32::MAX || touched[f as usize] || touched[g as usize] {
                    continue;
                }
                let other = |t: [u32; 3]| t.into_iter().find(|&v| v != a && v != b);
                let (Some(c), Some(d)) =
                    (other(self.tris[f as usize]), other(self.tris[g as usize]))
                else {
                    continue;
                };
                let [pa, pb, pc, pd] = [a, b, c, d].map(|i| self.points[i as usize]);
                // Only where the four corners bulge, and only for better.
                let (s, t) = (turn(pc, pd, pa), turn(pc, pd, pb));
                if s * t >= 0.0 || s.abs().min(t.abs()) < 1e-9 {
                    continue;
                }
                let angle = |p: Vec2, q: Vec2, r: Vec2| (p - q).angle_to(r - q).abs();
                if angle(pa, pc, pb) + angle(pa, pd, pb) <= std::f32::consts::PI + 1e-3 {
                    continue;
                }
                let make = |x: u32, y: u32, z: u32| {
                    let [p, q, r] = [x, y, z].map(|i| self.points[i as usize]);
                    if turn(p, q, r) > 0.0 {
                        [x, y, z]
                    } else {
                        [x, z, y]
                    }
                };
                let (one, two) = (make(c, d, a), make(c, d, b));
                self.tris[f as usize] = one;
                self.tris[g as usize] = two;
                (touched[f as usize], touched[g as usize]) = (true, true);
                turned += 1;
            }
            if turned == 0 {
                break;
            }
        }
    }

    /// Lets the inside hang evenly from the rim.
    fn settle(&mut self) {
        let mut near: Vec<Vec<u32>> = vec![Vec::new(); self.points.len()];
        for t in &self.tris {
            for k in 0..3 {
                near[t[k] as usize].push(t[(k + 1) % 3]);
            }
        }
        // Nearer points pull harder, so a crowded rim does not.
        let pull: Vec<Vec<(u32, f32)>> = near
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let w = |j: u32| 1.0 / self.points[i].distance(self.points[j as usize]).max(1e-5);
                let sum: f32 = n.iter().map(|&j| w(j)).sum();
                n.iter().map(|&j| (j, w(j) / sum)).collect()
            })
            .collect();
        for _ in 0..500 {
            let mut most = 0.0f32;
            for i in self.rim..self.points.len() {
                let z: f32 = pull[i].iter().map(|&(j, w)| self.z[j as usize] * w).sum();
                let step = (z - self.z[i]) * 1.6;
                self.z[i] += step;
                most = most.max(step.abs());
            }
            if most < 1e-4 {
                break;
            }
        }
    }

    fn index(&mut self) {
        let (mut lo, mut hi) = (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN));
        for p in &self.points {
            lo = lo.min(*p);
            hi = hi.max(*p);
        }
        (self.lo, self.hi) = (lo, hi);
        self.cells = vec![Vec::new(); CELLS * CELLS];
        for (f, t) in self.tris.iter().enumerate() {
            let q = t.map(|i| self.cell(self.points[i as usize]));
            let (x0, x1) = (
                q.iter().map(|c| c.0).min().unwrap_or(0),
                q.iter().map(|c| c.0).max().unwrap_or(0),
            );
            let (y0, y1) = (
                q.iter().map(|c| c.1).min().unwrap_or(0),
                q.iter().map(|c| c.1).max().unwrap_or(0),
            );
            for y in y0..=y1 {
                for x in x0..=x1 {
                    self.cells[y * CELLS + x].push(f as u32);
                }
            }
        }
    }

    fn cell(&self, p: Vec2) -> (usize, usize) {
        let t = (p - self.lo) / (self.hi - self.lo).max(Vec2::splat(1e-6)) * CELLS as f32;
        (
            (t.x.max(0.0) as usize).min(CELLS - 1),
            (t.y.max(0.0) as usize).min(CELLS - 1),
        )
    }

    /// How high the sheet is at `p`, if it goes there.
    pub fn on(&self, p: Vec2) -> Option<f32> {
        if p.cmpge(self.lo).all() && p.cmple(self.hi).all() {
            let (x, y) = self.cell(p);
            for &f in &self.cells[y * CELLS + x] {
                let [a, b, c] = self.tris[f as usize].map(|i| self.points[i as usize]);
                let (u, v, w) = (turn(b, c, p), turn(c, a, p), turn(a, b, p));
                if u >= 0.0 && v >= 0.0 && w >= 0.0 {
                    let sum = (u + v + w).max(1e-12);
                    let [za, zb, zc] = self.tris[f as usize].map(|i| self.z[i as usize]);
                    return Some((za * u + zb * v + zc * w) / sum);
                }
            }
        }
        None
    }

    /// How high the sheet is at `p`, or beside it, how high its nearest
    /// edge is.
    pub fn at(&self, p: Vec2) -> f32 {
        if let Some(z) = self.on(p) {
            return z;
        }
        let n = self.rim;
        (0..n)
            .map(|i| {
                let j = (i + 1) % n;
                let (a, b) = (self.points[i], self.points[j]);
                let ab = b - a;
                let t = ((p - a).dot(ab) / ab.length_squared().max(1e-12)).clamp(0.0, 1.0);
                let z = self.z[i] + (self.z[j] - self.z[i]) * t;
                ((a + ab * t).distance_squared(p), z)
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map_or(0.0, |x| x.1)
    }

    /// The same sheet over the plane's other side: `over` moves places on
    /// the one to places on the other.
    pub fn turn_over(&mut self, over: impl Fn(Vec2) -> Vec2) {
        for p in &mut self.points {
            *p = over(*p);
        }
        for z in &mut self.z {
            *z = -*z;
        }
        for t in &mut self.tris {
            t.swap(1, 2);
        }
        self.index();
    }

    /// Whether it bends at all.
    pub fn flat(&self) -> bool {
        self.z.iter().all(|z| z.abs() < 1e-3)
    }
}
