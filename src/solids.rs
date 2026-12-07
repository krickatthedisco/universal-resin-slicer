//! Solids to build with, sized by hand: boxes, cylinders, cones, spheres, rings and
//! more. Each one sits on z = 0, centred on the origin, and fills the box
//! `size` (width, depth, height), so a cylinder 20 wide and 30 deep is an
//! oval one.

use crate::mesh::Mesh;
use glam::{Vec2, Vec3};
use serde::{Deserialize, Serialize};
use std::f32::consts::{PI, TAU};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ShapeKind {
    #[default]
    Box,
    Cylinder,
    Cone,
    Sphere,
    Torus,
    Tube,
    Wedge,
    Pyramid,
    Prism,
    Capsule,
}

impl ShapeKind {
    pub const ALL: [ShapeKind; 10] = [
        ShapeKind::Box,
        ShapeKind::Cylinder,
        ShapeKind::Sphere,
        ShapeKind::Cone,
        ShapeKind::Torus,
        ShapeKind::Tube,
        ShapeKind::Wedge,
        ShapeKind::Pyramid,
        ShapeKind::Prism,
        ShapeKind::Capsule,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ShapeKind::Box => "Box",
            ShapeKind::Cylinder => "Cylinder",
            ShapeKind::Cone => "Cone",
            ShapeKind::Sphere => "Sphere",
            ShapeKind::Torus => "Ring",
            ShapeKind::Tube => "Tube",
            ShapeKind::Wedge => "Wedge",
            ShapeKind::Pyramid => "Pyramid",
            ShapeKind::Prism => "Prism",
            ShapeKind::Capsule => "Capsule",
        }
    }

    /// A size that reads well on a plate.
    pub fn default_size(self) -> Vec3 {
        match self {
            ShapeKind::Box => Vec3::new(20.0, 20.0, 20.0),
            ShapeKind::Cylinder | ShapeKind::Tube => Vec3::new(20.0, 20.0, 20.0),
            ShapeKind::Cone | ShapeKind::Pyramid => Vec3::new(20.0, 20.0, 20.0),
            ShapeKind::Sphere => Vec3::new(20.0, 20.0, 20.0),
            ShapeKind::Torus => Vec3::new(30.0, 30.0, 8.0),
            ShapeKind::Wedge => Vec3::new(30.0, 20.0, 15.0),
            ShapeKind::Prism => Vec3::new(20.0, 20.0, 20.0),
            ShapeKind::Capsule => Vec3::new(12.0, 12.0, 30.0),
        }
    }
}

/// A shape and its measurements.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Shape {
    pub kind: ShapeKind,
    /// Width, depth and height of the box the shape fills.
    pub size: Vec3,
    /// Box: how round its upright edges are.
    pub round_mm: f32,
    /// Tube: how thick its wall is.
    pub wall_mm: f32,
    /// Cone: the top's width as a share of the bottom's; 0 comes to a point.
    pub top: f32,
    /// Prism: how many sides.
    pub sides: u32,
}

impl Default for Shape {
    fn default() -> Self {
        Shape::of(ShapeKind::Box)
    }
}

impl Shape {
    pub fn of(kind: ShapeKind) -> Shape {
        Shape {
            kind,
            size: kind.default_size(),
            round_mm: 0.0,
            wall_mm: 2.0,
            top: 0.0,
            sides: 6,
        }
    }

    /// The same shape with every measurement in a printable range.
    pub fn sanitized(self) -> Shape {
        let finite =
            |v: f32, lo: f32, hi: f32, or: f32| if v.is_finite() { v.clamp(lo, hi) } else { or };
        let size = Vec3::new(
            finite(self.size.x, 0.2, 2000.0, 20.0),
            finite(self.size.y, 0.2, 2000.0, 20.0),
            finite(self.size.z, 0.2, 2000.0, 20.0),
        );
        let narrow = size.x.min(size.y);
        Shape {
            size,
            round_mm: finite(self.round_mm, 0.0, narrow * 0.5, 0.0),
            wall_mm: finite(self.wall_mm, 0.02, (narrow * 0.5 - 0.05).max(0.03), 2.0),
            top: finite(self.top, 0.0, 1.0, 0.0),
            sides: self.sides.clamp(3, 64),
            ..self
        }
    }

    /// The closed mesh of the shape, standing on z = 0.
    pub fn mesh(&self) -> Mesh {
        let s = self.sanitized();
        let (w, d, h) = (s.size.x, s.size.y, s.size.z);
        let (rx, ry) = (w * 0.5, d * 0.5);
        let round = segments(w.max(d));
        match s.kind {
            ShapeKind::Box => {
                if s.round_mm < 0.01 {
                    crate::mesh::box_mesh([-rx, -ry, 0.0], [rx, ry, h])
                } else {
                    prism(&rounded_rect(rx, ry, s.round_mm), h)
                }
            }
            ShapeKind::Cylinder => prism(&ellipse(rx, ry, round, 0.0), h),
            ShapeKind::Prism => {
                // A flat side faces the front.
                let n = s.sides as usize;
                let start = -PI * 0.5 - PI / n as f32;
                prism(&ellipse(rx, ry, n, start), h)
            }
            ShapeKind::Tube => {
                let wall = s.wall_mm;
                annulus(
                    &ellipse(rx, ry, round, 0.0),
                    &ellipse((rx - wall).max(0.05), (ry - wall).max(0.05), round, 0.0),
                    h,
                )
            }
            ShapeKind::Cone => {
                let profile = if s.top < 0.005 {
                    vec![Vec2::new(0.0, 0.0), Vec2::new(1.0, 0.0), Vec2::new(0.0, h)]
                } else {
                    vec![
                        Vec2::new(0.0, 0.0),
                        Vec2::new(1.0, 0.0),
                        Vec2::new(s.top, h),
                        Vec2::new(0.0, h),
                    ]
                };
                revolve(&profile, round, rx, ry)
            }
            ShapeKind::Sphere => {
                let rings = (round / 2).max(8);
                let profile: Vec<Vec2> = (0..=rings)
                    .map(|k| {
                        let a = k as f32 / rings as f32 * PI;
                        Vec2::new(a.sin(), (1.0 - a.cos()) * 0.5 * h)
                    })
                    .collect();
                revolve(&profile, round, rx, ry)
            }
            ShapeKind::Capsule => {
                // Round ends as tall as the capsule is narrow, or less.
                let cap = (rx.min(ry)).min(h * 0.5);
                let rings = (segments(cap * 2.0) / 4).max(6);
                let mut profile = Vec::new();
                for k in 0..=rings {
                    let a = k as f32 / rings as f32 * PI * 0.5;
                    profile.push(Vec2::new(a.sin(), cap * (1.0 - a.cos())));
                }
                for k in 0..=rings {
                    let a = PI * 0.5 + k as f32 / rings as f32 * PI * 0.5;
                    profile.push(Vec2::new(a.sin(), h - cap * (1.0 + a.cos())));
                }
                profile.dedup_by(|a, b| (*a - *b).length() < 1e-6);
                revolve(&profile, round, rx, ry)
            }
            ShapeKind::Torus => {
                // The tube is as thick as the ring is tall.
                let tube = (h * 0.5).min(rx.min(ry) * 0.5);
                torus(
                    rx - tube,
                    ry - tube,
                    tube,
                    round,
                    segments(tube * 2.0).max(12),
                )
            }
            ShapeKind::Wedge => wedge(rx, ry, h),
            ShapeKind::Pyramid => pyramid(rx, ry, h),
        }
    }
}

/// Corners round a curve of this width, about a third of a millimetre apart.
fn segments(width: f32) -> usize {
    ((PI * width / 0.35).round() as usize).clamp(32, 360)
}

fn ellipse(rx: f32, ry: f32, n: usize, start: f32) -> Vec<Vec2> {
    (0..n)
        .map(|i| {
            let a = start + i as f32 / n as f32 * TAU;
            Vec2::new(rx * a.cos(), ry * a.sin())
        })
        .collect()
}

fn rounded_rect(rx: f32, ry: f32, r: f32) -> Vec<Vec2> {
    let r = r.min(rx).min(ry);
    let steps = 10;
    let mut out = Vec::new();
    for (cx, cy, from) in [
        (rx - r, ry - r, 0.0),
        (-rx + r, ry - r, PI * 0.5),
        (-rx + r, -ry + r, PI),
        (rx - r, -ry + r, PI * 1.5),
    ] {
        for k in 0..=steps {
            let a = from + k as f32 / steps as f32 * PI * 0.5;
            out.push(Vec2::new(cx + r * a.cos(), cy + r * a.sin()));
        }
    }
    out.dedup_by(|a, b| (*a - *b).length() < 1e-5);
    if out.len() > 1 && (out[0] - out[out.len() - 1]).length() < 1e-5 {
        out.pop();
    }
    out
}

/// A convex outline (counter-clockwise) raised `h` tall.
fn prism(outline: &[Vec2], h: f32) -> Mesh {
    let n = outline.len();
    let mut mesh = Mesh::empty();
    for p in outline {
        mesh.vertices.push([p.x, p.y, 0.0]);
    }
    for p in outline {
        mesh.vertices.push([p.x, p.y, h]);
    }
    let middle = outline.iter().copied().sum::<Vec2>() / n as f32;
    let (bottom, top) = (2 * n as u32, 2 * n as u32 + 1);
    mesh.vertices.push([middle.x, middle.y, 0.0]);
    mesh.vertices.push([middle.x, middle.y, h]);
    for i in 0..n as u32 {
        let j = (i + 1) % n as u32;
        let (a0, b0, a1, b1) = (i, j, i + n as u32, j + n as u32);
        mesh.indices.extend([a0, b0, b1, a0, b1, a1]);
        mesh.indices.extend([bottom, b0, a0]);
        mesh.indices.extend([top, a1, b1]);
    }
    mesh
}

/// The ring between two outlines with the same number of corners, raised
/// `h` tall.
fn annulus(outer: &[Vec2], inner: &[Vec2], h: f32) -> Mesh {
    let n = outer.len() as u32;
    let mut mesh = Mesh::empty();
    for ring in [outer, inner] {
        for z in [0.0, h] {
            for p in ring {
                mesh.vertices.push([p.x, p.y, z]);
            }
        }
    }
    // Outer bottom, outer top, inner bottom, inner top.
    let (ob, ot, ib, it) = (0, n, 2 * n, 3 * n);
    for i in 0..n {
        let j = (i + 1) % n;
        mesh.indices
            .extend([ob + i, ob + j, ot + j, ob + i, ot + j, ot + i]);
        mesh.indices
            .extend([ib + j, ib + i, it + i, ib + j, it + i, it + j]);
        mesh.indices
            .extend([ob + j, ob + i, ib + i, ob + j, ib + i, ib + j]);
        mesh.indices
            .extend([ot + i, ot + j, it + j, ot + i, it + j, it + i]);
    }
    mesh
}

/// Spins a profile of (radius share, height) points round Z. The profile
/// runs from the axis at the bottom, out and up, back to the axis at the top.
fn revolve(profile: &[Vec2], n: usize, rx: f32, ry: f32) -> Mesh {
    let mut mesh = Mesh::empty();
    let mut rings: Vec<Vec<u32>> = Vec::with_capacity(profile.len());
    for p in profile {
        if p.x.abs() < 1e-6 {
            mesh.vertices.push([0.0, 0.0, p.y]);
            rings.push(vec![(mesh.vertices.len() - 1) as u32; n]);
        } else {
            let start = mesh.vertices.len() as u32;
            for i in 0..n {
                let a = i as f32 / n as f32 * TAU;
                mesh.vertices
                    .push([rx * p.x * a.cos(), ry * p.x * a.sin(), p.y]);
            }
            rings.push((start..start + n as u32).collect());
        }
    }
    for k in 0..rings.len() - 1 {
        for i in 0..n {
            let j = (i + 1) % n;
            let (a, b, c, d) = (rings[k][i], rings[k][j], rings[k + 1][j], rings[k + 1][i]);
            if a != b && b != c && a != c {
                mesh.indices.extend([a, b, c]);
            }
            if a != c && c != d && a != d {
                mesh.indices.extend([a, c, d]);
            }
        }
    }
    mesh
}

/// A ring round Z: the middle of the tube runs `rx` by `ry` from the axis.
fn torus(rx: f32, ry: f32, tube: f32, n: usize, m: usize) -> Mesh {
    let mut mesh = Mesh::empty();
    for k in 0..m {
        let phi = k as f32 / m as f32 * TAU;
        let (r, z) = (phi.cos() * tube, phi.sin() * tube + tube);
        for i in 0..n {
            let a = i as f32 / n as f32 * TAU;
            mesh.vertices
                .push([(rx + r) * a.cos(), (ry + r) * a.sin(), z]);
        }
    }
    let at = |k: usize, i: usize| ((k % m) * n + (i % n)) as u32;
    for k in 0..m {
        for i in 0..n {
            let (a, b, c, d) = (at(k, i), at(k, i + 1), at(k + 1, i + 1), at(k + 1, i));
            mesh.indices.extend([a, b, c, a, c, d]);
        }
    }
    mesh
}

/// A ramp: tall at the back left, down to nothing at the right.
fn wedge(rx: f32, ry: f32, h: f32) -> Mesh {
    let v = [
        [-rx, -ry, 0.0],
        [rx, -ry, 0.0],
        [-rx, -ry, h],
        [-rx, ry, 0.0],
        [rx, ry, 0.0],
        [-rx, ry, h],
    ];
    let indices = vec![
        // Bottom.
        0, 3, 4, 0, 4, 1, //
        // Front and back triangles.
        0, 1, 2, 3, 5, 4, //
        // Upright back face at -x.
        0, 2, 5, 0, 5, 3, //
        // Slope.
        1, 4, 5, 1, 5, 2,
    ];
    Mesh {
        vertices: v.to_vec(),
        indices,
    }
}

fn pyramid(rx: f32, ry: f32, h: f32) -> Mesh {
    let v = [
        [-rx, -ry, 0.0],
        [rx, -ry, 0.0],
        [rx, ry, 0.0],
        [-rx, ry, 0.0],
        [0.0, 0.0, h],
    ];
    let indices = vec![0, 2, 1, 0, 3, 2, 0, 1, 4, 1, 2, 4, 2, 3, 4, 3, 0, 4];
    Mesh {
        vertices: v.to_vec(),
        indices,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(shape: Shape, volume: f32, tolerance: f32) {
        let mesh = shape.mesh();
        let health = mesh.health();
        assert!(health.closed(), "{:?}: {health:?}", shape.kind);
        assert_eq!(health.flipped, 0, "{:?}", shape.kind);
        let got = mesh.signed_volume_mm3();
        assert!(
            (got - volume).abs() <= volume * tolerance,
            "{:?}: volume {got}, expected {volume}",
            shape.kind
        );
        let (min, max) = mesh.bounds().unwrap();
        let s = shape.sanitized().size;
        assert!(min[2].abs() < 1e-4, "{:?} floor {}", shape.kind, min[2]);
        assert!(
            (max[2] - s.z).abs() < 1e-3,
            "{:?} top {}",
            shape.kind,
            max[2]
        );
        // A prism's corners sit on the oval the size describes, so only its
        // height fills the box.
        if shape.kind != ShapeKind::Prism {
            assert!(
                (max[0] - min[0] - s.x).abs() < s.x * 0.01 + 1e-3,
                "{:?} width",
                shape.kind
            );
            assert!(
                (max[1] - min[1] - s.y).abs() < s.y * 0.01 + 1e-3,
                "{:?} depth",
                shape.kind
            );
        }
    }

    #[test]
    fn every_shape_is_closed_faces_out_and_has_the_right_volume() {
        let pi = PI;
        check(Shape::of(ShapeKind::Box), 8000.0, 1e-4);
        check(
            Shape {
                round_mm: 4.0,
                ..Shape::of(ShapeKind::Box)
            },
            8000.0 - (64.0 - pi * 16.0) * 20.0,
            0.01,
        );
        check(Shape::of(ShapeKind::Cylinder), pi * 100.0 * 20.0, 0.01);
        check(Shape::of(ShapeKind::Cone), pi * 100.0 * 20.0 / 3.0, 0.01);
        check(
            Shape {
                top: 0.5,
                ..Shape::of(ShapeKind::Cone)
            },
            pi * 20.0 / 3.0 * (100.0 + 50.0 + 25.0),
            0.01,
        );
        check(Shape::of(ShapeKind::Sphere), 4.0 / 3.0 * pi * 1000.0, 0.01);
        check(Shape::of(ShapeKind::Tube), pi * (100.0 - 64.0) * 20.0, 0.01);
        check(Shape::of(ShapeKind::Wedge), 30.0 * 20.0 * 15.0 * 0.5, 1e-4);
        check(Shape::of(ShapeKind::Pyramid), 400.0 * 20.0 / 3.0, 1e-4);
        // A hexagon 20 across its corners.
        check(
            Shape::of(ShapeKind::Prism),
            1.5 * 3f32.sqrt() * 100.0 * 20.0,
            1e-3,
        );
        // Ring: tube 4 thick round a middle 11 from the axis.
        check(
            Shape::of(ShapeKind::Torus),
            2.0 * pi * pi * 11.0 * 16.0,
            0.01,
        );
        // Capsule: a cylinder 18 tall and a ball 12 across.
        check(
            Shape::of(ShapeKind::Capsule),
            pi * 36.0 * 18.0 + 4.0 / 3.0 * pi * 216.0,
            0.01,
        );
    }

    #[test]
    fn oval_and_odd_sizes_still_close() {
        for kind in ShapeKind::ALL {
            let shape = Shape {
                size: Vec3::new(31.0, 12.0, 7.0),
                sides: 5,
                top: 0.3,
                round_mm: 2.0,
                wall_mm: 1.2,
                kind,
            };
            let mesh = shape.mesh();
            let health = mesh.health();
            assert!(
                health.closed() && health.flipped == 0,
                "{kind:?}: {health:?}"
            );
            assert!(mesh.signed_volume_mm3() > 0.0, "{kind:?}");
        }
    }

    #[test]
    fn silly_numbers_are_brought_into_range() {
        let shape = Shape {
            kind: ShapeKind::Tube,
            size: Vec3::new(f32::NAN, -3.0, 1e9),
            round_mm: 1e9,
            wall_mm: 1e9,
            top: -4.0,
            sides: 0,
        };
        let s = shape.sanitized();
        assert!(
            s.size.is_finite() && s.size.min_element() >= 0.2 && s.size.max_element() <= 2000.0
        );
        assert!(s.wall_mm < s.size.x.min(s.size.y) * 0.5);
        assert!(shape.mesh().health().closed());
    }
}
