//! Solid pieces that go with a lithophane: flat pieces cut to any shape,
//! such as bases, socket rings and feet, and rings to hang it by.

use super::sheet::{self, Grid};
use crate::mesh::Mesh;
use std::f32::consts::TAU;

/// A flat piece from `z0` up to `z1`, wherever `sdf` is below 0, looked for
/// between `lo` and `hi` on the plate.
pub(super) fn slab(
    lo: [f32; 2],
    hi: [f32; 2],
    z0: f32,
    z1: f32,
    sdf: impl Fn([f32; 2]) -> f32 + Sync,
) -> Mesh {
    let size = (hi[0] - lo[0]).max(hi[1] - lo[1]).max(1.0);
    let step = (size / 500.0).clamp(0.1, 0.5);
    let m = 2.5 * step;
    let grid = Grid {
        us: Grid::even(lo[0] - m, hi[0] + m, step),
        vs: Grid::even(lo[1] - m, hi[1] + m, step),
        period: None,
        poles: [false; 2],
        straight: true,
    };
    let thick = (z1 - z0).max(0.01);
    let samples = grid.map(|u, v| [sdf([u, v]), 0.0, thick]);
    sheet::mesh(&grid, &samples, |u, v, d| [u, v, z1 - d])
}

/// A U-shaped rail mitred at 45° round the inside of a rectangle's left,
/// front and right walls (`x0..x1`, `y0..y1`), ending on the 45° back-corner
/// mitres. `section` is convex and counterclockwise in `(inward, z)`.
pub(super) fn miter_u(section: &[[f32; 2]], x0: f32, x1: f32, y0: f32, y1: f32) -> Mesh {
    let n = section.len();
    let mut mesh = Mesh::empty();
    if n < 3 {
        return mesh;
    }
    for &[t, z] in section {
        mesh.vertices.push([x0 + t, y1 - t, z]);
    }
    for &[t, z] in section {
        mesh.vertices.push([x0 + t, y0 + t, z]);
    }
    for &[t, z] in section {
        mesh.vertices.push([x1 - t, y0 + t, z]);
    }
    for &[t, z] in section {
        mesh.vertices.push([x1 - t, y1 - t, z]);
    }
    let n32 = n as u32;
    let last = 3 * n32;
    for j in 1..n32 - 1 {
        mesh.indices.extend_from_slice(&[0, j + 1, j]);
        mesh.indices
            .extend_from_slice(&[last, last + j, last + j + 1]);
    }
    for seg in 0..3u32 {
        let a0 = seg * n32;
        let b0 = (seg + 1) * n32;
        for j in 0..n32 {
            let k = (j + 1) % n32;
            mesh.indices
                .extend_from_slice(&[a0 + j, a0 + k, b0 + k, a0 + j, b0 + k, b0 + j]);
        }
    }
    if mesh.signed_volume_mm3() < 0.0 {
        mesh.flip_winding();
    }
    mesh
}

/// A ring round `centre` in the plane of the unit directions `a` and `b`:
/// `major` to the middle of its tube, which is `minor` thick each side.
pub(super) fn torus(centre: [f32; 3], a: [f32; 3], b: [f32; 3], major: f32, minor: f32) -> Mesh {
    let (n, m) = (72usize, 24usize);
    let axis = [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ];
    let mut mesh = Mesh::empty();
    for i in 0..n {
        let theta = TAU * i as f32 / n as f32;
        let dir: [f32; 3] = std::array::from_fn(|k| a[k] * theta.cos() + b[k] * theta.sin());
        for j in 0..m {
            let phi = TAU * j as f32 / m as f32;
            let out = major + minor * phi.cos();
            let up = minor * phi.sin();
            mesh.vertices.push(std::array::from_fn(|k| {
                centre[k] + dir[k] * out + axis[k] * up
            }));
        }
    }
    let id = |i: usize, j: usize| ((i % n) * m + j % m) as u32;
    for i in 0..n {
        for j in 0..m {
            let quad = [id(i, j), id(i + 1, j), id(i + 1, j + 1), id(i, j + 1)];
            mesh.indices
                .extend_from_slice(&[quad[0], quad[1], quad[2], quad[0], quad[2], quad[3]]);
        }
    }
    if mesh.signed_volume_mm3() < 0.0 {
        mesh.flip_winding();
    }
    mesh
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    #[test]
    fn slabs_and_rings_are_closed_solids() {
        // A washer with a slot: 20 across, a 10 hole, 3 thick.
        let washer = slab([-10.0, -10.0], [10.0, 10.0], 1.0, 4.0, |p| {
            let r = p[0].hypot(p[1]);
            let slot = (p[0].abs() - 1.0).max(-p[1]);
            (r - 10.0).max(5.0 - r).max(-slot)
        });
        let health = washer.health();
        assert!(health.closed() && health.flipped == 0, "{health:?}");
        let (lo, hi) = washer.bounds().unwrap();
        assert!((lo[2] - 1.0).abs() < 1e-4 && (hi[2] - 4.0).abs() < 1e-4);
        let full = PI * (100.0 - 25.0) * 3.0;
        let v = washer.signed_volume_mm3();
        assert!(v > 0.85 * full && v < full, "{v} of {full}");
        let rail = miter_u(
            &[[3.0, 90.0], [6.0, 93.0], [3.0, 93.0]],
            -50.0,
            50.0,
            -50.0,
            50.0,
        );
        let health = rail.health();
        assert!(health.closed() && health.flipped == 0, "{health:?}");
        assert!(rail.signed_volume_mm3() > 0.0);
        let ring = torus([0.0; 3], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0], 6.0, 1.5);
        let health = ring.health();
        assert!(health.closed() && health.flipped == 0, "{health:?}");
        let expect = 2.0 * PI * PI * 6.0 * 1.5 * 1.5;
        assert!((ring.signed_volume_mm3() - expect).abs() < 0.02 * expect);
    }
}
