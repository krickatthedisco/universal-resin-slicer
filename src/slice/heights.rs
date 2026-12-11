//! Variable layer height: where each layer's top goes.
//!
//! A layer prints as a slab with upright sides, so a sloped surface comes
//! out as steps. The step a layer `h` thick leaves on a face is `h · |n_z|`,
//! where `n_z` is the upward part of the face's unit normal: nothing on an
//! upright wall, the whole layer on a face that is nearly flat. Each face
//! asks for the thickest layer whose step stays within
//! [`PrintSettings::cusp_mm`], and every height of the print takes the
//! smallest ask among the faces that cross it. The asks are then eased so
//! the thickness changes by at most [`EASE`] mm per mm climbed, either way:
//! layers thin out before they reach a detail instead of in one jump.
//!
//! A flat face asks for a layer top at its own height instead, so ledges,
//! steps and lettering keep their height; the layers before one are evened
//! out to land on it.
//!
//! Supports and rafts do not steer: a tree's slanted branches would thin
//! every layer they cross. The bottom and transition layers keep the base
//! height their exposure was set for.

use super::Solid;
use crate::printer::PrintSettings;
use rayon::prelude::*;
use std::collections::HashMap;

/// Every variable layer is a whole number of these, in mm. Five microns is
/// two or four microsteps of common Z screws, and keeps every top on a round
/// micron.
pub const STEP_MM: f32 = 0.005;
/// How fast the thickness may change, in mm of thickness per mm climbed.
const EASE: f32 = 0.25;
/// Flat faces with less area than this, in mm², do not pin a layer top.
const FLAT_AREA_MM2: f32 = 0.25;
/// Triangles per parallel job when surveying the faces.
const JOB_TRIANGLES: usize = 32_768;

/// One layer's place, in mm above the bed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slab {
    pub top: f32,
    pub thickness: f32,
    /// The plane the layer's outline is cut on: the middle of the slab.
    pub sample: f32,
}

/// The layers of a print `max_z` mm tall: all `layer_mm` thick, or with
/// variable layers on, the bottom and transition layers at `layer_mm` and
/// the rest from the model's slopes.
pub fn plan(solids: &[Solid], settings: &PrintSettings, max_z: f32) -> Vec<Slab> {
    let h = settings.layer_mm;
    let count = ((max_z / h).ceil() as u32).max(1);
    let uniform = |n: u32| -> Vec<Slab> {
        (0..n)
            .map(|i| Slab {
                top: (i as f32 + 1.0) * h,
                thickness: h,
                sample: (i as f32 + 0.5) * h,
            })
            .collect()
    };
    let fixed = settings.bottom_layers + settings.transition_layers;
    if !settings.variable_layers || fixed >= count {
        return uniform(count);
    }
    let base = fixed as f32 * h;
    let mut slabs = uniform(fixed);
    let mut below = base;
    for (top, units) in variable_tops(solids, settings, base, max_z) {
        slabs.push(Slab {
            top,
            thickness: units as f32 * STEP_MM,
            sample: (below + top) * 0.5,
        });
        below = top;
    }
    slabs
}

/// The tops above `base` and each layer's thickness in [`STEP_MM`]s.
fn variable_tops(
    solids: &[Solid],
    settings: &PrintSettings,
    base: f32,
    max_z: f32,
) -> Vec<(f32, u32)> {
    let units = |mm: f32| (mm / STEP_MM).round().max(0.0) as u32;
    let lo = units(settings.min_layer_mm).max(2);
    let hi = units(settings.max_layer_mm).max(lo);
    // Grid steps from `base` to the top; a hair under a whole step is
    // rounding, not another layer.
    let total = (((max_z - base) / STEP_MM) - 1e-3).ceil().max(1.0) as u32;
    let bins = (total + hi) as usize;
    let Survey { mut need, flats } = survey(solids, settings.cusp_mm(), base, bins, lo, hi);
    ease(&mut need, units(settings.layer_mm).max(1) as f32);
    let mut flats: Vec<u32> = flats
        .into_iter()
        .filter(|&(_, area)| area >= FLAT_AREA_MM2)
        .map(|(z, _)| ((z - base) / STEP_MM).round())
        .filter(|&u| u > 0.0 && u < total as f32)
        .map(|u| u as u32)
        .collect();
    flats.sort_unstable();
    flats.dedup();

    let mut out = Vec::new();
    let mut at = 0u32;
    let mut next = 0usize;
    while at < total {
        let allowed = thickest(&need, at, lo, hi);
        let take = loop {
            while next < flats.len() && flats[next] <= at {
                next += 1;
            }
            let (target, top) = match flats.get(next) {
                Some(&u) => (u, false),
                None => (total, true),
            };
            let d = target - at;
            if d < lo {
                if top {
                    // The last layer may run past the top, as a stack of
                    // even layers does.
                    break lo;
                }
                // Too close to land on without a layer under the minimum.
                next += 1;
                continue;
            }
            // Even layers that land on the target, none past `allowed`.
            let n = d.div_ceil(allowed);
            let even = d.div_ceil(n);
            break if even >= lo {
                even
            } else if n > 1 {
                d.div_ceil(n - 1).min(hi)
            } else {
                d
            };
        };
        at += take;
        out.push((base + at as f32 * STEP_MM, take));
    }
    out
}

/// The thickest layer starting `at` that every bin it spans allows.
fn thickest(need: &[f32], at: u32, lo: u32, hi: u32) -> u32 {
    let mut best = lo;
    let mut least = f32::MAX;
    for k in 1..=hi {
        least = least.min(
            need.get((at + k - 1) as usize)
                .copied()
                .unwrap_or(hi as f32),
        );
        if k as f32 <= least + 1e-3 {
            best = k;
        } else {
            break;
        }
    }
    best.max(lo)
}

/// Limit how fast the asks change, both ways, starting from the base layer
/// height `start` (in steps) at the bottom.
fn ease(need: &mut [f32], start: f32) {
    let Some(first) = need.first_mut() else {
        return;
    };
    *first = first.min(start + EASE);
    for i in 1..need.len() {
        need[i] = need[i].min(need[i - 1] + EASE);
    }
    for i in (0..need.len() - 1).rev() {
        need[i] = need[i].min(need[i + 1] + EASE);
    }
}

/// What the model's faces ask for.
struct Survey {
    /// The thickest layer each bin of [`STEP_MM`] above the base allows,
    /// in steps.
    need: Vec<f32>,
    /// Flat faces: height in mm and area in mm².
    flats: Vec<(f32, f32)>,
}

fn survey(solids: &[Solid], cusp: f32, base: f32, bins: usize, lo: u32, hi: u32) -> Survey {
    let jobs: Vec<(&Solid, &[u32])> = solids
        .iter()
        .filter(|s| !s.support)
        .flat_map(|s| {
            s.indices
                .chunks(JOB_TRIANGLES * 3)
                .map(move |tris| (s, tris))
        })
        .collect();
    let parts: Vec<Part> = jobs
        .par_iter()
        .map(|&(solid, tris)| survey_part(solid, tris, cusp, base, bins, lo as f32, hi as f32))
        .collect();
    let mut need = vec![hi as f32; bins];
    let mut flats: HashMap<i64, f32> = HashMap::new();
    for part in parts {
        for (slot, &want) in need[part.first..].iter_mut().zip(&part.need) {
            *slot = slot.min(want);
        }
        for (micron, area) in part.flats {
            *flats.entry(micron).or_default() += area;
        }
    }
    Survey {
        need,
        flats: flats
            .into_iter()
            .map(|(micron, area)| (micron as f32 / 1000.0, area))
            .collect(),
    }
}

/// One job's asks, for the bins from `first` on.
struct Part {
    first: usize,
    need: Vec<f32>,
    flats: HashMap<i64, f32>,
}

fn survey_part(
    solid: &Solid,
    tris: &[u32],
    cusp: f32,
    base: f32,
    bins: usize,
    lo: f32,
    hi: f32,
) -> Part {
    let v = &solid.vertices;
    let mut asks: Vec<(usize, usize, f32)> = Vec::new();
    let mut flats: HashMap<i64, f32> = HashMap::new();
    for t in tris.chunks_exact(3) {
        let (Some(a), Some(b), Some(c)) = (
            v.get(t[0] as usize),
            v.get(t[1] as usize),
            v.get(t[2] as usize),
        ) else {
            continue;
        };
        let zmin = a[2].min(b[2]).min(c[2]);
        let zmax = a[2].max(b[2]).max(c[2]);
        if !zmin.is_finite() || !zmax.is_finite() || zmax < base {
            continue;
        }
        let e1 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let e2 = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let n = [
            e1[1] * e2[2] - e1[2] * e2[1],
            e1[2] * e2[0] - e1[0] * e2[2],
            e1[0] * e2[1] - e1[1] * e2[0],
        ];
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        if !len.is_finite() || len <= 1e-12 {
            continue;
        }
        let nz = (n[2] / len).abs();
        if zmax - zmin < 1e-3 {
            if nz > 0.999 {
                let micron = ((zmin + zmax) * 500.0).round() as i64;
                *flats.entry(micron).or_default() += len * 0.5;
            }
            continue;
        }
        if nz < 1e-4 {
            continue;
        }
        let want = cusp / nz / STEP_MM;
        if want >= hi {
            continue;
        }
        let b0 = ((zmin - base) / STEP_MM).floor().max(0.0) as usize;
        let b1 = (((zmax - base) / STEP_MM).floor().max(0.0) as usize).min(bins - 1);
        if b0 <= b1 {
            asks.push((b0, b1, want.max(lo)));
        }
    }
    let first = asks.iter().map(|a| a.0).min().unwrap_or(0);
    let last = asks.iter().map(|a| a.1).max().unwrap_or(0);
    let mut need = if asks.is_empty() {
        Vec::new()
    } else {
        vec![hi; last - first + 1]
    };
    for (b0, b1, want) in asks {
        for slot in &mut need[b0 - first..=b1 - first] {
            *slot = slot.min(want);
        }
    }
    Part { first, need, flats }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::Mesh;
    use crate::shapes::{cube, uv_sphere};

    fn solid(mesh: Mesh) -> Solid {
        Solid {
            vertices: mesh.vertices,
            indices: mesh.indices,
            hollow: None,
            negative: false,
            watertight: true,
            support: false,
        }
    }

    fn settings() -> PrintSettings {
        PrintSettings {
            layer_mm: 0.05,
            bottom_layers: 4,
            transition_layers: 0,
            variable_layers: true,
            min_layer_mm: 0.02,
            max_layer_mm: 0.1,
            layer_detail: 0.5,
            ..PrintSettings::default()
        }
    }

    fn check(slabs: &[Slab], max_z: f32) {
        let mut below = 0.0f32;
        for (i, s) in slabs.iter().enumerate() {
            assert!(
                s.top > below,
                "layer {i} does not rise: {} after {below}",
                s.top
            );
            assert!(
                (s.top - below - s.thickness).abs() < 1e-4,
                "layer {i}: top {} below {below} thickness {}",
                s.top,
                s.thickness
            );
            assert!(s.sample > below && s.sample < s.top);
            below = s.top;
        }
        assert!(
            below >= max_z - 1e-4,
            "the last top {below} is under {max_z}"
        );
    }

    #[test]
    fn off_stacks_even_layers() {
        let mut s = settings();
        s.variable_layers = false;
        let slabs = plan(&[solid(cube(10.0))], &s, 10.0);
        assert_eq!(slabs.len(), 200);
        assert!(slabs.iter().all(|l| l.thickness == 0.05));
        assert_eq!(slabs[7].sample, 7.5 * 0.05);
        check(&slabs, 10.0);
    }

    #[test]
    fn upright_walls_take_the_thickest_layers() {
        let s = settings();
        let slabs = plan(&[solid(cube(10.0))], &s, 10.0);
        check(&slabs, 10.0);
        // Four bottom layers, an easy climb from 0.05 to 0.10, then 0.10.
        assert!(slabs[..4].iter().all(|l| l.thickness == 0.05));
        // The last ones even out to land on the top: 0.095 mm, not a sliver.
        let thick = slabs.iter().filter(|l| l.thickness >= 0.0949).count();
        assert!(thick > 90, "only {thick} layers of 0.095 mm or more");
        assert!(slabs.len() < 115, "{} layers", slabs.len());
        // Never more than the ease allows from one layer to the next, but
        // for the last few that even out to land on the top.
        for w in slabs[4..slabs.len() - 3].windows(2) {
            assert!((w[1].thickness - w[0].thickness).abs() <= 0.1 * EASE + 0.0051);
        }
    }

    #[test]
    fn a_dome_thins_toward_its_shallow_top() {
        let sphere = solid(uv_sphere([10.0, 10.0, 10.0], 10.0, 96, 48));
        // Halfway, no slope gets thinner layers than the layer height, and
        // the steep sides get thicker ones.
        let s = settings();
        let slabs = plan(std::slice::from_ref(&sphere), &s, 20.0);
        check(&slabs, 20.0);
        let at = |slabs: &[Slab], z: f32| slabs.iter().find(|l| l.top >= z).unwrap().thickness;
        assert!(at(&slabs, 10.0) > 0.09, "equator {}", at(&slabs, 10.0));
        let pole = at(&slabs, 19.9);
        // The last few even out to land on the top.
        assert!((0.0449..=0.0501).contains(&pole), "near the pole {pole}");
        assert!(
            slabs.len() < 400,
            "{} layers, more than 0.05 mm all the way",
            slabs.len()
        );
        // With more detail the top thins below the layer height.
        let fine = PrintSettings {
            layer_detail: 0.75,
            ..settings()
        };
        let slabs = plan(std::slice::from_ref(&sphere), &fine, 20.0);
        check(&slabs, 20.0);
        assert!(
            at(&slabs, 19.9) <= 0.0301,
            "near the pole {}",
            at(&slabs, 19.9)
        );
        assert!(at(&slabs, 15.0) < at(&slabs, 10.0));
        assert!(at(&slabs, 18.0) < at(&slabs, 15.0));
    }

    #[test]
    fn a_ledge_gets_a_layer_top_of_its_own() {
        let s = settings();
        // A 10 mm cube with a 5 mm cube on top whose top is off the grid of
        // even 0.1 mm layers.
        let mut mesh = cube(10.0);
        let mut top = cube(5.0);
        for v in &mut top.vertices {
            v[2] = v[2] * (3.333 / 5.0) + 10.0;
        }
        mesh.append(&top);
        let slabs = plan(&[solid(mesh)], &s, 13.333);
        check(&slabs, 13.333);
        for ledge in [10.0f32, 13.335] {
            assert!(
                slabs.iter().any(|l| (l.top - ledge).abs() < 0.0026),
                "no layer top at {ledge}"
            );
        }
    }

    #[test]
    fn supports_do_not_thin_the_layers() {
        let s = settings();
        let sphere = uv_sphere([10.0, 10.0, 10.0], 10.0, 64, 32);
        let mut support = solid(sphere.clone());
        support.support = true;
        let slabs = plan(&[solid(cube(20.0)), support], &s, 20.0);
        let thick = slabs.iter().filter(|l| l.thickness >= 0.0949).count();
        assert!(thick > 180, "only {thick} layers of 0.095 mm or more");
    }

    #[test]
    fn short_prints_keep_their_base_layers() {
        let s = settings();
        let slabs = plan(&[solid(cube(0.12))], &s, 0.12);
        assert_eq!(slabs.len(), 3);
        assert!(slabs.iter().all(|l| l.thickness == 0.05));
    }

    #[test]
    fn more_detail_means_more_layers() {
        let sphere = solid(uv_sphere([10.0, 10.0, 10.0], 10.0, 64, 32));
        let count = |detail: f32| {
            let s = PrintSettings {
                layer_detail: detail,
                ..settings()
            };
            plan(std::slice::from_ref(&sphere), &s, 20.0).len()
        };
        let (coarse, middle, fine) = (count(0.0), count(0.5), count(1.0));
        assert!(coarse < middle && middle < fine, "{coarse} {middle} {fine}");
        // No detail at all is the thickest layer everywhere it may be.
        assert!(coarse < 215, "{coarse}");
    }
}
