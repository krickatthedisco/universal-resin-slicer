//! Preview pictures for print files. Printers show these in their file list.
//!
//! The slicer draws the parts once, shaded, from the front right like the
//! window's first view, into a [`Picture`] cut close around them. Each writer
//! fits that picture into its own preview sizes over a dark ground, so a
//! square, wide or tall preview shows the parts as large as they fit.

use crate::slice::Solid;
use rayon::prelude::*;

/// Colour and coverage, premultiplied: a pixel the parts half cover holds
/// half their colour. Rows run top to bottom.
#[derive(Clone, Debug, Default)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<[u8; 4]>,
}

/// Longest side of the drawn picture, in pixels.
const SIDE: f32 = 1024.0;
/// Samples per pixel along each axis.
const SAMPLES: usize = 2;
/// Clear pixels round the parts, so their soft edge is not cut off.
const PAD: usize = 2;
/// Cured resin.
const RESIN: [f32; 3] = [238.0, 156.0, 44.0];
/// The ground at the top and at the bottom of a preview.
const GROUND_TOP: [f32; 3] = [46.0, 50.0, 58.0];
const GROUND_BOTTOM: [f32; 3] = [16.0, 17.0, 20.0];
/// Share of each side kept clear round the parts in a preview.
const MARGIN: f32 = 0.04;

type V3 = [f32; 3];

fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

/// `a·x + b·y + c·z`, as a unit vector.
fn blend(a: f32, x: V3, b: f32, y: V3, c: f32, z: V3) -> V3 {
    normalize([
        a * x[0] + b * y[0] + c * z[0],
        a * x[1] + b * y[1] + c * z[1],
        a * x[2] + b * y[2] + c * z[2],
    ])
}

fn normalize(a: V3) -> V3 {
    let len = dot(a, a).sqrt();
    if len > 0.0 {
        [a[0] / len, a[1] / len, a[2] / len]
    } else {
        a
    }
}

/// Unit vectors of the view: into the screen, to the right, and up.
struct View {
    ahead: V3,
    right: V3,
    up: V3,
}

impl View {
    /// The window's first view of the plate: 32° round from the front and
    /// 28° above it.
    fn front_right() -> Self {
        let (sin_yaw, cos_yaw) = 32f32.to_radians().sin_cos();
        let (sin_pitch, cos_pitch) = 28f32.to_radians().sin_cos();
        let ahead = [-cos_pitch * sin_yaw, cos_pitch * cos_yaw, -sin_pitch];
        let right = [cos_yaw, sin_yaw, 0.0];
        let up = cross(right, ahead);
        Self { ahead, right, up }
    }
}

/// A key light from the upper left, a weak fill from the right, and a
/// highlight of the key.
struct Lights {
    eye: V3,
    key: V3,
    fill: V3,
    half: V3,
}

impl Lights {
    fn new(view: &View) -> Self {
        let eye = [-view.ahead[0], -view.ahead[1], -view.ahead[2]];
        let key = blend(-0.6, view.right, 0.7, view.up, 0.8, eye);
        let fill = blend(0.7, view.right, -0.1, view.up, 0.7, eye);
        let half = blend(1.0, key, 1.0, eye, 0.0, eye);
        Self {
            eye,
            key,
            fill,
            half,
        }
    }

    /// The colour of a face with normal `n`, lit on whichever side faces
    /// the eye.
    fn shade(&self, n: V3) -> [u8; 3] {
        let mut n = normalize(n);
        if dot(n, self.eye) < 0.0 {
            n = [-n[0], -n[1], -n[2]];
        }
        let diffuse = 0.24 + 0.7 * dot(n, self.key).max(0.0) + 0.2 * dot(n, self.fill).max(0.0);
        let shine = 0.3 * dot(n, self.half).max(0.0).powi(24);
        let channel = |c: usize| {
            (RESIN[c] * diffuse + 255.0 * shine)
                .round()
                .clamp(0.0, 255.0) as u8
        };
        [channel(0), channel(1), channel(2)]
    }
}

/// Raster rows one worker fills at a time.
const BAND: usize = 32;

/// Draw every solid that prints (the cutters are left out) as one picture.
/// Empty when there is nothing to draw.
pub fn render(solids: &[Solid]) -> Picture {
    let view = View::front_right();
    let parts: Vec<&Solid> = solids
        .iter()
        .filter(|s| !s.negative && s.indices.len() >= 3)
        .collect();
    let (lo, hi) = parts
        .par_iter()
        .map(|solid| {
            let mut lo = [f32::MAX; 2];
            let mut hi = [f32::MIN; 2];
            for &v in &solid.vertices {
                let (x, y) = (dot(v, view.right), dot(v, view.up));
                if x.is_finite() && y.is_finite() {
                    lo = [lo[0].min(x), lo[1].min(y)];
                    hi = [hi[0].max(x), hi[1].max(y)];
                }
            }
            (lo, hi)
        })
        .reduce(
            || ([f32::MAX; 2], [f32::MIN; 2]),
            |(alo, ahi), (blo, bhi)| {
                (
                    [alo[0].min(blo[0]), alo[1].min(blo[1])],
                    [ahi[0].max(bhi[0]), ahi[1].max(bhi[1])],
                )
            },
        );
    let extent = (hi[0] - lo[0]).max(hi[1] - lo[1]);
    if !(extent > 1e-6 && extent.is_finite()) {
        return Picture::default();
    }
    let scale = SIDE / extent;
    // Less a hair, so the longest side is exactly `SIDE` despite rounding.
    let width = ((hi[0] - lo[0]) * scale - 1e-3).ceil().max(1.0) as usize + 2 * PAD;
    let height = ((hi[1] - lo[1]) * scale - 1e-3).ceil().max(1.0) as usize + 2 * PAD;
    let fine = scale * SAMPLES as f32;
    let pad = (PAD * SAMPLES) as f32;
    let lights = Lights::new(&view);
    let meshes: Vec<Projected> = parts
        .par_iter()
        .map(|solid| {
            let place = |v: V3| {
                [
                    (dot(v, view.right) - lo[0]) * fine + pad,
                    (hi[1] - dot(v, view.up)) * fine + pad,
                    dot(v, view.ahead),
                ]
            };
            Projected::new(solid, &lights, place)
        })
        .collect();
    let (rw, rh) = (width * SAMPLES, height * SAMPLES);
    let mut depth = vec![f32::INFINITY; rw * rh];
    let mut color = vec![[0u8; 3]; rw * rh];
    depth
        .par_chunks_mut(BAND * rw)
        .zip(color.par_chunks_mut(BAND * rw))
        .enumerate()
        .for_each(|(band, (depth, color))| {
            let mut tile = Tile {
                width: rw,
                top: band * BAND,
                rows: depth.len() / rw,
                depth,
                color,
            };
            for mesh in &meshes {
                for (tri, face) in mesh.indices.chunks_exact(3).zip(&mesh.faces) {
                    if let Some(face) = face {
                        let corner = |k: usize| mesh.points[tri[k] as usize];
                        tile.fill([corner(0), corner(1), corner(2)], *face);
                    }
                }
            }
        });
    resolve(&depth, &color, rw, width, height, 8.0 / fine)
}

/// A solid's corners on the raster (x, y, depth) and the colour of each
/// face. `None` for a face that cannot be seen: turned away from the eye on
/// a closed solid, or naming a corner that is not there.
struct Projected<'a> {
    points: Vec<[f32; 3]>,
    indices: &'a [u32],
    faces: Vec<Option<[u8; 3]>>,
}

impl<'a> Projected<'a> {
    fn new(solid: &'a Solid, lights: &Lights, place: impl Fn(V3) -> [f32; 3]) -> Self {
        let faces = solid
            .indices
            .chunks_exact(3)
            .map(|tri| {
                let corner = |k: usize| solid.vertices.get(tri[k] as usize).copied();
                let (Some(a), Some(b), Some(c)) = (corner(0), corner(1), corner(2)) else {
                    return None;
                };
                let n = cross(sub(b, a), sub(c, a));
                if solid.watertight && dot(n, lights.eye) <= 0.0 {
                    return None;
                }
                Some(lights.shade(n))
            })
            .collect();
        Self {
            points: solid.vertices.iter().map(|&v| place(v)).collect(),
            indices: &solid.indices,
            faces,
        }
    }
}

/// A band of raster rows: depth and colour at `SAMPLES`² points per picture
/// pixel, from row `top` on.
struct Tile<'a> {
    width: usize,
    top: usize,
    rows: usize,
    depth: &'a mut [f32],
    color: &'a mut [[u8; 3]],
}

impl Tile<'_> {
    /// The part of one triangle that falls in this band, filled row by row
    /// across the span where it covers pixel centres, so a long thin face
    /// costs its length, not its bounding box. Each edge is evaluated from
    /// its own two ends, lower one first, so faces that share an edge get
    /// the very same crossing on every row and leave no pinholes.
    fn fill(&mut self, [a, b, c]: [[f32; 3]; 3], color: [u8; 3]) {
        if [a, b, c].iter().flatten().any(|v| !v.is_finite()) {
            return;
        }
        let mut v = [a, b, c];
        v.sort_by(|p, q| p[1].total_cmp(&q[1]).then(p[0].total_cmp(&q[0])));
        let [v0, v1, v2] = v;
        let first = (v0[1] - 0.5).ceil().max(self.top as f32);
        let last = (v2[1] - 0.5)
            .floor()
            .min((self.top + self.rows) as f32 - 1.0);
        if first > last || v0[1] == v2[1] {
            return;
        }
        let (long, low, high) = (Edge::new(v0, v2), Edge::new(v0, v1), Edge::new(v1, v2));
        let rightmost = self.width as f32 - 1.0;
        for py in first as usize..=last as usize {
            let fy = py as f32 + 0.5;
            let long = long.at(fy);
            let short = if fy < v1[1] {
                low.at(fy)
            } else if v1[1] < v2[1] {
                high.at(fy)
            } else {
                // A flat top: the row runs along that edge.
                (v1[0], v1[2])
            };
            let ((x0, z0), (x1, z1)) = if long.0 <= short.0 {
                (long, short)
            } else {
                (short, long)
            };
            let (p0, p1) = (
                (x0 - 0.5).ceil().max(0.0),
                (x1 - 0.5).floor().min(rightmost),
            );
            if p0 > p1 {
                continue;
            }
            let slope = if x1 > x0 { (z1 - z0) / (x1 - x0) } else { 0.0 };
            let row = (py - self.top) * self.width;
            for px in p0 as usize..=p1 as usize {
                let d = z0 + (px as f32 + 0.5 - x0) * slope;
                let i = row + px;
                if d < self.depth[i] {
                    self.depth[i] = d;
                    self.color[i] = color;
                }
            }
        }
    }
}

/// A triangle edge from its lower end `p` up to `q`, as steps per unit of
/// height. Faces that share the edge build it from the same two ends.
struct Edge {
    p: [f32; 3],
    dx: f32,
    dz: f32,
}

impl Edge {
    fn new(p: [f32; 3], q: [f32; 3]) -> Self {
        let inv = 1.0 / (q[1] - p[1]);
        Edge {
            p,
            dx: (q[0] - p[0]) * inv,
            dz: (q[2] - p[2]) * inv,
        }
    }

    /// Where the edge crosses row height `y`, and its depth there.
    fn at(&self, y: f32) -> (f32, f32) {
        let t = y - self.p[1];
        (self.p[0] + self.dx * t, self.p[2] + self.dz * t)
    }
}

/// Average the raster samples into a `width`×`height` picture. Far parts
/// are a little darker, and a line darkens wherever the depth jumps by more
/// than `jump`, so a part in front of another stands out.
fn resolve(
    depth: &[f32],
    color: &[[u8; 3]],
    raster_width: usize,
    width: usize,
    height: usize,
    jump: f32,
) -> Picture {
    let raster_height = depth.len() / raster_width.max(1);
    let (near, far) = depth
        .par_iter()
        .filter(|d| d.is_finite())
        .fold(
            || (f32::MAX, f32::MIN),
            |(near, far), &d| (near.min(d), far.max(d)),
        )
        .reduce(|| (f32::MAX, f32::MIN), |a, b| (a.0.min(b.0), a.1.max(b.1)));
    let span = (far - near).max(1e-6);
    let depth_at = |x: usize, y: usize| {
        if x < raster_width && y < raster_height {
            depth[y * raster_width + x]
        } else {
            f32::INFINITY
        }
    };
    let n = (SAMPLES * SAMPLES) as f32;
    let mut rgba = vec![[0u8; 4]; width * height];
    rgba.par_chunks_mut(width.max(1))
        .enumerate()
        .for_each(|(fy, line)| {
            for (fx, out) in line.iter_mut().enumerate() {
                let mut sum = [0.0f32; 3];
                let mut covered = 0.0;
                for sy in 0..SAMPLES {
                    for sx in 0..SAMPLES {
                        let (x, y) = (fx * SAMPLES + sx, fy * SAMPLES + sy);
                        let d = depth_at(x, y);
                        if !d.is_finite() {
                            continue;
                        }
                        covered += 1.0;
                        let mut k = 1.0 - 0.25 * (d - near) / span;
                        let edge = [
                            depth_at(x.wrapping_sub(1), y),
                            depth_at(x + 1, y),
                            depth_at(x, y.wrapping_sub(1)),
                            depth_at(x, y + 1),
                        ]
                        .iter()
                        .any(|e| e.is_finite() && (e - d).abs() > jump);
                        if edge {
                            k *= 0.55;
                        }
                        for (s, c) in sum.iter_mut().zip(color[y * raster_width + x]) {
                            *s += c as f32 * k;
                        }
                    }
                }
                let channel = |v: f32| (v / n).round().clamp(0.0, 255.0) as u8;
                *out = [
                    channel(sum[0]),
                    channel(sum[1]),
                    channel(sum[2]),
                    channel(covered * 255.0),
                ];
            }
        });
    Picture {
        width: width as u32,
        height: height as u32,
        rgba,
    }
}

impl Picture {
    /// One colour everywhere: for tests and for files that need a picture
    /// before anything is drawn.
    pub fn filled(width: u32, height: u32, rgba: [u8; 4]) -> Self {
        Self {
            width,
            height,
            rgba: vec![rgba; (width * height) as usize],
        }
    }

    /// The picture fitted into `width`×`height` over the dark ground, as large
    /// as it goes with a small margin, keeping its shape.
    pub fn fit(&self, width: u32, height: u32) -> Vec<[u8; 3]> {
        let (dw, dh) = (width as usize, height as usize);
        let mut out = Vec::with_capacity(dw * dh);
        for y in 0..dh {
            let ground = ground(y, dh);
            out.extend(std::iter::repeat_n(ground, dw));
        }
        let (sw, sh) = (self.width as usize, self.height as usize);
        if sw == 0 || sh == 0 || dw == 0 || dh == 0 || self.rgba.len() < sw * sh {
            return out;
        }
        let room = 1.0 - 2.0 * MARGIN;
        let scale = (dw as f32 * room / sw as f32).min(dh as f32 * room / sh as f32);
        let cols = taps(dw, sw, scale, (dw as f32 - sw as f32 * scale) * 0.5);
        let rows = taps(dh, sh, scale, (dh as f32 - sh as f32 * scale) * 0.5);
        let mut across = vec![[0.0f32; 4]; sh * dw];
        for (y, line) in across.chunks_exact_mut(dw).enumerate() {
            let src = &self.rgba[y * sw..(y + 1) * sw];
            for (acc, taps) in line.iter_mut().zip(&cols) {
                for &(i, w) in taps {
                    for (a, &v) in acc.iter_mut().zip(&src[i]) {
                        *a += w * v as f32;
                    }
                }
            }
        }
        for (y, taps) in rows.iter().enumerate() {
            if taps.is_empty() {
                continue;
            }
            for x in 0..dw {
                if cols[x].is_empty() {
                    continue;
                }
                let mut acc = [0.0f32; 4];
                for &(i, w) in taps {
                    for (a, v) in acc.iter_mut().zip(across[i * dw + x]) {
                        *a += w * v;
                    }
                }
                let clear = 1.0 - (acc[3] / 255.0).clamp(0.0, 1.0);
                let px = &mut out[y * dw + x];
                for c in 0..3 {
                    px[c] = (acc[c] + px[c] as f32 * clear).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
        out
    }
}

/// The ground colour of row `y` of `height`: lighter at the top.
fn ground(y: usize, height: usize) -> [u8; 3] {
    let t = (y as f32 + 0.5) / height.max(1) as f32;
    std::array::from_fn(|c| (GROUND_TOP[c] + (GROUND_BOTTOM[c] - GROUND_TOP[c]) * t).round() as u8)
}

/// For each of `dst` pixels along one axis, the source pixels it averages
/// and their weights. The source spans `src` pixels drawn `scale` times as
/// large, starting `offset` destination pixels in. A tent one destination
/// pixel wide when shrinking, one source pixel wide when growing. Weight
/// that falls outside the source counts as clear.
fn taps(dst: usize, src: usize, scale: f32, offset: f32) -> Vec<Vec<(usize, f32)>> {
    let radius = (1.0 / scale).max(1.0);
    (0..dst)
        .map(|d| {
            let center = (d as f32 + 0.5 - offset) / scale;
            let first = (center - radius - 0.5).floor() as isize;
            let last = (center + radius - 0.5).ceil() as isize;
            let mut total = 0.0;
            let mut taps = Vec::new();
            for i in first..=last {
                let w = 1.0 - ((i as f32 + 0.5 - center).abs() / radius);
                if w <= 0.0 {
                    continue;
                }
                total += w;
                if i >= 0 && (i as usize) < src {
                    taps.push((i as usize, w));
                }
            }
            if total > 0.0 {
                for tap in &mut taps {
                    tap.1 /= total;
                }
            }
            taps
        })
        .collect()
}

/// 5 bits red, 6 green, 5 blue.
pub fn rgb565([r, g, b]: [u8; 3]) -> u16 {
    ((r as u16 >> 3) << 11) | ((g as u16 >> 2) << 5) | (b as u16 >> 3)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cube(min: V3, size: f32) -> Solid {
        let mut vertices = Vec::new();
        for i in 0..8 {
            vertices.push([
                min[0] + size * (i & 1) as f32,
                min[1] + size * ((i >> 1) & 1) as f32,
                min[2] + size * ((i >> 2) & 1) as f32,
            ]);
        }
        let faces = [
            [0, 2, 3, 1],
            [4, 5, 7, 6],
            [0, 1, 5, 4],
            [2, 6, 7, 3],
            [0, 4, 6, 2],
            [1, 3, 7, 5],
        ];
        let mut indices = Vec::new();
        for [a, b, c, d] in faces {
            indices.extend_from_slice(&[a, b, c, a, c, d]);
        }
        Solid {
            vertices,
            indices,
            hollow: None,
            negative: false,
            watertight: true,
            support: false,
        }
    }

    fn at(p: &Picture, x: u32, y: u32) -> [u8; 4] {
        p.rgba[(y * p.width + x) as usize]
    }

    #[test]
    fn a_cube_shows_three_shaded_faces_and_a_clear_ground() {
        let p = render(&[cube([0.0; 3], 10.0)]);
        assert_eq!(p.width.max(p.height), SIDE as u32 + 2 * PAD as u32);
        assert_eq!(at(&p, 0, 0)[3], 0, "corners stay clear");
        assert_eq!(at(&p, p.width - 1, p.height - 1)[3], 0);
        // From the front right and above: the top in the upper middle, the
        // front face lower left, the right face lower right.
        let top = at(&p, p.width / 2, p.height / 6);
        let front = at(&p, p.width * 3 / 10, p.height * 2 / 3);
        let side = at(&p, p.width * 8 / 10, p.height * 2 / 3);
        for face in [top, front, side] {
            assert_eq!(face[3], 255, "{face:?}");
        }
        assert!(top != front && front != side && top != side);
        // The key light comes from above: the top is the brightest.
        let luma = |c: [u8; 4]| c[0] as u32 + c[1] as u32 + c[2] as u32;
        assert!(luma(top) > luma(front) && luma(top) > luma(side));
    }

    #[test]
    fn cutters_are_left_out_and_nothing_draws_nothing() {
        let mut cutter = cube([0.0; 3], 10.0);
        cutter.negative = true;
        assert_eq!(render(&[cutter]).width, 0);
        assert_eq!(render(&[]).width, 0);
        let blank = Picture::default().fit(20, 10);
        assert_eq!(blank.len(), 200);
        assert_eq!(blank[0], ground(0, 10));
        assert_eq!(blank[199], ground(9, 10));
    }

    #[test]
    fn a_part_in_front_of_another_is_outlined() {
        // A small cube right in front of a big one: along the small cube's
        // outline the depth jumps, and that ring is darker than its middle.
        let big = cube([0.0, 20.0, 0.0], 20.0);
        let small = cube([12.0, 8.0, 6.0], 6.0);
        let both = render(&[big.clone(), small]);
        let alone = render(&[big]);
        assert_eq!((both.width, both.height), (alone.width, alone.height));
        let darker = both
            .rgba
            .iter()
            .zip(&alone.rgba)
            .filter(|(a, b)| a[3] == 255 && b[3] == 255 && a[0] as i32 + 40 < b[0] as i32)
            .count();
        assert!(darker > 100, "{darker}");
    }

    #[test]
    fn fitting_keeps_the_shape_and_letterboxes_onto_the_ground() {
        let amber = [200, 120, 30, 255];
        let wide = Picture::filled(40, 20, amber);
        let out = wide.fit(100, 100);
        // Fitted 92 wide and 46 tall, centred: rows 27..73 hold the picture.
        assert_eq!(out[0], ground(0, 100));
        assert_eq!(out[10 * 100 + 50], ground(10, 100));
        assert_eq!(out[50 * 100 + 50], [200, 120, 30]);
        assert_eq!(out[50 * 100 + 1], ground(50, 100), "margin at the side");
        assert_eq!(out[50 * 100 + 5], [200, 120, 30]);
        // A clear picture leaves the ground alone; half cover blends.
        let half = Picture::filled(10, 10, [100, 60, 15, 128]).fit(10, 10);
        let g = ground(5, 10);
        let blend = |c: u8, g: u8| (c as f32 + g as f32 * (1.0 - 128.0 / 255.0)).round() as u8;
        assert_eq!(
            half[55],
            [blend(100, g[0]), blend(60, g[1]), blend(15, g[2])]
        );
        // Shrinking a striped picture averages it instead of skipping rows.
        let mut stripes = Picture::filled(100, 100, [0, 0, 0, 0]);
        for y in (0..100).step_by(2) {
            for x in 0..100 {
                stripes.rgba[y * 100 + x] = [255, 255, 255, 255];
            }
        }
        let small = stripes.fit(25, 25);
        let mid = small[12 * 25 + 12];
        assert!((120..=170).contains(&mid[0]), "{mid:?}");
    }

    #[test]
    fn rgb565_packs_channels_high_to_low() {
        assert_eq!(rgb565([255, 0, 0]), 0xF800);
        assert_eq!(rgb565([0, 255, 0]), 0x07E0);
        assert_eq!(rgb565([0, 0, 255]), 0x001F);
    }
}
