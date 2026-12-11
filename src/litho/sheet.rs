//! The mesher every lithophane shape and fixture is built with: a region of
//! a surface, given a thickness and closed into one solid.
//!
//! The surface is sampled on a grid of corners, u across and v up. Each
//! corner knows how far it is from the region's edge (below 0 inside) and
//! how deep behind the surface the front and back faces lie there. Cells
//! wholly inside give both faces their triangles. Cells the edge passes
//! through are cut along it, triangle by triangle, and a wall closes the gap
//! between the faces there. Where a face is plain, the same depth across a
//! run of cells on a surface that is straight up and down, the run is drawn
//! as one strip, with corners only where its neighbours need them, so no
//! corner ever sits in the middle of another triangle's edge.

use crate::mesh::Mesh;
use rayon::prelude::*;
use std::collections::HashMap;

/// Where the corners of a sheet are.
#[derive(Clone, Debug)]
pub(super) struct Grid {
    /// u of each column and v of each row, rising.
    pub us: Vec<f32>,
    pub vs: Vec<f32>,
    /// Round a tube: the column after the last is the first again, this
    /// much further on.
    pub period: Option<f32>,
    /// The first and the last row are each a single point: a pole.
    pub poles: [bool; 2],
    /// Lines of constant u are straight at any depth, so plain cells may
    /// be drawn as long strips.
    pub straight: bool,
}

impl Grid {
    /// Evenly spaced values from `lo` to `hi`, both included, about `step`
    /// apart; at least two.
    pub fn even(lo: f32, hi: f32, step: f32) -> Vec<f32> {
        let spans = (((hi - lo) / step).round() as usize).max(1);
        (0..=spans)
            .map(|j| lo + (hi - lo) * j as f32 / spans as f32)
            .collect()
    }

    /// `n` evenly spaced values round a loop `period` long, from 0.
    pub fn around(period: f32, step: f32) -> Vec<f32> {
        let n = ((period / step).round() as usize).max(12);
        (0..n).map(|j| period * j as f32 / n as f32).collect()
    }

    pub fn nu(&self) -> usize {
        self.us.len()
    }

    pub fn nv(&self) -> usize {
        self.vs.len()
    }

    /// u of column `i`, counting on past the last column round a tube.
    pub fn u(&self, i: usize) -> f32 {
        let n = self.us.len();
        if i < n {
            self.us[i]
        } else {
            self.us[i - n] + self.period.unwrap_or(0.0)
        }
    }

    /// `f` at every corner, row by row.
    pub fn map<T: Send>(&self, f: impl Fn(f32, f32) -> T + Sync) -> Vec<T> {
        let nu = self.us.len();
        (0..nu * self.vs.len())
            .into_par_iter()
            .map(|c| f(self.us[c % nu], self.vs[c / nu]))
            .collect()
    }
}

/// Cells by what they hold.
const OUT: u8 = 0;
const EDGE: u8 = 1;
const FULL: u8 = 2;
const PLAIN: u8 = 3;

/// A corner by column and row; the column may run one past the last round
/// a tube.
type At = (usize, usize);

/// A point of a cut cell: a corner, or where the edge crosses between two.
#[derive(Clone, Copy)]
enum Point {
    Corner(At),
    Cross(At, At),
}

/// The solid for a sheet. `samples` holds, for each corner row by row, the
/// signed distance to the region's edge and the depths of the front and
/// back behind the surface; the back must be deeper. `place` puts a point
/// `t` deep at (u, v) in space. The front faces away from the depth.
pub(super) fn mesh(
    grid: &Grid,
    samples: &[[f32; 3]],
    place: impl Fn(f32, f32, f32) -> [f32; 3],
) -> Mesh {
    let (nu, nv) = (grid.nu(), grid.nv());
    if nu < 2 || nv < 2 || samples.len() != nu * nv {
        return Mesh::empty();
    }
    let mut b = Build {
        grid,
        s: samples,
        place,
        nu,
        nv,
        wrap: grid.period.is_some(),
        mesh: Mesh::empty(),
        ids: [vec![u32::MAX; nu * nv], vec![u32::MAX; nu * nv]],
        cross: HashMap::new(),
    };
    let cu = if b.wrap { nu } else { nu - 1 };
    let cv = nv - 1;
    // What each cell holds, for the front and the back.
    let mut kinds = [vec![OUT; cu * cv], vec![OUT; cu * cv]];
    for k in 0..cv {
        for i in 0..cu {
            let c = b.cell(i, k);
            let inside = c.iter().filter(|&&(i, k)| b.inside(i, k)).count();
            let cell = k * cu + i;
            if inside == 0 {
                continue;
            }
            if inside < 4 {
                kinds[0][cell] = EDGE;
                kinds[1][cell] = EDGE;
                continue;
            }
            let near_pole = b.pole(k) || b.pole(k + 1);
            for (layer, layer_kinds) in kinds.iter_mut().enumerate() {
                let d0 = b.depth(layer, c[0]);
                let flat = grid.straight
                    && !near_pole
                    && c.iter().all(|&(i, k)| b.depth(layer, (i, k)) == d0);
                layer_kinds[cell] = if flat { PLAIN } else { FULL };
            }
        }
    }
    // Corners the faces need: every corner of a cell drawn in full, and the
    // ends of every strip.
    let mut need = [vec![false; nu * nv], vec![false; nu * nv]];
    for layer in 0..2 {
        for k in 0..cv {
            for i in 0..cu {
                let kind = kinds[layer][k * cu + i];
                if kind == EDGE || kind == FULL {
                    for (ci, ck) in b.cell(i, k) {
                        need[layer][b.index(ci, ck)] = true;
                    }
                }
            }
        }
        for i in 0..cu {
            for (a, z) in runs(cv, |k| kinds[layer][k * cu + i] == PLAIN) {
                for (ci, ck) in [(i, a), (i + 1, a), (i, z), (i + 1, z)] {
                    need[layer][b.index(ci, ck)] = true;
                }
            }
        }
    }
    for k in 0..cv {
        for i in 0..cu {
            let cell = k * cu + i;
            if kinds[0][cell] == EDGE {
                b.cut_cell(i, k);
                continue;
            }
            for (layer, layer_kinds) in kinds.iter().enumerate() {
                if layer_kinds[cell] == FULL {
                    b.full_cell(layer, i, k);
                }
            }
        }
    }
    for layer in 0..2 {
        for i in 0..cu {
            for (a, z) in runs(cv, |k| kinds[layer][k * cu + i] == PLAIN) {
                let left: Vec<At> = (a..=z)
                    .filter(|&k| need[layer][b.index(i, k)])
                    .map(|k| (i, k))
                    .collect();
                let right: Vec<At> = (a..=z)
                    .filter(|&k| need[layer][b.index(i + 1, k)])
                    .map(|k| (i + 1, k))
                    .collect();
                b.strip(layer, &left, &right);
            }
        }
    }
    let flip = b.faces_back();
    let mut mesh = b.mesh;
    if flip {
        mesh.flip_winding();
    }
    mesh
}

/// Runs of cells `0..n` for which `plain` holds, as (first corner row, last
/// corner row).
fn runs(n: usize, plain: impl Fn(usize) -> bool) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut k = 0;
    while k < n {
        if !plain(k) {
            k += 1;
            continue;
        }
        let start = k;
        while k < n && plain(k) {
            k += 1;
        }
        out.push((start, k));
    }
    out
}

struct Build<'a, P> {
    grid: &'a Grid,
    s: &'a [[f32; 3]],
    place: P,
    nu: usize,
    nv: usize,
    wrap: bool,
    mesh: Mesh,
    /// The front's and back's vertex at each corner, once made.
    ids: [Vec<u32>; 2],
    /// The front's and back's vertex where the edge crosses between two
    /// corners, by the corners' indices.
    cross: HashMap<(usize, usize), [u32; 2]>,
}

impl<P: Fn(f32, f32, f32) -> [f32; 3]> Build<'_, P> {
    fn index(&self, i: usize, k: usize) -> usize {
        k * self.nu + i % self.nu
    }

    /// The cell's corners counterclockwise, seen with u right and v up.
    fn cell(&self, i: usize, k: usize) -> [At; 4] {
        [(i, k), (i + 1, k), (i + 1, k + 1), (i, k + 1)]
    }

    fn pole(&self, k: usize) -> bool {
        (k == 0 && self.grid.poles[0]) || (k + 1 == self.nv && self.grid.poles[1])
    }

    /// Corners on the grid's own edge count as outside, so the region
    /// always closes inside the grid.
    fn border(&self, i: usize, k: usize) -> bool {
        let side = !self.wrap && (i == 0 || i + 1 >= self.nu);
        let end = (k == 0 || k + 1 == self.nv) && !self.pole(k);
        side || end
    }

    fn sdf(&self, (i, k): At) -> f32 {
        let s = self.s[self.index(i, k)][0];
        if self.border(i, k) { s.max(1e-3) } else { s }
    }

    fn inside(&self, i: usize, k: usize) -> bool {
        self.sdf((i, k)) < 0.0
    }

    fn depth(&self, layer: usize, (i, k): At) -> f32 {
        self.s[self.index(i, k)][1 + layer]
    }

    fn corner(&mut self, layer: usize, (i, k): At) -> u32 {
        let slot = if self.pole(k) {
            k * self.nu
        } else {
            self.index(i, k)
        };
        if self.ids[layer][slot] == u32::MAX {
            let p = (self.place)(
                self.grid.us[i % self.nu],
                self.grid.vs[k],
                self.depth(layer, (i, k)),
            );
            self.ids[layer][slot] = self.mesh.vertices.len() as u32;
            self.mesh.vertices.push(p);
        }
        self.ids[layer][slot]
    }

    /// The front's and back's vertex where the edge crosses from corner `a`
    /// to corner `b`.
    fn crossing(&mut self, a: At, b: At) -> [u32; 2] {
        let (ka, kb) = (self.index(a.0, a.1), self.index(b.0, b.1));
        let (a, b, key) = if ka <= kb {
            (a, b, (ka, kb))
        } else {
            (b, a, (kb, ka))
        };
        if let Some(&ids) = self.cross.get(&key) {
            return ids;
        }
        let (sa, sb) = (self.sdf(a), self.sdf(b));
        let t = (sa / (sa - sb)).clamp(0.001, 0.999);
        let lerp = |x: f32, y: f32| x + (y - x) * t;
        let u = lerp(self.grid.u(a.0), self.grid.u(b.0));
        let v = lerp(self.grid.vs[a.1], self.grid.vs[b.1]);
        let mut ids = [0; 2];
        for (layer, id) in ids.iter_mut().enumerate() {
            let depth = lerp(self.depth(layer, a), self.depth(layer, b));
            *id = self.mesh.vertices.len() as u32;
            self.mesh.vertices.push((self.place)(u, v, depth));
        }
        self.cross.insert(key, ids);
        ids
    }

    fn point(&mut self, p: Point) -> [u32; 2] {
        match p {
            Point::Corner(at) => [self.corner(0, at), self.corner(1, at)],
            Point::Cross(a, b) => self.crossing(a, b),
        }
    }

    /// A triangle of the front, counterclockwise in u and v, or of the back,
    /// which is wound the other way. Triangles squeezed to a line at a pole
    /// are left out.
    fn triangle(&mut self, layer: usize, [a, b, c]: [u32; 3]) {
        if a == b || b == c || a == c {
            return;
        }
        let tri = if layer == 0 { [a, b, c] } else { [a, c, b] };
        self.mesh.indices.extend_from_slice(&tri);
    }

    /// A cell wholly inside, split along the diagonal whose ends are closer
    /// in depth, so ridges stay ridges.
    fn full_cell(&mut self, layer: usize, i: usize, k: usize) {
        let c = self.cell(i, k);
        let d = c.map(|at| self.depth(layer, at));
        let ids = c.map(|at| self.corner(layer, at));
        if (d[0] - d[2]).abs() <= (d[1] - d[3]).abs() {
            self.triangle(layer, [ids[0], ids[1], ids[2]]);
            self.triangle(layer, [ids[0], ids[2], ids[3]]);
        } else {
            self.triangle(layer, [ids[0], ids[1], ids[3]]);
            self.triangle(layer, [ids[1], ids[2], ids[3]]);
        }
    }

    /// A cell the edge passes through: each of its two triangles is cut to
    /// the part inside, and a wall joins the front and back along the cut.
    fn cut_cell(&mut self, i: usize, k: usize) {
        let c = self.cell(i, k);
        let s = c.map(|at| self.sdf(at));
        // Split along the diagonal that is more inside, which keeps thin
        // necks joined.
        let halves = if s[0] + s[2] <= s[1] + s[3] {
            [[c[0], c[1], c[2]], [c[0], c[2], c[3]]]
        } else {
            [[c[0], c[1], c[3]], [c[1], c[2], c[3]]]
        };
        for tri in halves {
            let mut poly: Vec<Point> = Vec::with_capacity(4);
            let (mut leave, mut enter) = (None, None);
            for e in 0..3 {
                let (p, q) = (tri[e], tri[(e + 1) % 3]);
                let p_in = self.inside(p.0, p.1);
                if p_in {
                    poly.push(Point::Corner(p));
                }
                if p_in != self.inside(q.0, q.1) {
                    let x = Point::Cross(p, q);
                    poly.push(x);
                    if p_in {
                        leave = Some(x);
                    } else {
                        enter = Some(x);
                    }
                }
            }
            if poly.len() < 3 {
                continue;
            }
            let ids: Vec<[u32; 2]> = poly.iter().map(|&p| self.point(p)).collect();
            for j in 1..ids.len() - 1 {
                let [p, q, r] = [ids[0], ids[j], ids[j + 1]];
                self.triangle(0, [p[0], q[0], r[0]]);
                self.triangle(1, [p[1], q[1], r[1]]);
            }
            if let (Some(leave), Some(enter)) = (leave, enter) {
                // The cut runs from `leave` to `enter` with the inside on
                // its left; the wall faces the other way.
                let [f_out, b_out] = self.point(leave);
                let [f_in, b_in] = self.point(enter);
                self.mesh
                    .indices
                    .extend_from_slice(&[f_in, f_out, b_out, f_in, b_out, b_in]);
            }
        }
    }

    /// A run of plain cells between two columns of corners, joined by a
    /// zigzag that meets every corner either side needs.
    fn strip(&mut self, layer: usize, left: &[At], right: &[At]) {
        let (mut x, mut y) = (0, 0);
        while x + 1 < left.len() || y + 1 < right.len() {
            let up_left = if x + 1 >= left.len() {
                false
            } else if y + 1 >= right.len() {
                true
            } else {
                left[x + 1].1 <= right[y + 1].1
            };
            let (l, r) = (self.corner(layer, left[x]), self.corner(layer, right[y]));
            if up_left {
                let next = self.corner(layer, left[x + 1]);
                self.triangle(layer, [l, r, next]);
                x += 1;
            } else {
                let next = self.corner(layer, right[y + 1]);
                self.triangle(layer, [l, r, next]);
                y += 1;
            }
        }
    }

    /// Whether the front as wound faces toward the depth instead of away
    /// from it, judged in the middle of the grid.
    fn faces_back(&self) -> bool {
        let (i, k) = (self.nu / 2, self.nv / 2);
        let (u, v) = (self.grid.u(i), self.grid.vs[k]);
        let du = self.grid.u(i + 1) - u;
        let dv = if k + 1 < self.nv {
            self.grid.vs[k + 1] - self.grid.vs[k]
        } else {
            self.grid.vs[k] - self.grid.vs[k - 1]
        };
        let p = (self.place)(u, v, 0.0);
        let sub = |a: [f32; 3]| [a[0] - p[0], a[1] - p[1], a[2] - p[2]];
        let a = sub((self.place)(u + du, v, 0.0));
        let b = sub((self.place)(u, v + dv, 0.0));
        let t = sub((self.place)(u, v, 1.0));
        let n = [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ];
        n[0] * t[0] + n[1] * t[1] + n[2] * t[2] > 0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::{PI, TAU};

    fn check(m: &Mesh, what: &str) {
        assert!(m.triangle_count() > 0, "{what}: empty");
        let health = m.health();
        assert!(health.closed(), "{what}: {health:?}");
        assert_eq!(health.flipped, 0, "{what}: {health:?}");
        assert!(m.signed_volume_mm3() > 0.0, "{what}: inside out");
    }

    fn flat(u: f32, v: f32, t: f32) -> [f32; 3] {
        [u, t, v]
    }

    #[test]
    fn a_rectangle_closes_with_plain_faces_as_strips() {
        let grid = Grid {
            us: Grid::even(-1.0, 41.0, 0.5),
            vs: Grid::even(-1.0, 31.0, 0.5),
            period: None,
            poles: [false; 2],
            straight: true,
        };
        // 40 × 30 mm, 2 mm thick, with a relief in a square in the middle.
        let samples = grid.map(|u, v| {
            let sdf = (-u).max(u - 40.0).max(-v).max(v - 30.0);
            let bump = (10.0..20.0).contains(&u) && (10.0..20.0).contains(&v);
            [sdf, 0.0, if bump { 2.0 + (u * 0.7).sin() } else { 2.0 }]
        });
        let m = mesh(&grid, &samples, flat);
        check(&m, "rectangle");
        let (lo, hi) = m.bounds().unwrap();
        assert!((hi[0] - lo[0] - 40.0).abs() < 0.01 && (hi[2] - lo[2] - 30.0).abs() < 0.01);
        assert!((m.signed_volume_mm3() - 40.0 * 30.0 * 2.0).abs() < 0.01 * 2400.0);
        // The plain faces are strips, not two triangles a cell each.
        let cells = (grid.nu() - 1) * (grid.nv() - 1);
        assert!(m.triangle_count() < cells, "{}", m.triangle_count());
    }

    #[test]
    fn curved_edges_and_holes_close() {
        let grid = Grid {
            us: Grid::even(-30.0, 30.0, 0.4),
            vs: Grid::even(-30.0, 30.0, 0.4),
            period: None,
            poles: [false; 2],
            straight: true,
        };
        // A disc with a hole, thick at the rim and thin inside, and a thin
        // neck between two holes.
        let samples = grid.map(|u, v| {
            let r = u.hypot(v);
            let disc = r - 25.0;
            let hole = 5.0 - u.hypot(v - 10.0);
            let other = 4.0 - u.hypot(v + 10.0);
            let sdf = disc.max(hole).max(other);
            [
                sdf,
                0.0,
                1.0 + 0.5 * (u * 0.3).cos().abs() * (v * 0.2).sin().abs(),
            ]
        });
        let m = mesh(&grid, &samples, flat);
        check(&m, "disc");
        let area = PI * 625.0 - PI * 25.0 - PI * 16.0;
        let volume = m.signed_volume_mm3();
        assert!(volume > 0.99 * area && volume < 1.5 * area, "{volume}");
    }

    #[test]
    fn a_band_round_a_tube_closes_across_the_seam() {
        let r = 20.0f32;
        let period = TAU * r;
        let grid = Grid {
            us: Grid::around(period, 0.5),
            vs: Grid::even(-1.0, 31.0, 0.5),
            period: Some(period),
            poles: [false; 2],
            straight: true,
        };
        let samples = grid.map(|u, v| {
            let band = (-v).max(v - 30.0);
            // An arched notch cut into the bottom across the seam.
            let du = u.min(period - u);
            let notch = (du - 3.0).max(v - 4.0).min(du.hypot(v - 4.0) - 3.0);
            [band.max(-notch), 0.0, 2.0]
        });
        let place = |u: f32, v: f32, t: f32| {
            let a = u / r;
            [(r - t) * a.cos(), (r - t) * a.sin(), v]
        };
        let m = mesh(&grid, &samples, place);
        check(&m, "tube");
        let ring = PI * (r * r - 18.0 * 18.0) * 30.0;
        assert!((m.signed_volume_mm3() - ring).abs() < 0.03 * ring);
    }

    #[test]
    fn a_ball_closes_at_its_pole() {
        let r = 15.0f32;
        let period = TAU * r;
        let grid = Grid {
            us: Grid::around(period, 0.6),
            vs: Grid::even(-8.0, r * PI * 0.5, 0.6),
            period: Some(period),
            poles: [false, true],
            straight: false,
        };
        let samples = grid.map(|_, v| [-5.0 - v, 0.0, 1.5]);
        let place = |u: f32, v: f32, t: f32| {
            let (lon, lat) = (u / r, v / r);
            let k = r - t;
            [
                k * lat.cos() * lon.cos(),
                k * lat.cos() * lon.sin(),
                k * lat.sin(),
            ]
        };
        let m = mesh(&grid, &samples, place);
        check(&m, "dome");
    }
}
