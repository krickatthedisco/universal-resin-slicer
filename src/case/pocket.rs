//! The pockets as one smooth solid, to be cut from the block.
//!
//! The rest of the case tool sees the pockets as a height map, which can only
//! step down at a wall, a cell at a time. Here the heights become distances
//! to the pockets' surface in a 3D grid, so a wall may stand anywhere
//! between two cells. Each level of the grid is then smoothed. Smoothing
//! draws a pocket's outline in where it is narrow, so wherever it came
//! nearer a mini than the clearance allows, the outline is pushed out again,
//! by an amount that is itself smooth.

use super::{Mesh, dt_1d, round_filter};
use rayon::prelude::*;

/// More points than this, and the grid is made coarser.
const MOST_POINTS: usize = 14_000_000;
/// Points round the block, so the pockets' solid closes outside it.
const PAD: usize = 3;
/// How far above the block the pockets' solid reaches.
const LEVELS_ABOVE: usize = 2;
/// How often the walls are smoothed and pushed out again, at most.
const PASSES: usize = 12;

pub(super) struct Shape<'a> {
    /// The block's height at each point of its plan.
    pub heights: &'a [f32],
    /// The most each of those may be, infinite away from the minis.
    pub limits: &'a [f32],
    pub nx: usize,
    pub ny: usize,
    pub dx: f32,
    pub dy: f32,
    pub top: f32,
    /// No pocket goes below this.
    pub floor: f32,
    /// How far the walls are smoothed.
    pub smooth_mm: f32,
    /// The chamfer round the openings.
    pub rim_mm: f32,
    /// No rim is thinned to less than this.
    pub thinnest_mm: f32,
}

/// Distances to the pockets' surface: above 0 in TPU, below 0 in a pocket.
pub(super) struct Field {
    d: Vec<f32>,
    nx: usize,
    ny: usize,
    nz: usize,
    /// Cells of the plan to a cell of this grid.
    step: usize,
    dx: f32,
    dy: f32,
    dz: f32,
    /// The height of the lowest level.
    base: f32,
    top_level: usize,
}

impl Shape<'_> {
    pub fn field(&self) -> Field {
        let mut step = 1usize;
        let (nx, ny, nz, dz) = loop {
            let nx = (self.nx - 1).div_ceil(step) + 1 + 2 * PAD;
            let ny = (self.ny - 1).div_ceil(step) + 1 + 2 * PAD;
            let tall = (self.top - self.floor).max(0.5);
            let want = (1.5 * self.dx * step as f32).max(0.25);
            let levels = (tall / want).ceil().max(2.0) as usize;
            let nz = levels + 1 + 2 + LEVELS_ABOVE;
            if nx * ny * nz <= MOST_POINTS {
                break (nx, ny, nz, tall / levels as f32);
            }
            step += 1;
        };
        let mut f = Field {
            d: Vec::new(),
            nx,
            ny,
            nz,
            step,
            dx: self.dx * step as f32,
            dy: self.dy * step as f32,
            dz,
            base: self.floor - 2.0 * dz,
            top_level: nz - 1 - LEVELS_ABOVE,
        };
        let cell = f.dx.max(f.dy);
        let blur = (0.5 * self.smooth_mm).max(cell);
        // Distances further off than this change nothing.
        let band = (3.0 * blur).max(4.0 * cell).max(self.rim_mm + 2.0 * cell);

        // A solid top stays solid on the levels above the block.
        let top = self.top - 1e-3;
        let raw = f.distances(self, self.heights, band, |h| {
            if h >= top { f32::INFINITY } else { h }
        });
        let need = f.distances(self, self.limits, band, |h| h);
        f.d = self.smoothed(&f, &raw, &need, blur, cell);
        f
    }

    /// Every level of `raw` smoothed, and still at least as roomy as `need`.
    fn smoothed(&self, f: &Field, raw: &[f32], need: &[f32], blur: f32, cell: f32) -> Vec<f32> {
        let area = f.nx * f.ny;
        let band = raw.iter().copied().fold(0.0f32, f32::max);
        // The minis' limits already hold a cell to spare.
        let spare = 0.25 * self.dx.min(self.dy);
        let wide = Blur::new(blur / cell);
        let fine = Blur::new(1.0);
        let mut out = vec![0.0f32; raw.len()];
        out.par_chunks_mut(area).enumerate().for_each(|(k, out)| {
            let level = &raw[k * area..(k + 1) * area];
            let need = &need[k * area..(k + 1) * area];
            if level.iter().all(|&d| d >= band) {
                out.fill(band);
                return;
            }
            // Where the surface lies flat it is a floor, whose shape has a
            // smoothing of its own.
            let below = &raw[k.saturating_sub(1) * area..][..area];
            let above = &raw[(k + 1).min(f.nz - 1) * area..][..area];
            let rise = (if k == 0 || k + 1 == f.nz { 1.0 } else { 2.0 }) * f.dz;
            let mut wall: Vec<f32> = below
                .iter()
                .zip(above)
                .map(|(b, a)| {
                    let t = (((b - a) / rise - 0.35) / 0.4).clamp(0.0, 1.0);
                    1.0 - t * t * (3.0 - 2.0 * t)
                })
                .collect();
            fine.run(&mut wall, f.nx, f.ny);

            let mut from = level.to_vec();
            let mut rough = Vec::new();
            for pass in 0..PASSES {
                out.copy_from_slice(&from);
                wide.run(out, f.nx, f.ny);
                rough.clear();
                rough.extend_from_slice(&from);
                fine.run(&mut rough, f.nx, f.ny);
                for ((o, r), w) in out.iter_mut().zip(&rough).zip(&wall) {
                    *o = r + (*o - r) * w;
                }
                if pass + 1 == PASSES {
                    break;
                }
                let mut most = 0.0f32;
                let short: Vec<f32> = out
                    .iter()
                    .zip(need)
                    .map(|(o, n)| {
                        let s = if *n <= 0.0 {
                            (o - n - spare).max(0.0)
                        } else {
                            0.0
                        };
                        most = most.max(s);
                        s
                    })
                    .collect();
                if most < 0.1 * cell {
                    break;
                }
                // Spread wide, so that the push leaves no crease of its own.
                let reach = (blur / cell).round().max(1.0) as usize;
                let mut push = round_filter(&short, f.nx, f.ny, reach, 0.0, true);
                wide.run(&mut push, f.nx, f.ny);
                for (d, p) in from.iter_mut().zip(&push) {
                    *d -= p;
                }
            }
        });
        // Each level was smoothed by itself: blend it with those above and
        // below, or a sloping wall shows rings.
        for _ in 0..2 {
            let mut under = out[..area].to_vec();
            for k in 1..f.nz - 1 {
                let (low, high) = out.split_at_mut((k + 1) * area);
                let level = &mut low[k * area..];
                level
                    .par_iter_mut()
                    .zip(&mut under)
                    .zip(&high[..area])
                    .for_each(|((d, u), a)| {
                        let was = *d;
                        *d = 0.25 * (*u + *a) + 0.5 * was;
                        *u = was;
                    });
            }
        }
        out.par_iter_mut().zip(need).for_each(|(o, n)| {
            if *n <= 0.0 {
                *o = o.min(n + spare);
            }
        });
        // Nothing may hang over a pocket: a level is as open as the one below.
        for k in 1..f.nz {
            let (low, high) = out.split_at_mut(k * area);
            let low = &low[(k - 1) * area..];
            for (h, l) in high[..area].iter_mut().zip(low) {
                *h = h.min(*l);
            }
        }
        self.cut_rims(f, &mut out);
        for (k, level) in out.chunks_mut(area).enumerate() {
            let under = self.floor - f.height(k);
            for (i, d) in level.iter_mut().enumerate() {
                let (x, y) = (i % f.nx, i / f.nx);
                *d = d.max(under);
                let edge = x == 0 || y == 0 || x + 1 == f.nx || y + 1 == f.ny;
                if edge || k == 0 || k + 1 == f.nz {
                    *d = d.max(cell);
                }
            }
        }
        out
    }

    /// Leans the walls outward at 45 degrees where they reach the top.
    fn cut_rims(&self, f: &Field, out: &mut [f32]) {
        if self.rim_mm <= 1e-3 {
            return;
        }
        let area = f.nx * f.ny;
        let cell = f.dx.max(f.dy);
        let top = true_distance(&out[f.top_level * area..][..area], f.nx, f.ny, cell);
        // Half the width of the TPU round each point, so that a narrow wall
        // between two pockets keeps a flat top.
        let half = 0.5 * self.thinnest_mm;
        let reach = ((self.rim_mm + half) / cell).ceil() as usize + 1;
        let mut room = round_filter(&top, f.nx, f.ny, reach, f32::MAX, true);
        for r in &mut room {
            *r = (*r - half).clamp(0.0, self.rim_mm);
        }
        let most = room.clone();
        Blur::new(1.5).run(&mut room, f.nx, f.ny);
        for (r, m) in room.iter_mut().zip(&most) {
            *r = r.min(*m);
        }
        out.par_chunks_mut(area).enumerate().for_each(|(k, level)| {
            let down = self.top - f.height(k);
            if down >= self.rim_mm {
                return;
            }
            for ((d, t), r) in level.iter_mut().zip(&top).zip(&room) {
                if down < *r {
                    *d = d.min(t - (r - down));
                }
            }
        });
    }
}

impl Field {
    fn height(&self, k: usize) -> f32 {
        self.base + k as f32 * self.dz
    }

    /// The distance from every point to the surface of a height map.
    fn distances(
        &self,
        shape: &Shape,
        heights: &[f32],
        band: f32,
        read: impl Fn(f32) -> f32 + Sync,
    ) -> Vec<f32> {
        let (nx, ny, nz) = (self.nx, self.ny, self.nz);
        // On a coarser grid each point stands for the lowest cell round it.
        let half = (self.step / 2) as isize;
        let plan: Vec<f32> = (0..nx * ny)
            .into_par_iter()
            .map(|i| {
                let at = |v: usize, n: usize, o: isize| {
                    ((v as isize - PAD as isize) * self.step as isize + o).clamp(0, n as isize - 1)
                        as usize
                };
                let mut low = f32::INFINITY;
                for oy in -half..=half {
                    for ox in -half..=half {
                        let (x, y) = (at(i % nx, shape.nx, ox), at(i / nx, shape.ny, oy));
                        low = low.min(read(heights[y * shape.nx + x]));
                    }
                }
                low
            })
            .collect();
        let cell = 0.5 * (self.dx + self.dy);
        let far = (band / cell + 2.0).powi(2);
        let mut out = vec![0.0f32; nx * ny * nz];
        out.par_chunks_mut(nx * ny).enumerate().for_each_init(
            || {
                (
                    Vec::new(),
                    vec![0.0f32; nx.max(ny)],
                    vec![0.0f32; nx.max(ny)],
                )
            },
            |(sq, line, done), (k, out)| {
                let z = self.height(k);
                // To the pocket from the TPU, then the other way. Straight
                // up and down the way is exact.
                for sign in [1.0f32, -1.0] {
                    sq.clear();
                    sq.extend(plan.iter().map(|h| {
                        let d = (sign * (h - z)).max(0.0) / cell;
                        (d * d).min(far)
                    }));
                    for row in sq.chunks_mut(nx) {
                        dt_1d(row, &mut done[..nx]);
                        row.copy_from_slice(&done[..nx]);
                    }
                    for x in 0..nx {
                        for y in 0..ny {
                            line[y] = sq[y * nx + x];
                        }
                        dt_1d(&line[..ny], &mut done[..ny]);
                        for y in 0..ny {
                            sq[y * nx + x] = done[y];
                        }
                    }
                    for (o, s) in out.iter_mut().zip(sq.iter()) {
                        *o += sign * (s.sqrt() * cell).min(band);
                    }
                }
            },
        );
        out
    }

    /// The block's height at each point of its plan, read back.
    pub fn heights(&self, shape: &Shape) -> Vec<f32> {
        let area = self.nx * self.ny;
        let s = 1.0 / self.step as f32;
        (0..shape.nx * shape.ny)
            .into_par_iter()
            .map(|i| {
                let fx = (i % shape.nx) as f32 * s + PAD as f32;
                let fy = (i / shape.nx) as f32 * s + PAD as f32;
                let (x, y) = (
                    (fx as usize).min(self.nx - 2),
                    (fy as usize).min(self.ny - 2),
                );
                let (tx, ty) = (fx - x as f32, fy - y as f32);
                let at = |k: usize| {
                    let p = k * area + y * self.nx + x;
                    let row = |p: usize| self.d[p] + (self.d[p + 1] - self.d[p]) * tx;
                    row(p) + (row(p + self.nx) - row(p)) * ty
                };
                let mut high = at(self.top_level);
                if high >= 0.0 {
                    return shape.top;
                }
                for k in (0..self.top_level).rev() {
                    let low = at(k);
                    if low >= 0.0 {
                        return self.height(k) + self.dz * low / (low - high);
                    }
                    high = low;
                }
                shape.floor
            })
            .collect()
    }

    /// The pockets as a closed solid that reaches out above the block. Each
    /// cell is split into six tetrahedra along its diagonal, so there is
    /// only ever one way to join the points up and no hole can be left.
    pub fn solid(&self) -> Mesh {
        const TETS: [[usize; 4]; 6] = [
            [0, 1, 3, 7],
            [0, 3, 2, 7],
            [0, 2, 6, 7],
            [0, 6, 4, 7],
            [0, 4, 5, 7],
            [0, 5, 1, 7],
        ];
        let (nx, ny) = (self.nx, self.ny);
        let area = nx * ny;
        let mut vertices: Vec<[f32; 3]> = Vec::new();
        let mut indices: Vec<u32> = Vec::new();
        // The points on the edges that start on this level and on the next.
        let mut near = vec![u32::MAX; area * 7];
        let mut next = vec![u32::MAX; area * 7];
        let value = |p: usize| {
            let v = self.d[p];
            if v.abs() < 1e-5 { 1e-5 } else { v }
        };
        for k in 0..self.nz - 1 {
            for y in 0..ny - 1 {
                for x in 0..nx - 1 {
                    let p = k * area + y * nx + x;
                    let corner = |c: usize| p + (c & 1) + (c >> 1 & 1) * nx + (c >> 2) * area;
                    let v: [f32; 8] = std::array::from_fn(|c| value(corner(c)));
                    let inside = v.iter().filter(|d| **d < 0.0).count();
                    if inside == 0 || inside == 8 {
                        continue;
                    }
                    let mut on = |a: usize, b: usize| -> u32 {
                        let (a, b) = (a.min(b), a.max(b));
                        let ids = if a & 4 == 0 { &mut near } else { &mut next };
                        let slot = (corner(a) % area) * 7 + (a ^ b) - 1;
                        if ids[slot] == u32::MAX {
                            let t = (v[a] / (v[a] - v[b])).clamp(0.01, 0.99);
                            let part = |bit: usize| {
                                let (a, b) = ((a >> bit & 1) as f32, (b >> bit & 1) as f32);
                                a + (b - a) * t
                            };
                            ids[slot] = vertices.len() as u32;
                            vertices.push([
                                (x as f32 + part(0) - PAD as f32) * self.dx,
                                (y as f32 + part(1) - PAD as f32) * self.dy,
                                self.height(k) + part(2) * self.dz,
                            ]);
                        }
                        ids[slot]
                    };
                    for tet in TETS {
                        let (mut i, mut o) = ([0usize; 4], [0usize; 4]);
                        let (mut ni, mut no) = (0, 0);
                        // Whether the corners, those inside first, keep the
                        // tetrahedron's own turn.
                        let mut swaps = 0;
                        for c in tet {
                            if v[c] < 0.0 {
                                swaps += no;
                                i[ni] = c;
                                ni += 1;
                            } else {
                                o[no] = c;
                                no += 1;
                            }
                        }
                        let mut put = |a: u32, b: u32, c: u32| {
                            let (b, c) = if swaps % 2 == 0 { (b, c) } else { (c, b) };
                            indices.extend([a, b, c]);
                        };
                        match ni {
                            1 => put(on(i[0], o[0]), on(i[0], o[1]), on(i[0], o[2])),
                            2 => {
                                let (ac, ad) = (on(i[0], o[0]), on(i[0], o[1]));
                                let (bc, bd) = (on(i[1], o[0]), on(i[1], o[1]));
                                put(ac, ad, bd);
                                put(ac, bd, bc);
                            }
                            3 => put(on(i[0], o[0]), on(i[1], o[0]), on(i[2], o[0])),
                            _ => {}
                        }
                    }
                }
            }
            std::mem::swap(&mut near, &mut next);
            next.fill(u32::MAX);
        }
        Mesh { vertices, indices }
    }
}

/// Smoothed distances are not quite distances any more. This measures them
/// afresh from the line where they pass through 0, which stays as it is.
fn true_distance(d: &[f32], nx: usize, ny: usize, cell: f32) -> Vec<f32> {
    let far = f32::MAX;
    let mut u = vec![far; nx * ny];
    // Right by the line, from how fast the old distances change across it.
    for y in 1..ny - 1 {
        for x in 1..nx - 1 {
            let i = y * nx + x;
            let near = [i - 1, i + 1, i - nx, i + nx];
            if near.iter().any(|&n| (d[n] < 0.0) != (d[i] < 0.0)) {
                let slope = (0.5 * (d[i + 1] - d[i - 1])).hypot(0.5 * (d[i + nx] - d[i - nx]));
                u[i] = (d[i].abs() / slope.max(1e-3)).min(1.0);
            }
        }
    }
    let fixed: Vec<bool> = u.iter().map(|&v| v < far).collect();
    // Then outward, sweeping the grid from each corner in turn.
    for sweep in 0..8 {
        for j in 0..ny {
            let y = if sweep & 1 == 0 { j } else { ny - 1 - j };
            for i in 0..nx {
                let x = if sweep & 2 == 0 { i } else { nx - 1 - i };
                let at = y * nx + x;
                if fixed[at] {
                    continue;
                }
                let least = |a: Option<usize>, b: Option<usize>| {
                    let read = |k: Option<usize>| k.map_or(far, |k| u[k]);
                    read(a).min(read(b))
                };
                let a = least((x > 0).then(|| at - 1), (x + 1 < nx).then_some(at + 1));
                let b = least((y > 0).then(|| at - nx), (y + 1 < ny).then_some(at + nx));
                let (a, b) = (a.min(b), a.max(b));
                if a == far {
                    continue;
                }
                let v = if b - a >= 1.0 {
                    a + 1.0
                } else {
                    0.5 * (a + b + (2.0 - (b - a) * (b - a)).sqrt())
                };
                u[at] = u[at].min(v);
            }
        }
    }
    u.iter()
        .zip(d)
        .map(|(u, d)| (u.min(1e6) * cell).copysign(*d))
        .collect()
}

/// Three passes of a sliding average, close to a bell curve. The width is in
/// cells and need not be whole.
struct Blur {
    whole: usize,
    part: f32,
}

impl Blur {
    /// `sigma` is the bell curve's own width.
    fn new(sigma: f32) -> Self {
        // An average over 2r + 1 cells spreads by r (r + 1) / 3, three times
        // over by r (r + 1).
        let r = 0.5 * ((1.0 + 4.0 * sigma * sigma).sqrt() - 1.0);
        Self {
            whole: r as usize,
            part: r.fract(),
        }
    }

    fn run(&self, v: &mut [f32], nx: usize, ny: usize) {
        let mut line = vec![0.0f32; nx.max(ny)];
        let mut out = line.clone();
        for row in v.chunks_mut(nx) {
            for _ in 0..3 {
                line[..nx].copy_from_slice(row);
                self.line(&line[..nx], row);
            }
        }
        for x in 0..nx {
            for y in 0..ny {
                line[y] = v[y * nx + x];
            }
            for _ in 0..3 {
                self.line(&line[..ny], &mut out[..ny]);
                line[..ny].copy_from_slice(&out[..ny]);
            }
            for y in 0..ny {
                v[y * nx + x] = line[y];
            }
        }
    }

    fn line(&self, src: &[f32], out: &mut [f32]) {
        let n = src.len() as isize;
        let at = |i: isize| f64::from(src[i.clamp(0, n - 1) as usize]);
        let r = self.whole as isize;
        let part = f64::from(self.part);
        let share = 1.0 / ((2 * r + 1) as f64 + 2.0 * part);
        let mut sum: f64 = (-r..=r).map(at).sum();
        for i in 0..n {
            let ends = at(i - r - 1) + at(i + r + 1);
            out[i as usize] = ((sum + part * ends) * share) as f32;
            sum += at(i + r + 1) - at(i - r);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CELL: f32 = 0.25;

    /// How far the wall of a pocket strays from a straight line, at the
    /// worst, half way up. The pocket is all on one side of `edge(x)`.
    fn strays(smooth_mm: f32, edge: impl Fn(f32) -> f32, line: impl Fn(f32) -> f32) -> f32 {
        let (nx, ny) = (201, 121);
        let heights: Vec<f32> = (0..nx * ny)
            .map(|i| {
                let (x, y) = ((i % nx) as f32 * CELL, (i / nx) as f32 * CELL);
                if y < edge(x) && y > 3.0 { 2.0 } else { 12.0 }
            })
            .collect();
        let limits = vec![f32::INFINITY; nx * ny];
        let field = Shape {
            heights: &heights,
            limits: &limits,
            nx,
            ny,
            dx: CELL,
            dy: CELL,
            top: 12.0,
            floor: 2.0,
            smooth_mm,
            rim_mm: 0.8,
            thinnest_mm: 1.2,
        }
        .field();
        let mesh = field.solid();
        let health = mesh.health();
        assert!(health.closed() && health.flipped == 0, "{health:?}");
        assert!(mesh.signed_volume_mm3() > 0.0);
        mesh.vertices
            .iter()
            .filter(|v| (v[2] - 7.0).abs() < 1.0 && (10.0..40.0).contains(&v[0]) && v[1] > 6.0)
            .map(|v| (v[1] - line(v[0])).abs())
            .fold(0.0, f32::max)
    }

    #[test]
    fn a_slanted_wall_comes_out_straight_and_not_in_steps() {
        let line = |x: f32| 12.0 + 0.1 * x;
        // As steps it would be half a cell off either way.
        for smooth in [2.0, 5.0] {
            let off = strays(smooth, line, line);
            assert!(off < 0.35 * CELL, "{smooth} mm: {off:.3} mm off");
        }
    }

    #[test]
    fn more_smoothing_leaves_less_of_a_wavy_wall() {
        let wavy = |x: f32| 15.0 + 0.7 * (x * std::f32::consts::TAU / 6.0).sin();
        let off = [0.0, 2.0, 5.0].map(|s| strays(s, wavy, |_| 15.0));
        assert!(off[0] > 0.5, "{off:?}");
        assert!(off[1] < 0.8 * off[0] && off[2] < 0.35 * off[0], "{off:?}");
    }
}
