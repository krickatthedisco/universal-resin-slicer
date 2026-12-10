//! Hollowing in three dimensions.
//!
//! A hollow keeps every point within the wall thickness of the surface,
//! measured in any direction, so a gently sloped roof gets as thick a wall
//! as a vertical side. Peeling each layer in its own plane measures only
//! sideways: a face tilted a few degrees from flat would get a fraction of
//! the wall asked for, and could leak or crack.
//!
//! The solid is sampled on a grid of cubes an eighth of the wall across,
//! with the same fill rules as the layers and the model's negative volumes
//! cut out. A Euclidean distance transform (the lower envelope of
//! parabolas, one axis at a time) gives each cube its distance to the
//! nearest cube outside. Layers read the field between cube centres, so the
//! inside face of the wall is smooth rather than stepped, and pixels that
//! are not square are measured in millimetres like the rest.

use super::{Drain, Hollow, Image, InfillPattern, Solid, Sweep, blit_sub, from_px, raster_solid};
use crate::printer::Machine;
use rayon::prelude::*;

/// Grid cubes across one wall thickness.
const PER_WALL: f32 = 8.0;
/// Grid cubes across one wall when looking only for where the hollow is.
const COARSE_PER_WALL: f32 = 3.0;
/// The smallest space worth a drain, in cubic millimetres.
const LEAST_CAVITY_MM3: f32 = 1.0;
/// The most cubes one grid may hold (four bytes each).
const MAX_CELLS: usize = 32_000_000;
/// The most cubes in a grid that only looks for where the hollow is: it
/// also labels each cube, so it holds eight bytes a cube.
const COARSE_MAX_CELLS: usize = 8_000_000;
/// Columns finished per pass along Z before they are written back.
const Z_BATCH: usize = 4096;
const FAR: f32 = 1.0e20;

pub(super) struct Field {
    /// Corner of the first cube, in plate millimetres.
    origin: [f32; 3],
    cell: f32,
    nx: usize,
    ny: usize,
    nz: usize,
    /// Distance from each cube centre to the surface in millimetres, zero
    /// outside; planes of rows, X fastest, from the bottom up.
    dist: Vec<f32>,
}

impl Field {
    /// The distance field of `body` less `negatives`, fine enough to place
    /// a `wall_mm` wall. An open bottom or top (a cap of zero) carries the
    /// lowest or highest cross-section on past the end, so that face does
    /// not count as surface and the hollow opens through it.
    pub(super) fn build(
        body: &Solid,
        negatives: &[Solid],
        hollow: &Hollow,
        machine: Machine,
    ) -> Option<Field> {
        Self::build_with(body, negatives, hollow, machine, PER_WALL, MAX_CELLS)
    }

    /// The field with `per_wall` cubes across one wall, coarser when that
    /// would take more than `max_cells` cubes.
    fn build_with(
        body: &Solid,
        negatives: &[Solid],
        hollow: &Hollow,
        machine: Machine,
        per_wall: f32,
        max_cells: usize,
    ) -> Option<Field> {
        let wall = hollow.wall_mm;
        if wall.is_nan() || wall <= 0.0 {
            return None;
        }
        let (min, max) = bounds(&body.vertices)?;
        let open_bottom = hollow.bottom_cap_mm <= 0.0;
        let open_top = hollow.top_cap_mm <= 0.0;
        let size = [max[0] - min[0], max[1] - min[1], max[2] - min[2]];
        let mut cell = (wall / per_wall).max(0.01);
        let (nx, ny, nz, below) = loop {
            let reach = wall + 2.0 * cell;
            let below = if open_bottom { reach } else { cell };
            let above = if open_top { reach } else { cell };
            let nx = (size[0] / cell).ceil() as usize + 2;
            let ny = (size[1] / cell).ceil() as usize + 2;
            let nz = ((size[2] + below + above) / cell).ceil() as usize;
            if nx.saturating_mul(ny).saturating_mul(nz) <= max_cells {
                break (nx, ny, nz, below);
            }
            cell *= 1.25;
        };
        let origin = [min[0] - cell, min[1] - cell, min[2] - below];
        let plane = nx * ny;

        // Cube centres inside the solid, sliced like the layers on a
        // machine whose pixels are the cubes.
        let mut grid_machine = machine;
        grid_machine.res_x = nx as u32;
        grid_machine.res_y = ny as u32;
        grid_machine.pixel_um = cell * 1000.0;
        grid_machine.pixel_um_y = cell * 1000.0;
        grid_machine.size_x = nx as f32 * cell;
        grid_machine.size_y = ny as f32 * cell;
        grid_machine.mirror_x = false;
        grid_machine.mirror_y = false;
        grid_machine.rotate_180 = false;
        let shift = |s: &Solid| Solid {
            vertices: s
                .vertices
                .iter()
                .map(|v| [v[0] - origin[0], v[1] - origin[1], v[2]])
                .collect(),
            indices: s.indices.clone(),
            hollow: None,
            negative: s.negative,
            watertight: s.watertight,
            support: s.support,
        };
        let shifted: Vec<Solid> = std::iter::once(body).chain(negatives).map(shift).collect();
        let sweeps: Vec<Sweep> = shifted.iter().map(Sweep::build).collect();
        let mut dist = vec![0f32; plane * nz];
        let band = nz.div_ceil(rayon::current_num_threads().max(1) * 4).max(1);
        dist.par_chunks_mut(plane * band)
            .enumerate()
            .for_each(|(b, chunk)| {
                let mut sweeps: Vec<Sweep> = sweeps.iter().map(Sweep::fork).collect();
                for (k, slab) in chunk.chunks_mut(plane).enumerate() {
                    let z = origin[2] + ((b * band + k) as f32 + 0.5) * cell;
                    let active = sweeps[0].activate(z).to_vec();
                    let mut img = raster_solid(&shifted[0], z, grid_machine, 1, &active);
                    for (solid, sweep) in shifted[1..].iter().zip(&mut sweeps[1..]) {
                        let active = sweep.activate(z).to_vec();
                        blit_sub(&mut img, &raster_solid(solid, z, grid_machine, 1, &active));
                    }
                    for y in 0..img.height {
                        for x in 0..img.width {
                            if img.pixels[(y * img.width + x) as usize] >= 128 {
                                let at = (img.y0 + y) as usize * nx + (img.x0 + x) as usize;
                                slab[at] = FAR;
                            }
                        }
                    }
                }
            });
        // Carry the end cross-sections through an open bottom or top.
        let centre = |k: usize| origin[2] + (k as f32 + 0.5) * cell;
        if open_bottom && let Some(first) = (0..nz).find(|&k| centre(k) >= min[2]) {
            let (low, rest) = dist.split_at_mut(first * plane);
            for slab in low.chunks_mut(plane) {
                slab.copy_from_slice(&rest[..plane]);
            }
        }
        if open_top && let Some(last) = (0..nz).rev().find(|&k| centre(k) <= max[2]) {
            let (rest, high) = dist.split_at_mut((last + 1) * plane);
            let top = &rest[last * plane..];
            for slab in high.chunks_mut(plane) {
                slab.copy_from_slice(top);
            }
        }

        // Squared distance to the nearest cube outside, one axis at a time.
        dist.par_chunks_mut(nx)
            .for_each_init(|| Envelope::new(nx), |env, row| env.transform(row));
        dist.par_chunks_mut(plane).for_each_init(
            || (Envelope::new(ny), vec![0f32; ny]),
            |(env, column), slab| {
                for x in 0..nx {
                    for (y, v) in column.iter_mut().enumerate() {
                        *v = slab[y * nx + x];
                    }
                    env.transform(column);
                    for (y, v) in column.iter().enumerate() {
                        slab[y * nx + x] = *v;
                    }
                }
            },
        );
        for start in (0..plane).step_by(Z_BATCH) {
            let end = (start + Z_BATCH).min(plane);
            let columns: Vec<Vec<f32>> = (start..end)
                .into_par_iter()
                .map_init(
                    || Envelope::new(nz),
                    |env, c| {
                        let mut column: Vec<f32> = (0..nz).map(|z| dist[z * plane + c]).collect();
                        env.transform(&mut column);
                        column
                    },
                )
                .collect();
            for (k, column) in columns.iter().enumerate() {
                for (z, v) in column.iter().enumerate() {
                    dist[z * plane + start + k] = *v;
                }
            }
        }
        // A cube centre sits half a cube, on average, inside the surface
        // that separates it from its nearest outside neighbour.
        dist.par_iter_mut()
            .for_each(|d| *d = ((d.sqrt() - 0.5) * cell).max(0.0));
        Some(Field {
            origin,
            cell,
            nx,
            ny,
            nz,
            dist,
        })
    }

    /// The lowest point of each separate space the hollow leaves, lowest
    /// first. A space that runs out through an open bottom or top, one a
    /// hole in `drains` already reaches, and one too small to hold resin
    /// worth draining are left out.
    fn floors(&self, hollow: &Hollow, drains: &[Drain]) -> Cavities {
        let (nx, ny, nz) = (self.nx, self.ny, self.nz);
        let plane = nx * ny;
        let wall = hollow.wall_mm;
        let cell = self.cell;
        // Layers within a cap are not carved.
        let low = if hollow.bottom_cap_mm > 0.0 {
            hollow.z_min + hollow.bottom_cap_mm
        } else {
            f32::NEG_INFINITY
        };
        let high = if hollow.top_cap_mm > 0.0 {
            hollow.z_max - hollow.top_cap_mm
        } else {
            f32::INFINITY
        };
        let centre_z = |k: usize| self.origin[2] + (k as f32 + 0.5) * cell;
        let carved = |i: usize| {
            let z = centre_z(i / plane);
            self.dist[i] >= wall && z > low && z < high
        };
        struct Space {
            open: bool,
            count: usize,
            bottom: usize,
            lowest: Vec<(usize, usize)>,
        }
        let mut label = vec![u32::MAX; self.dist.len()];
        let mut spaces: Vec<Space> = Vec::new();
        let mut queue = Vec::new();
        for start in 0..self.dist.len() {
            if label[start] != u32::MAX || !carved(start) {
                continue;
            }
            // Cubes go bottom up, so the first one met is on the lowest
            // plane of its space.
            let id = spaces.len() as u32;
            let mut space = Space {
                open: false,
                count: 0,
                bottom: start / plane,
                lowest: Vec::new(),
            };
            label[start] = id;
            queue.push(start);
            while let Some(i) = queue.pop() {
                space.count += 1;
                let k = i / plane;
                let (j, x) = ((i % plane) / nx, i % nx);
                space.open |= k == 0 || k + 1 == nz;
                if k == space.bottom {
                    space.lowest.push((x, j));
                }
                let mut visit = |n: usize| {
                    if label[n] == u32::MAX && carved(n) {
                        label[n] = id;
                        queue.push(n);
                    }
                };
                if x > 0 {
                    visit(i - 1);
                }
                if x + 1 < nx {
                    visit(i + 1);
                }
                if j > 0 {
                    visit(i - nx);
                }
                if j + 1 < ny {
                    visit(i + nx);
                }
                if k > 0 {
                    visit(i - plane);
                }
                if k + 1 < nz {
                    visit(i + plane);
                }
            }
            spaces.push(space);
        }
        // A space a hole already runs into is drained.
        let mut drained = vec![false; spaces.len()];
        let at = |p: [f32; 3]| -> Option<usize> {
            let g = |a: usize, n: usize| {
                let v = ((p[a] - self.origin[a]) / cell).floor();
                (v >= 0.0 && (v as usize) < n).then_some(v as usize)
            };
            Some(g(2, nz)? * plane + g(1, ny)? * nx + g(0, nx)?)
        };
        for drain in drains {
            let len =
                (drain.axis[0].powi(2) + drain.axis[1].powi(2) + drain.axis[2].powi(2)).sqrt();
            if len < 1e-6 || drain.depth_mm <= 0.0 {
                continue;
            }
            let steps = (drain.depth_mm / (0.5 * cell)).ceil() as usize;
            for s in 0..=steps {
                let t = (s as f32 * 0.5 * cell).min(drain.depth_mm) / len;
                let p = [
                    drain.origin[0] + drain.axis[0] * t,
                    drain.origin[1] + drain.axis[1] * t,
                    drain.origin[2] + drain.axis[2] * t,
                ];
                if let Some(i) = at(p)
                    && label[i] != u32::MAX
                {
                    drained[label[i] as usize] = true;
                }
            }
        }
        let mut floors: Vec<[f32; 3]> = Vec::new();
        let mut reached = 0;
        for (space, drained) in spaces.iter().zip(drained) {
            if space.open || (space.count as f32) * cell * cell * cell < LEAST_CAVITY_MM3 {
                continue;
            }
            if drained {
                reached += 1;
                continue;
            }
            // The cube of the lowest plane nearest its middle, so a flat
            // floor drains from its centre.
            let n = space.lowest.len() as f32;
            let mx = space.lowest.iter().map(|p| p.0 as f32).sum::<f32>() / n;
            let my = space.lowest.iter().map(|p| p.1 as f32).sum::<f32>() / n;
            let &(x, j) = space
                .lowest
                .iter()
                .min_by(|a, b| {
                    let da = (a.0 as f32 - mx).powi(2) + (a.1 as f32 - my).powi(2);
                    let db = (b.0 as f32 - mx).powi(2) + (b.1 as f32 - my).powi(2);
                    da.total_cmp(&db)
                })
                .unwrap_or(&(0, 0));
            // Where the field crosses the wall between this cube and the
            // one under it.
            let bottom = space.bottom;
            let here = bottom * plane + j * nx + x;
            let mut z = centre_z(bottom) - 0.5 * cell;
            if bottom > 0 {
                let (d0, d1) = (self.dist[here - plane], self.dist[here]);
                if d1 > d0 {
                    let t = ((wall - d0) / (d1 - d0)).clamp(0.0, 1.0);
                    z = centre_z(bottom - 1) + t * cell;
                }
            }
            floors.push([
                self.origin[0] + (x as f32 + 0.5) * cell,
                self.origin[1] + (j as f32 + 0.5) * cell,
                z.max(low),
            ]);
        }
        floors.sort_by(|a, b| a[2].total_cmp(&b[2]));
        Cavities {
            floors,
            drained: reached,
        }
    }

    /// The field across the plane at height `z`, interpolated between the
    /// planes of cube centres either side.
    fn plane_at(&self, z: f32) -> Vec<f32> {
        let plane = self.nx * self.ny;
        let g = ((z - self.origin[2]) / self.cell - 0.5).clamp(0.0, (self.nz - 1) as f32);
        let k0 = g.floor() as usize;
        let k1 = (k0 + 1).min(self.nz - 1);
        let t = g - k0 as f32;
        let (a, b) = (
            &self.dist[k0 * plane..(k0 + 1) * plane],
            &self.dist[k1 * plane..(k1 + 1) * plane],
        );
        a.iter().zip(b).map(|(a, b)| a + (b - a) * t).collect()
    }

    /// Clear the pixels of `img` that lie deeper than the wall, keeping any
    /// infill pattern there.
    pub(super) fn carve(&self, img: &mut Image, hollow: &Hollow, machine: Machine, z: f32) {
        if img.width == 0 {
            return;
        }
        let plane = self.plane_at(z);
        let (nx, ny) = (self.nx, self.ny);
        let wall = hollow.wall_mm;
        let infill = Infill::new(hollow);
        // Cube coordinates of a pixel centre: affine in the pixel column.
        let gx0 = (from_px(0.5, 0.5, machine)[0] - self.origin[0]) / self.cell - 0.5;
        let gx1 = (from_px(1.5, 0.5, machine)[0] - self.origin[0]) / self.cell - 0.5;
        let step = gx1 - gx0;
        let last_x = (nx - 1) as f32;
        let mut row = vec![0f32; nx];
        // Per cube span along the row: 0 all wall, 1 all hollow, 2 mixed.
        let mut span = vec![0u8; nx];
        for y in 0..img.height {
            let py = img.y0 + y;
            let my = from_px(0.5, py as f32 + 0.5, machine)[1];
            let gy = ((my - self.origin[1]) / self.cell - 0.5).clamp(0.0, (ny - 1) as f32);
            let j0 = gy.floor() as usize;
            let j1 = (j0 + 1).min(ny - 1);
            let ty = gy - j0 as f32;
            let (a, b) = (
                &plane[j0 * nx..(j0 + 1) * nx],
                &plane[j1 * nx..(j1 + 1) * nx],
            );
            let mut any = false;
            for i in 0..nx {
                row[i] = a[i] + (b[i] - a[i]) * ty;
            }
            for i in 0..nx {
                let next = row[(i + 1).min(nx - 1)];
                let (lo, hi) = (row[i].min(next), row[i].max(next));
                span[i] = if hi < wall {
                    0
                } else if lo >= wall {
                    1
                } else {
                    2
                };
                any |= span[i] != 0;
            }
            if !any {
                continue;
            }
            let start = (y * img.width) as usize;
            for (x, pixel) in img.pixels[start..start + img.width as usize]
                .iter_mut()
                .enumerate()
            {
                if *pixel == 0 {
                    continue;
                }
                let px = img.x0 + x as i32;
                let gx = (gx0 + step * px as f32).clamp(0.0, last_x);
                let i0 = gx.floor() as usize;
                let hollowed = match span[i0] {
                    0 => false,
                    1 => true,
                    _ => {
                        let i1 = (i0 + 1).min(nx - 1);
                        let d = row[i0] + (row[i1] - row[i0]) * (gx - i0 as f32);
                        d >= wall
                    }
                };
                if hollowed {
                    let kept = infill.pattern != InfillPattern::None && {
                        let [mx, my] = from_px(px as f32 + 0.5, py as f32 + 0.5, machine);
                        infill.keeps(mx, my, z)
                    };
                    *pixel = if kept { 255 } else { 0 };
                }
            }
        }
    }
}

fn bounds(vertices: &[[f32; 3]]) -> Option<([f32; 3], [f32; 3])> {
    let mut min = [f32::MAX; 3];
    let mut max = [f32::MIN; 3];
    for v in vertices.iter().filter(|v| v.iter().all(|c| c.is_finite())) {
        for k in 0..3 {
            min[k] = min[k].min(v[k]);
            max[k] = max[k].max(v[k]);
        }
    }
    (min[0] <= max[0]).then_some((min, max))
}

/// The struts left standing in a hollow, when it has any.
struct Infill {
    pattern: InfillPattern,
    spacing: f32,
    /// Half a rod's width.
    half: f32,
}

impl Infill {
    fn new(hollow: &Hollow) -> Infill {
        let spacing = hollow.infill_spacing_mm;
        // The upper bound never drops under the lower one, whatever the
        // spacing: a rod is at least 0.2 mm and at most half the gap.
        let asked = if hollow.infill_thickness_mm.is_finite() {
            hollow.infill_thickness_mm
        } else {
            crate::scene::DEFAULT_INFILL_THICKNESS_MM
        };
        let thickness = asked.clamp(0.2, (spacing * 0.5).max(0.2));
        Infill {
            pattern: if spacing >= 1.0 {
                hollow.pattern
            } else {
                InfillPattern::None
            },
            spacing,
            half: thickness * 0.5,
        }
    }

    /// True for a point in millimetres inside a rod.
    fn keeps(&self, x: f32, y: f32, z: f32) -> bool {
        // Rods are centred on the grid lines, so they meet the wall square on.
        let near = |v: f32| {
            let r = v.rem_euclid(self.spacing);
            r < self.half || r > self.spacing - self.half
        };
        match self.pattern {
            InfillPattern::None => false,
            InfillPattern::Pillars => near(x) && near(y),
            InfillPattern::Lattice => {
                let (nx, ny) = (near(x), near(y));
                (nx && ny) || ((nx || ny) && near(z))
            }
        }
    }
}

/// One line's squared distance transform: `out[q] = min over p of
/// (q - p)^2 + f[p]`, where `f` is zero outside and [`FAR`] inside.
struct Envelope {
    /// Lines whose parabolas form the lower envelope, left to right.
    sites: Vec<usize>,
    /// Where each of those parabolas starts to be the lowest.
    starts: Vec<f64>,
    input: Vec<f32>,
}

impl Envelope {
    fn new(n: usize) -> Envelope {
        Envelope {
            sites: Vec::with_capacity(n),
            starts: Vec::with_capacity(n),
            input: Vec::with_capacity(n),
        }
    }

    fn transform(&mut self, line: &mut [f32]) {
        self.input.clear();
        self.input.extend_from_slice(line);
        self.sites.clear();
        self.starts.clear();
        let f = &self.input;
        let height = |p: usize| f64::from(f[p]) + (p * p) as f64;
        for (q, &value) in f.iter().enumerate() {
            if value >= FAR {
                continue;
            }
            loop {
                let Some(&p) = self.sites.last() else {
                    self.sites.push(q);
                    self.starts.push(f64::NEG_INFINITY);
                    break;
                };
                let s = (height(q) - height(p)) / (2.0 * (q - p) as f64);
                if s <= *self.starts.last().expect("one start per site") {
                    self.sites.pop();
                    self.starts.pop();
                } else {
                    self.sites.push(q);
                    self.starts.push(s);
                    break;
                }
            }
        }
        if self.sites.is_empty() {
            line.fill(FAR);
            return;
        }
        let mut k = 0;
        for (q, out) in line.iter_mut().enumerate() {
            while k + 1 < self.sites.len() && self.starts[k + 1] < q as f64 {
                k += 1;
            }
            let p = self.sites[k];
            let d = q as f64 - p as f64;
            *out = (d * d + f64::from(f[p])) as f32;
        }
    }
}

/// The closed spaces hollowing leaves inside a model.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cavities {
    /// The lowest point of each space no drain reaches yet, lowest first,
    /// in plate millimetres: where a drain lets the resin out and the air
    /// in.
    pub floors: Vec<[f32; 3]>,
    /// How many spaces a drain already reaches.
    pub drained: usize,
}

/// The closed spaces hollowing leaves in `body`. `negatives` are the
/// volumes cut out of it; a space one of `drains` reaches counts as
/// drained. Worked out on a coarse field, so a floor is good to about a
/// third of the wall.
pub fn cavity_floors(
    body: &Solid,
    negatives: &[Solid],
    drains: &[Drain],
    machine: Machine,
) -> Cavities {
    let Some(hollow) = body.hollow else {
        return Cavities::default();
    };
    Field::build_with(
        body,
        negatives,
        &hollow,
        machine,
        COARSE_PER_WALL,
        COARSE_MAX_CELLS,
    )
    .map(|field| field.floors(&hollow, drains))
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_gives_squared_distance_to_the_nearest_outside() {
        let mut env = Envelope::new(8);
        let mut line = [FAR, 0.0, FAR, FAR, FAR, FAR, 0.0, FAR];
        env.transform(&mut line);
        assert_eq!(line, [1.0, 0.0, 1.0, 4.0, 4.0, 1.0, 0.0, 1.0]);
        // A second pass adds the squared offsets of the first.
        let mut line = [5.0, FAR, 0.0, 9.0, FAR];
        env.transform(&mut line);
        assert_eq!(line, [4.0, 1.0, 0.0, 1.0, 4.0]);
        let mut all_inside = [FAR; 3];
        env.transform(&mut all_inside);
        assert_eq!(all_inside, [FAR; 3]);
    }

    fn hollow_box(meshes: &[([f32; 3], [f32; 3])], bottom_cap: f32) -> Solid {
        let mut mesh = crate::mesh::Mesh::empty();
        for &(min, max) in meshes {
            mesh.append(&crate::mesh::box_mesh(min, max));
        }
        let (min, max) = mesh.bounds().unwrap();
        Solid {
            vertices: mesh.vertices,
            indices: mesh.indices,
            hollow: Some(Hollow {
                wall_mm: 2.0,
                bottom_cap_mm: bottom_cap,
                top_cap_mm: 1.5,
                infill_spacing_mm: 8.0,
                infill_thickness_mm: 1.0,
                pattern: InfillPattern::None,
                z_min: min[2],
                z_max: max[2],
            }),
            negative: false,
            watertight: true,
            support: false,
        }
    }

    #[test]
    fn each_cavity_drains_from_its_lowest_point() {
        let machine = Machine::photon_m3_max();
        // A 20 mm box standing 5 mm up: the hollow's floor is a wall up.
        let one = hollow_box(&[([40.0, 30.0, 5.0], [60.0, 50.0, 25.0])], 1.5);
        let found = cavity_floors(&one, &[], &[], machine);
        assert_eq!(found.drained, 0);
        let floors = found.floors;
        assert_eq!(floors.len(), 1, "{floors:?}");
        let [x, y, z] = floors[0];
        assert!(
            (x - 50.0).abs() < 1.0 && (y - 40.0).abs() < 1.0,
            "{floors:?}"
        );
        assert!((z - 7.0).abs() < 0.4, "{floors:?}");
        // Two boxes apart: two spaces, the lower first.
        let two = hollow_box(
            &[
                ([10.0, 10.0, 8.0], [22.0, 22.0, 20.0]),
                ([40.0, 10.0, 2.0], [52.0, 22.0, 14.0]),
            ],
            1.5,
        );
        let floors = cavity_floors(&two, &[], &[], machine).floors;
        assert_eq!(floors.len(), 2, "{floors:?}");
        assert!((floors[0][0] - 46.0).abs() < 1.0 && (floors[0][2] - 4.0).abs() < 0.4);
        assert!((floors[1][0] - 16.0).abs() < 1.0 && (floors[1][2] - 10.0).abs() < 0.4);
        // A thick cap sets the floor; an open bottom drains by itself.
        let capped = hollow_box(&[([40.0, 30.0, 5.0], [60.0, 50.0, 25.0])], 4.0);
        let floors = cavity_floors(&capped, &[], &[], machine).floors;
        assert!((floors[0][2] - 9.0).abs() < 0.4, "{floors:?}");
        let open = hollow_box(&[([40.0, 30.0, 5.0], [60.0, 50.0, 25.0])], 0.0);
        assert_eq!(cavity_floors(&open, &[], &[], machine), Cavities::default());
        // A hole up through the floor of the lower box drains it.
        let hole = Drain {
            origin: [46.0, 16.0, 2.0],
            axis: [0.0, 0.0, 1.0],
            radius_mm: 0.75,
            inner_radius_mm: 0.75,
            extend_mm: 1.0,
            depth_mm: 3.0,
        };
        let found = cavity_floors(&two, &[], &[hole], machine);
        assert_eq!(found.drained, 1);
        assert_eq!(found.floors.len(), 1, "{found:?}");
        assert!((found.floors[0][0] - 16.0).abs() < 1.0);
    }

    #[test]
    fn infill_takes_any_spacing_without_panicking() {
        for spacing in [0.0, 0.1, 0.3, 0.39, 1.0, 8.0, f32::NAN] {
            for thickness in [0.0, 0.2, 5.0, f32::NAN] {
                let infill = Infill::new(&Hollow {
                    wall_mm: 2.0,
                    bottom_cap_mm: 2.0,
                    top_cap_mm: 2.0,
                    infill_spacing_mm: spacing,
                    infill_thickness_mm: thickness,
                    pattern: InfillPattern::Lattice,
                    z_min: 0.0,
                    z_max: 10.0,
                });
                if spacing >= 1.0 {
                    assert_eq!(infill.pattern, InfillPattern::Lattice);
                    assert!(infill.keeps(0.0, 0.0, 3.0), "a rod sits on the grid line");
                } else {
                    assert_eq!(infill.pattern, InfillPattern::None, "{spacing} mm");
                    assert!(!infill.keeps(0.0, 0.0, 0.0));
                }
            }
        }
    }
}
