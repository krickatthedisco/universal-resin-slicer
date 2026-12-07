//! Textures pressed into the painted parts of a model's surface: knurling
//! for grip, bumps, ribs, a woven or hammered finish, fuzzy skin.
//!
//! The painted area is split into small triangles, every edge shared with
//! its neighbour so the model stays closed, and each corner inside the paint
//! moves along the surface normal by the pattern's height there. Corners on
//! the edge of the paint stay where they are, so the texture blends into the
//! untouched surface without a crack.

use crate::mesh::Mesh;
use crate::paint::{Paint, TEXTURE};
use glam::Vec3;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Pattern {
    /// Crossed diagonal grooves, like a knurled knob.
    #[default]
    Knurl,
    /// Round dimples or studs in a grid.
    Bumps,
    /// Parallel ridges.
    Ribs,
    /// Over-and-under bands, like woven cane.
    Weave,
    /// Rough random grain: a fuzzy or hammered finish.
    Fuzzy,
}

impl Pattern {
    pub const ALL: [Pattern; 5] = [
        Pattern::Knurl,
        Pattern::Bumps,
        Pattern::Ribs,
        Pattern::Weave,
        Pattern::Fuzzy,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Pattern::Knurl => "Knurl",
            Pattern::Bumps => "Bumps",
            Pattern::Ribs => "Ribs",
            Pattern::Weave => "Weave",
            Pattern::Fuzzy => "Fuzzy skin",
        }
    }
}

/// How a model's painted texture looks.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Texture {
    pub pattern: Pattern,
    /// How far the texture stands out of the surface, or cuts into it.
    pub depth_mm: f32,
    /// One repeat of the pattern.
    pub size_mm: f32,
    /// Cut in rather than stand out.
    #[serde(default)]
    pub sunken: bool,
}

impl Default for Texture {
    fn default() -> Self {
        Texture {
            pattern: Pattern::Knurl,
            depth_mm: 0.4,
            size_mm: 1.6,
            sunken: false,
        }
    }
}

impl Texture {
    fn sanitized(self) -> Texture {
        let finite = |v: f32, lo: f32, hi: f32, or: f32| if v.is_finite() { v.clamp(lo, hi) } else { or };
        Texture {
            depth_mm: finite(self.depth_mm, 0.02, 5.0, 0.4),
            size_mm: finite(self.size_mm, 0.2, 50.0, 1.6),
            ..self
        }
    }

    /// A fingerprint of the settings, for caches.
    pub fn key(&self) -> u64 {
        let t = self.sanitized();
        (t.pattern as u64)
            ^ (u64::from(t.depth_mm.to_bits()) << 8)
            ^ (u64::from(t.size_mm.to_bits()) << 24)
            ^ (u64::from(t.sunken) << 63)
    }
}

/// A smooth pseudo-random value in 0..1 at `p`, repeating nowhere.
fn noise(p: Vec3) -> f32 {
    let hash = |x: i32, y: i32, z: i32| {
        let mut h = (x as u32).wrapping_mul(0x8da6_b343)
            ^ (y as u32).wrapping_mul(0xd816_3841)
            ^ (z as u32).wrapping_mul(0xcb1a_b31f);
        h ^= h >> 13;
        h = h.wrapping_mul(0x5bd1_e995);
        h ^= h >> 15;
        (h & 0xffff) as f32 / 65535.0
    };
    let base = p.floor();
    let f = p - base;
    let s = f * f * (Vec3::splat(3.0) - 2.0 * f);
    let (x, y, z) = (base.x as i32, base.y as i32, base.z as i32);
    let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let x00 = lerp(hash(x, y, z), hash(x + 1, y, z), s.x);
    let x10 = lerp(hash(x, y + 1, z), hash(x + 1, y + 1, z), s.x);
    let x01 = lerp(hash(x, y, z + 1), hash(x + 1, y, z + 1), s.x);
    let x11 = lerp(hash(x, y + 1, z + 1), hash(x + 1, y + 1, z + 1), s.x);
    lerp(lerp(x00, x10, s.y), lerp(x01, x11, s.y), s.z)
}

/// A flat pattern's height in 0..1 at (u, v), in repeats.
fn flat(pattern: Pattern, u: f32, v: f32) -> f32 {
    let tri = |t: f32| 1.0 - 2.0 * (t - t.floor() - 0.5).abs();
    match pattern {
        // Two sets of diagonal grooves leave pyramids between them.
        Pattern::Knurl => tri(u + v).min(tri(u - v)),
        Pattern::Bumps => {
            let (du, dv) = (u - u.floor() - 0.5, v - v.floor() - 0.5);
            let d2 = (du * du + dv * dv) / 0.16;
            if d2 < 1.0 { (1.0 - d2).sqrt() } else { 0.0 }
        }
        Pattern::Ribs => 0.5 + 0.5 * (u * std::f32::consts::TAU).cos(),
        Pattern::Weave => {
            let cell = (u.floor() + v.floor()) as i64;
            let across = if cell.rem_euclid(2) == 0 { u } else { v };
            let band = (across * std::f32::consts::PI).sin().abs();
            band * band
        }
        Pattern::Fuzzy => 0.0,
    }
}

/// The pattern's height in 0..1 at `p` (in repeats) on a surface facing `n`.
/// Flat patterns are laid on the three axis planes and blended by how much
/// the surface faces each, so any shape takes them without seams.
fn height(pattern: Pattern, p: Vec3, n: Vec3) -> f32 {
    if pattern == Pattern::Fuzzy {
        return (noise(p * 2.0) * 0.65 + noise(p * 4.3 + Vec3::splat(17.0)) * 0.35).clamp(0.0, 1.0);
    }
    let w = n.abs().powf(4.0);
    let sum = w.x + w.y + w.z;
    if sum < 1e-9 {
        return 0.0;
    }
    (flat(pattern, p.y, p.z) * w.x + flat(pattern, p.x, p.z) * w.y + flat(pattern, p.x, p.y) * w.z) / sum
}

/// A model with its texture pressed in.
#[derive(Clone, Debug)]
pub struct Textured {
    pub mesh: Mesh,
    /// For each face of `mesh`, whether it lies in the painted area.
    pub painted: Vec<bool>,
}

/// A triangle being split: its corners, the face it came from, and where
/// each corner sits on that face.
#[derive(Clone, Copy)]
struct Piece {
    v: [u32; 3],
    face: u32,
    bary: [[f32; 3]; 3],
}

/// The model with its painted parts textured, or `None` when nothing is
/// painted with texture. `scale` is the model's scale on the plate, so
/// sizes and depths are in printed millimetres.
pub fn apply(mesh: &Mesh, paint: &Paint, texture: &Texture, scale: Vec3) -> Option<Textured> {
    if !paint.fits(mesh) || !paint.has(TEXTURE) {
        return None;
    }
    let texture = texture.sanitized();
    let scale = scale.abs().max(Vec3::splat(1e-4));
    // Faces with any texture on them are split down to the pattern's grain.
    let mut textured = vec![false; mesh.indices.len() / 3];
    paint.pieces(mesh, TEXTURE, |_, face, _| textured[face as usize] = true);
    // Weld corners so neighbouring faces share their split points.
    let mut ids: HashMap<[i64; 3], u32> = HashMap::new();
    let mut points: Vec<Vec3> = Vec::new();
    let mut weld = |v: [f32; 3], points: &mut Vec<Vec3>| -> u32 {
        let key = v.map(|c| (c * 1.0e4).round() as i64);
        *ids.entry(key).or_insert_with(|| {
            points.push(Vec3::from_array(v));
            (points.len() - 1) as u32
        })
    };
    let mut pieces = Vec::with_capacity(mesh.indices.len() / 3);
    for (face, t) in mesh.indices.chunks_exact(3).enumerate() {
        let v = [0, 1, 2].map(|k| weld(mesh.vertices[t[k] as usize], &mut points));
        if v[0] == v[1] || v[1] == v[2] || v[0] == v[2] {
            continue;
        }
        pieces.push(Piece {
            v,
            face: face as u32,
            bary: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        });
    }
    // Edges measured on the plate, split to about a sixth of a repeat.
    let mut target = (texture.size_mm / 6.0).max(0.04);
    let painted_area: f32 = {
        let mut area = 0.0;
        paint.pieces(mesh, TEXTURE, |[a, b, c], _, _| {
            area += ((b - a) * scale).cross((c - a) * scale).length() * 0.5;
        });
        area
    };
    // Keep the result to a few million triangles.
    let budget = 3.0e6;
    let estimate = painted_area / (target * target * 0.43);
    if estimate > budget {
        target *= (estimate / budget).sqrt();
    }
    let long = |a: Vec3, b: Vec3| ((b - a) * scale).length_squared() > target * target;
    for _ in 0..24 {
        let mut mids: HashMap<(u32, u32), u32> = HashMap::new();
        for piece in &pieces {
            if !textured[piece.face as usize] {
                continue;
            }
            for k in 0..3 {
                let (a, b) = (piece.v[k], piece.v[(k + 1) % 3]);
                let key = (a.min(b), a.max(b));
                if !mids.contains_key(&key) && long(points[a as usize], points[b as usize]) {
                    points.push((points[a as usize] + points[b as usize]) * 0.5);
                    mids.insert(key, (points.len() - 1) as u32);
                }
            }
        }
        if mids.is_empty() {
            break;
        }
        let mut next = Vec::with_capacity(pieces.len() * 2);
        for piece in &pieces {
            split(piece, &mids, &mut next);
        }
        pieces = next;
        if pieces.len() > 4_000_000 {
            break;
        }
    }
    // A corner moves only when every piece around it is painted.
    let mut painted = vec![true; points.len()];
    let mut touched = vec![false; points.len()];
    let mut normals = vec![Vec3::ZERO; points.len()];
    let mut faces_on = Vec::with_capacity(pieces.len());
    for piece in &pieces {
        let middle = [0, 1, 2].map(|i| (piece.bary[0][i] + piece.bary[1][i] + piece.bary[2][i]) / 3.0);
        let on = textured[piece.face as usize] && paint.state(piece.face, middle) & TEXTURE != 0;
        faces_on.push(on);
        let [a, b, c] = piece.v.map(|i| points[i as usize]);
        let n = (b - a).cross(c - a);
        for &i in &piece.v {
            painted[i as usize] &= on;
            touched[i as usize] = true;
            normals[i as usize] += n;
        }
    }
    let sign = if texture.sunken { -1.0 } else { 1.0 };
    let mean_scale = (scale.x + scale.y + scale.z) / 3.0;
    let mut moved = points.clone();
    for (i, p) in points.iter().enumerate() {
        if !(painted[i] && touched[i]) {
            continue;
        }
        let Some(n) = normals[i].try_normalize() else {
            continue;
        };
        let h = height(texture.pattern, *p * scale / texture.size_mm, n);
        moved[i] = *p + n * (sign * texture.depth_mm * h / mean_scale);
    }
    let mut out = Mesh {
        vertices: moved.iter().map(|p| p.to_array()).collect(),
        indices: Vec::with_capacity(pieces.len() * 3),
    };
    for piece in &pieces {
        out.indices.extend(piece.v);
    }
    Some(Textured {
        mesh: out,
        painted: faces_on,
    })
}

/// Splits `piece` at the midpoints found on its edges, keeping its winding.
fn split(piece: &Piece, mids: &HashMap<(u32, u32), u32>, out: &mut Vec<Piece>) {
    let mid = |k: usize| {
        let (a, b) = (piece.v[k], piece.v[(k + 1) % 3]);
        mids.get(&(a.min(b), a.max(b))).copied()
    };
    let m = [mid(0), mid(1), mid(2)];
    let half = |k: usize| {
        let (p, q) = (piece.bary[k], piece.bary[(k + 1) % 3]);
        [0, 1, 2].map(|i| (p[i] + q[i]) * 0.5)
    };
    let corner = |k: usize| (piece.v[k], piece.bary[k]);
    let mut push = |a: (u32, [f32; 3]), b: (u32, [f32; 3]), c: (u32, [f32; 3])| {
        out.push(Piece {
            v: [a.0, b.0, c.0],
            face: piece.face,
            bary: [a.1, b.1, c.1],
        });
    };
    match m {
        [None, None, None] => out.push(*piece),
        [Some(m0), Some(m1), Some(m2)] => {
            let (h0, h1, h2) = ((m0, half(0)), (m1, half(1)), (m2, half(2)));
            push(corner(0), h0, h2);
            push(h0, corner(1), h1);
            push(h2, h1, corner(2));
            push(h0, h1, h2);
        }
        _ => {
            // Rotate so the split edges come first, then fan.
            let count = m.iter().filter(|x| x.is_some()).count();
            let start = if count == 1 {
                m.iter().position(Option::is_some).unwrap_or(0)
            } else {
                // Two split edges: start at the edge after the unsplit one.
                (m.iter().position(Option::is_none).unwrap_or(0) + 1) % 3
            };
            let (k0, k1, k2) = (start, (start + 1) % 3, (start + 2) % 3);
            let h0 = (m[k0].unwrap_or(0), half(k0));
            if count == 1 {
                // Edge k0 split: two triangles from its midpoint to the far corner.
                push(corner(k0), h0, corner(k2));
                push(h0, corner(k1), corner(k2));
            } else {
                // Edges k0 and k1 split, k2 whole.
                let h1 = (m[k1].unwrap_or(0), half(k1));
                push(h0, corner(k1), h1);
                push(corner(k0), h0, h1);
                push(corner(k0), h1, corner(k2));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::box_mesh;
    use crate::paint::{Paint, SUPPORTS};

    fn top_painted(size: f32) -> (Mesh, Paint) {
        let mesh = box_mesh([0.0; 3], [size, size, size]);
        let mut paint = Paint::new(&mesh);
        let top: Vec<u32> = (0..12u32)
            .filter(|&f| {
                let t = &mesh.indices[f as usize * 3..f as usize * 3 + 3];
                t.iter().all(|&i| mesh.vertices[i as usize][2] > size - 0.01)
            })
            .collect();
        paint.fill(&mesh, &top, TEXTURE, TEXTURE);
        (mesh, paint)
    }

    #[test]
    fn a_textured_top_stays_closed_and_only_the_top_moves() {
        for pattern in Pattern::ALL {
            for sunken in [false, true] {
                let (mesh, paint) = top_painted(20.0);
                let texture = Texture {
                    pattern,
                    depth_mm: 0.5,
                    size_mm: 2.0,
                    sunken,
                };
                let out = apply(&mesh, &paint, &texture, Vec3::ONE).unwrap().mesh;
                let health = out.health();
                assert!(health.closed(), "{pattern:?} {sunken}: {health:?}");
                assert_eq!(health.flipped, 0);
                let (min, max) = out.bounds().unwrap();
                if sunken {
                    assert!((max[2] - 20.0).abs() < 1e-4 && min[2] > -1e-4);
                    // Something cut below the top somewhere.
                    assert!(out.vertices.iter().any(|v| v[2] < 19.8));
                } else {
                    assert!(max[2] > 20.2 && max[2] <= 20.5 + 1e-4, "{pattern:?} top {}", max[2]);
                }
                // The sides and bottom did not move.
                for v in &out.vertices {
                    assert!(v[0] >= -1e-4 && v[0] <= 20.0 + 1e-4 && v[1] >= -1e-4 && v[1] <= 20.0 + 1e-4);
                }
            }
        }
    }

    #[test]
    fn a_painted_dab_textures_only_inside_it() {
        let mesh = box_mesh([0.0; 3], [40.0, 40.0, 10.0]);
        let mut paint = Paint::new(&mesh);
        paint.brush(&mesh, Vec3::new(20.0, 20.0, 10.0), 6.0, TEXTURE, TEXTURE);
        let texture = Texture {
            pattern: Pattern::Bumps,
            depth_mm: 0.6,
            size_mm: 1.5,
            sunken: false,
        };
        let out = apply(&mesh, &paint, &texture, Vec3::ONE).unwrap().mesh;
        assert!(out.health().closed());
        for v in &out.vertices {
            if v[2] > 10.01 {
                let r = (v[0] - 20.0).hypot(v[1] - 20.0);
                assert!(r < 6.5, "raised point {r} mm out");
            }
        }
        assert!(out.vertices.iter().any(|v| v[2] > 10.4));
    }

    #[test]
    fn support_paint_alone_textures_nothing() {
        let mesh = box_mesh([0.0; 3], [10.0; 3]);
        let mut paint = Paint::new(&mesh);
        paint.brush(&mesh, Vec3::new(5.0, 5.0, 10.0), 3.0, SUPPORTS, crate::paint::BLOCK);
        assert!(apply(&mesh, &paint, &Texture::default(), Vec3::ONE).is_none());
    }

    #[test]
    fn a_scaled_model_keeps_the_printed_size_of_the_pattern() {
        let (mesh, paint) = top_painted(10.0);
        let texture = Texture {
            pattern: Pattern::Ribs,
            depth_mm: 0.5,
            size_mm: 2.0,
            sunken: false,
        };
        // Twice the size on the plate: in model units the ribs are half as
        // tall and half as far apart.
        let out = apply(&mesh, &paint, &texture, Vec3::splat(2.0)).unwrap().mesh;
        let (_, max) = out.bounds().unwrap();
        assert!((max[2] - 10.25).abs() < 0.02, "{}", max[2]);
    }
}
