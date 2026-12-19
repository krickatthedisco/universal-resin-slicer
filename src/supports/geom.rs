//! Low-level solids the support meshes are made of.

use super::SectionShape;
use crate::mesh::Mesh;
use glam::Vec3;

/// A pillar between two points whose flat-to-flat width is twice the radius.
pub fn shaft(a: Vec3, ra: f32, b: Vec3, rb: f32, section: SectionShape, round_seg: usize) -> Mesh {
    let (seg, scale) = section_ring(section, round_seg);
    tapered(a, ra * scale, b, rb * scale, seg, true)
}

/// Segment count and circumradius scale for a cross-section, so a hexagon
/// is as wide across its flats as a round pillar of the same radius.
pub fn section_ring(section: SectionShape, round_seg: usize) -> (usize, f32) {
    match section {
        SectionShape::Round => (round_seg.max(8), 1.0),
        SectionShape::Square => (4, std::f32::consts::SQRT_2),
        SectionShape::Hexagon => (6, 1.0 / (std::f32::consts::PI / 6.0).cos()),
    }
}

/// How many sides a round piece `r` in radius needs for its flats to stay
/// within `tol` of the true circle, between `least` and `most`.
pub fn round_sides(r: f32, tol: f32, least: usize, most: usize) -> usize {
    if r <= tol {
        return least;
    }
    let half = (1.0 - tol / r).clamp(-1.0, 1.0).acos();
    ((std::f32::consts::PI / half).ceil() as usize).clamp(least, most)
}

/// A faceted ball that contains the true sphere of `radius`, so a joint
/// always swallows the end caps of the shafts that meet in it.
pub fn ball(center: Vec3, radius: f32, stacks: usize, slices: usize) -> Mesh {
    let stacks = stacks.max(2);
    let slices = slices.max(3);
    let half_lat = std::f32::consts::PI / (2.0 * stacks as f32);
    let half_lon = std::f32::consts::PI / slices as f32;
    sphere(
        center,
        radius / (half_lat.cos() * half_lon.cos()),
        stacks,
        slices,
    )
}

pub fn sphere(center: Vec3, radius: f32, stacks: usize, slices: usize) -> Mesh {
    let stacks = stacks.max(2);
    let slices = slices.max(3);
    let mut vertices = Vec::with_capacity((stacks + 1) * (slices + 1));
    for stack in 0..=stacks {
        let phi = std::f32::consts::PI * stack as f32 / stacks as f32;
        for slice_i in 0..=slices {
            let theta = std::f32::consts::TAU * slice_i as f32 / slices as f32;
            vertices.push(
                (center
                    + Vec3::new(
                        radius * phi.sin() * theta.cos(),
                        radius * phi.sin() * theta.sin(),
                        radius * phi.cos(),
                    ))
                .to_array(),
            );
        }
    }
    let row = slices + 1;
    let mut indices = Vec::with_capacity(stacks * slices * 6);
    for stack in 0..stacks {
        for slice_i in 0..slices {
            let a = stack * row + slice_i;
            let b = a + row;
            indices.extend_from_slice(&[a as u32, b as u32, (a + 1) as u32]);
            indices.extend_from_slice(&[b as u32, (b + 1) as u32, (a + 1) as u32]);
        }
    }
    Mesh { vertices, indices }
}

/// A frustum from `a` (radius `ra`) to `b` (radius `rb`), closed at both ends.
pub fn tapered(a: Vec3, ra: f32, b: Vec3, rb: f32, seg: usize, caps: bool) -> Mesh {
    let seg = seg.max(3);
    let mut axis = b - a;
    let len = axis.length();
    if len < 1e-4 {
        return Mesh::empty();
    }
    axis /= len;
    // A fixed reference keeps the facets of connected pieces lined up.
    let helper = if axis.z.abs() < 0.9 { Vec3::Z } else { Vec3::X };
    let u = axis.cross(helper).normalize();
    let v = axis.cross(u).normalize();
    let mut vertices = Vec::with_capacity(seg * 2 + 2);
    for (center, r) in [(a, ra), (b, rb)] {
        for i in 0..seg {
            let t = (i as f32 + 0.5) / seg as f32 * std::f32::consts::TAU;
            vertices.push((center + (u * t.cos() + v * t.sin()) * r).to_array());
        }
    }
    let cap_a = vertices.len() as u32;
    vertices.push(a.to_array());
    let cap_b = vertices.len() as u32;
    vertices.push(b.to_array());
    let mut indices = Vec::with_capacity(seg * 12);
    for i in 0..seg {
        let i0 = i as u32;
        let i1 = ((i + 1) % seg) as u32;
        let j0 = i0 + seg as u32;
        let j1 = i1 + seg as u32;
        indices.extend_from_slice(&[i0, j1, j0, i0, i1, j1]);
        if caps {
            indices.extend_from_slice(&[cap_a, i1, i0]);
            indices.extend_from_slice(&[cap_b, j0, j1]);
        }
    }
    Mesh { vertices, indices }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signed_volume(m: &Mesh) -> f32 {
        let mut v = 0.0;
        for t in m.indices.chunks_exact(3) {
            let a = Vec3::from_array(m.vertices[t[0] as usize]);
            let b = Vec3::from_array(m.vertices[t[1] as usize]);
            let c = Vec3::from_array(m.vertices[t[2] as usize]);
            v += a.dot(b.cross(c)) / 6.0;
        }
        v
    }

    #[test]
    fn frustum_is_closed_and_outward() {
        for dir in [
            Vec3::Z,
            -Vec3::Z,
            Vec3::X,
            Vec3::new(1.0, 2.0, -3.0).normalize(),
        ] {
            let m = tapered(Vec3::ZERO, 1.0, dir * 5.0, 0.5, 16, true);
            let vol = signed_volume(&m);
            let expect = std::f32::consts::PI * 5.0 / 3.0 * (1.0 + 0.5 + 0.25);
            assert!(vol > 0.0, "inside out along {dir:?}: {vol}");
            assert!((vol - expect).abs() / expect < 0.05, "{vol} vs {expect}");
        }
        let s = sphere(Vec3::ZERO, 2.0, 12, 16);
        assert!(signed_volume(&s) > 0.0);
    }
}
