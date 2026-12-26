//! Models that cure for their own time on shared layers: an exposure test,
//! or a model that wants more or less light than the rest of the plate.
//!
//! Each group of solids is sliced on its own, on the same layer heights.
//! Every normal layer is then cured in steps. The first step lights every
//! group's pixels for the shortest of their times; each later step lights
//! only the groups that want longer, for the difference. A pixel so gets
//! its own group's time in all, the way a printer's own exposure test
//! switches areas off one after another.
//!
//! The steps share the layer's height. The first and the last step of a
//! layer carry its lift and the steps between stay put, so a file that
//! lifts after a layer and one that lifts before it both peel between
//! layers, with at most one more lift inside a layer. Bottom and
//! transition layers are shared, so every model sticks to the plate alike.

use super::{Drain, Layer, Request, Shrink, Slice, Solid, apply_dynamic_lift, rle_runs, slice};
use crate::open::Runs;
use crate::printer::{Machine, PrintSettings};
use rayon::prelude::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32};

/// Solids that cure for one time.
#[derive(Clone, Debug)]
pub struct Group {
    pub solids: Vec<Solid>,
    /// Their normal exposure in seconds; `None` keeps the plate's.
    pub exposure_s: Option<f32>,
}

/// Times closer than this are one time: too little light to matter, and
/// too short a step for a printer to keep.
pub(crate) const SAME_S: f32 = 0.02;

/// The shortest and longest own exposure Amber takes.
pub const OWN_EXPOSURE_S: std::ops::RangeInclusive<f32> = 0.1..=300.0;

/// A model's own time as the slicer uses it: `None` for the plate's.
fn own_time(exposure_s: Option<f32>, plate_s: f32) -> Option<f32> {
    let t = exposure_s.filter(|t| t.is_finite() && *t > 0.0)?;
    let t = t.clamp(*OWN_EXPOSURE_S.start(), *OWN_EXPOSURE_S.end());
    ((t - plate_s).abs() > SAME_S).then_some(t)
}

/// The groups with solids, those with one time merged, the plate's first
/// and the rest from short to long.
fn merge(groups: Vec<Group>, s: &PrintSettings) -> Vec<Group> {
    let mut out: Vec<Group> = Vec::new();
    for group in groups {
        if group.solids.is_empty() {
            continue;
        }
        let time = own_time(group.exposure_s, s.exposure_s);
        let same = out.iter_mut().find(|g| match (g.exposure_s, time) {
            (None, None) => true,
            (Some(a), Some(b)) => (a - b).abs() <= SAME_S,
            _ => false,
        });
        match same {
            Some(g) => g.solids.extend(group.solids),
            None => out.push(Group {
                solids: group.solids,
                exposure_s: time,
            }),
        }
    }
    out.sort_by(|a, b| match (a.exposure_s, b.exposure_s) {
        (None, None) => std::cmp::Ordering::Equal,
        (None, Some(_)) => std::cmp::Ordering::Less,
        (Some(_), None) => std::cmp::Ordering::Greater,
        (Some(a), Some(b)) => a.total_cmp(&b),
    });
    out
}

/// The separate normal exposures a plate of `groups` cures for, short to
/// long: one means every layer cures in one go.
pub fn times(groups: &[Group], settings: &PrintSettings) -> Vec<f32> {
    let s = settings.sanitized();
    let mut times: Vec<f32> = groups
        .iter()
        .filter(|g| !g.solids.is_empty())
        .map(|g| own_time(g.exposure_s, s.exposure_s).unwrap_or(s.exposure_s))
        .collect();
    times.sort_by(f32::total_cmp);
    times.dedup_by(|a, b| (*a - *b).abs() <= SAME_S);
    times
}

/// Slices `groups`, each cured for its own normal time. One group, or
/// groups that all keep the plate's time, slice as usual. Several times
/// need one layer height all the way up, so variable layers are left off.
pub fn slice_groups(
    groups: Vec<Group>,
    drains: &[Drain],
    machine: Machine,
    settings: &PrintSettings,
    cancel: Option<Arc<AtomicBool>>,
    progress: Option<Arc<AtomicU32>>,
) -> Result<Slice, String> {
    let s = settings.sanitized();
    let mut groups = merge(groups, &s);
    if groups.is_empty() {
        return Err("Nothing to slice".into());
    }
    if groups.len() == 1 {
        let one = groups.remove(0);
        let mut own = s.clone();
        if let Some(t) = one.exposure_s {
            own.exposure_s = t;
        }
        return slice(Request {
            solids: &one.solids,
            drains,
            machine,
            settings: &own,
            cancel,
            progress,
        });
    }

    // Shrink compensation scales about the middle of everything on the
    // plate, as one slice would, and then stays out of the way.
    let all: Vec<Solid> = groups.iter().flat_map(|g| g.solids.clone()).collect();
    let shrink = Shrink::of(&all, &s);
    let moved = shrink.map(|k| k.drains(drains));
    let drains = moved.as_deref().unwrap_or(drains);
    if let Some(shrink) = shrink {
        let mut it = shrink.solids(&all).into_iter();
        for group in &mut groups {
            let n = group.solids.len();
            group.solids = it.by_ref().take(n).collect();
        }
    }
    let mut each = s.clone();
    each.variable_layers = false;
    each.dynamic_lift = false;
    each.shrink_xy_pct = 0.0;
    each.shrink_z_pct = 0.0;

    let mut parts = Vec::with_capacity(groups.len());
    for group in &groups {
        let part = slice(Request {
            solids: &group.solids,
            drains,
            machine,
            settings: &each,
            cancel: cancel.clone(),
            progress: progress.clone(),
        });
        match part {
            Ok(part) => parts.push((part, group.exposure_s.unwrap_or(s.exposure_s))),
            // A group below the bed or with nothing to cure adds nothing.
            Err(err) if err.starts_with("The slice produced no exposed pixels") => {}
            Err(err) => return Err(err),
        }
    }
    if parts.is_empty() {
        return Err(
            "No lit pixels · the mesh may be below the bed or inside out · try Flip normals".into(),
        );
    }
    let solids: Vec<Solid> = groups.into_iter().flat_map(|g| g.solids).collect();
    let mut sliced = stack(parts, &s, &solids);
    if s.variable_layers {
        sliced.warnings.push(
            "Variable layers off · models with their own exposure print at one layer height".into(),
        );
    }
    Ok(sliced)
}

/// One slice from `parts`, each part sliced on the same layer heights and
/// cured for its time.
fn stack(parts: Vec<(Slice, f32)>, s: &PrintSettings, solids: &[Solid]) -> Slice {
    let (width, height) = (parts[0].0.width, parts[0].0.height);
    let total = width as usize * height as usize;
    let count = parts.iter().map(|(p, _)| p.layers.len()).max().unwrap_or(0);
    let shared = (s.bottom_layers + s.transition_layers) as usize;

    // Every part's pixels together, one layer per height.
    let mut whole: Vec<Layer> = (0..count)
        .into_par_iter()
        .map(|i| {
            let here: Vec<&Layer> = parts.iter().filter_map(|(p, _)| p.layers.get(i)).collect();
            let first = here[0];
            let pixels = union(here.iter().map(|l| l.rle.as_slice()), total);
            Layer {
                index: i as u32,
                z_top_mm: first.z_top_mm,
                thickness_mm: first.thickness_mm,
                exposure_s: s.exposure_at(i as u32, first.thickness_mm),
                motion: s.layer_move(i as u32),
                rle: pixels.rle,
                nonzero: pixels.nonzero,
                coverage: pixels.coverage,
                islands: here.iter().flat_map(|l| l.islands.clone()).collect(),
                seals_cavity_px: here.iter().map(|l| l.seals_cavity_px).sum(),
            }
        })
        .collect();
    if s.dynamic_lift {
        apply_dynamic_lift(&mut whole, s);
    }

    // Normal layers cure in steps, one per time present on the layer.
    let steps: Vec<Vec<Layer>> = whole
        .into_par_iter()
        .enumerate()
        .map(|(i, layer)| {
            if i < shared {
                return vec![layer];
            }
            // Each part lit on this layer, short time to long.
            let mut lit: Vec<(&[u8], f32)> = parts
                .iter()
                .filter_map(|(p, t)| {
                    let l = p.layers.get(i)?;
                    (l.nonzero > 0).then_some((l.rle.as_slice(), *t))
                })
                .collect();
            lit.sort_by(|a, b| a.1.total_cmp(&b.1));
            let scale = s.thickness_factor(layer.thickness_mm);
            match lit.len() {
                0 => vec![layer],
                1 => vec![Layer {
                    exposure_s: lit[0].1 * scale,
                    ..layer
                }],
                n => {
                    // Step k lights every part from k on. The first step
                    // is the whole layer; the rest are built from the
                    // longest down, each adding one part.
                    let mut masks: Vec<crate::open::Pixels> = Vec::with_capacity(n - 1);
                    for k in (1..n).rev() {
                        let next = match masks.last() {
                            None => union([lit[k].0], total),
                            Some(above) => union([above.rle.as_slice(), lit[k].0], total),
                        };
                        masks.push(next);
                    }
                    masks.reverse();
                    let mut masks = masks.into_iter();
                    let mut out = Vec::with_capacity(n);
                    let mut before = 0.0f32;
                    for (k, &(_, t)) in lit.iter().enumerate() {
                        let time = (t - before) * scale;
                        before = t;
                        let edge = k == 0 || k == n - 1;
                        let motion = if edge {
                            layer.motion
                        } else {
                            layer.motion.stay()
                        };
                        if k == 0 {
                            out.push(Layer {
                                exposure_s: time,
                                motion,
                                ..layer.clone()
                            });
                            continue;
                        }
                        let Some(mask) = masks.next() else { break };
                        out.push(Layer {
                            index: layer.index,
                            z_top_mm: layer.z_top_mm,
                            thickness_mm: 0.0,
                            exposure_s: time,
                            motion,
                            rle: mask.rle,
                            nonzero: mask.nonzero,
                            coverage: mask.coverage,
                            islands: Vec::new(),
                            seals_cavity_px: 0,
                        });
                    }
                    out
                }
            }
        })
        .collect();
    let mut layers: Vec<Layer> = steps.into_iter().flatten().collect();
    for (i, layer) in layers.iter_mut().enumerate() {
        layer.index = i as u32;
    }

    let cured_ml: f32 = parts.iter().map(|(p, _)| p.cured_ml).sum();
    let mut warnings: Vec<String> = Vec::new();
    for (part, _) in &parts {
        for w in &part.warnings {
            if !warnings.contains(w) {
                warnings.push(w.clone());
            }
        }
    }
    let mut slice = Slice {
        width,
        height,
        layers,
        cured_ml,
        weight_g: cured_ml * s.density_g_ml,
        seconds: 0,
        warnings,
        thumbnail: crate::thumbs::render(solids),
        cavity_ml: parts.iter().map(|(p, _)| p.cavity_ml).sum(),
        sealed_layers: parts.iter().map(|(p, _)| p.sealed_layers).sum(),
        cups: parts.iter().flat_map(|(p, _)| p.cups.clone()).collect(),
    };
    slice.seconds = crate::open::estimate_seconds(&slice, s);
    slice
}

/// The pixels lit in any of `layers`, each at its brightest.
fn union<'a>(layers: impl IntoIterator<Item = &'a [u8]>, total: usize) -> crate::open::Pixels {
    let mut streams: Vec<_> = layers.into_iter().map(rle_runs).collect();
    // Each stream's run under the pen: its gray and the pixels left of it.
    let mut runs: Vec<(u8, usize)> = streams.iter_mut().map(next_run).collect();
    let mut out = Runs::new(total);
    let mut done = 0usize;
    while done < total {
        let step = runs
            .iter()
            .map(|r| r.1)
            .min()
            .unwrap_or(usize::MAX)
            .min(total - done);
        let gray = runs.iter().map(|r| r.0).max().unwrap_or(0);
        out.push(gray, step);
        done += step;
        for (run, stream) in runs.iter_mut().zip(&mut streams) {
            run.1 -= step.min(run.1);
            if run.1 == 0 {
                *run = next_run(stream);
            }
        }
    }
    out.finish()
}

/// The next run of a layer that has pixels in it; past the end, black.
fn next_run(stream: &mut super::RleRuns<'_>) -> (u8, usize) {
    for (gray, len) in stream.by_ref() {
        if len > 0 {
            return (gray, len);
        }
    }
    (0, usize::MAX)
}

impl Slice {
    /// True when some layer cures in more than one step: models with their
    /// own exposure share it. Only a file that keeps each layer's own
    /// position, exposure and lift can hold such a slice.
    pub fn stacks_exposures(&self) -> bool {
        self.layers
            .windows(2)
            .any(|w| w[1].thickness_mm <= 1e-6 && (w[1].z_top_mm - w[0].z_top_mm).abs() < 1e-5)
    }

    /// How many steps cure the layer at `index`, and which of them it is,
    /// counted from one: `(1, 1)` for a layer cured in one go.
    pub fn step_of(&self, index: usize) -> (usize, usize) {
        let same = |a: &Layer, b: &Layer| (a.z_top_mm - b.z_top_mm).abs() < 1e-5;
        let Some(layer) = self.layers.get(index) else {
            return (1, 1);
        };
        let first = (0..index)
            .rev()
            .take_while(|&j| same(&self.layers[j], layer))
            .last()
            .unwrap_or(index);
        let last = (index + 1..self.layers.len())
            .take_while(|&j| same(&self.layers[j], layer))
            .last()
            .unwrap_or(index);
        (index - first + 1, last - first + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::box_mesh;
    use crate::printer::PrintFormat;
    use crate::slice::{TripAt, decode_rle, to_px};

    fn machine() -> Machine {
        let mut m = Machine::photon_m3_max();
        (m.rotate_180, m.mirror_x, m.mirror_y) = (false, false, false);
        (m.res_x, m.res_y) = (400, 300);
        (m.pixel_um, m.pixel_um_y) = (200.0, 200.0);
        (m.size_x, m.size_y, m.size_z) = (80.0, 60.0, 100.0);
        m
    }

    fn settings() -> PrintSettings {
        PrintSettings {
            layer_mm: 0.05,
            exposure_s: 2.5,
            bottom_exposure_s: 20.0,
            bottom_layers: 2,
            transition_layers: 0,
            light_off_s: 0.5,
            lift_mm: 5.0,
            anti_alias: 1,
            ..PrintSettings::default()
        }
    }

    fn block(x: f32, time: Option<f32>) -> Group {
        let mesh = box_mesh([x, 20.0, 0.0], [x + 10.0, 30.0, 1.0]);
        Group {
            solids: vec![Solid {
                vertices: mesh.vertices,
                indices: mesh.indices,
                hollow: None,
                negative: false,
                watertight: true,
                support: false,
            }],
            exposure_s: time,
        }
    }

    /// The light the pixel at plate `[x, y]` mm gets on each height, in
    /// seconds of full brightness.
    fn light_at(slice: &Slice, m: Machine, at: [f32; 2]) -> Vec<(f32, f32)> {
        let [px, py] = to_px(at, m);
        let i = py as usize * slice.width as usize + px as usize;
        let mut out: Vec<(f32, f32)> = Vec::new();
        for layer in &slice.layers {
            let img = decode_rle(&layer.rle, slice.width, slice.height).unwrap();
            let dose = img[i] as f32 / 255.0 * layer.exposure_s;
            match out.last_mut() {
                Some(last) if (last.0 - layer.z_top_mm).abs() < 1e-5 => last.1 += dose,
                _ => out.push((layer.z_top_mm, dose)),
            }
        }
        out
    }

    fn three_times() -> Slice {
        let groups = vec![
            block(10.0, Some(2.0)),
            block(40.0, Some(3.0)),
            block(60.0, None),
        ];
        slice_groups(groups, &[], machine(), &settings(), None, None).unwrap()
    }

    fn check_three(slice: &Slice, m: Machine) {
        for (x, want) in [(15.0, 2.0), (45.0, 3.0), (65.0, 2.5)] {
            let light = light_at(slice, m, [x, 25.0]);
            assert_eq!(light.len(), 20, "{x}: {light:?}");
            for (k, (z, dose)) in light.iter().enumerate() {
                let want = if k < 2 { 20.0 } else { want };
                assert!((dose - want).abs() < 1e-3, "x {x} z {z}: {dose} not {want}");
            }
        }
    }

    #[test]
    fn each_block_cures_for_its_own_time() {
        let s = settings();
        let slice = three_times();
        check_three(&slice, machine());
        // Two shared bottom layers, then three steps a layer.
        assert_eq!(slice.layers.len(), 2 + 18 * 3);
        assert!(slice.stacks_exposures());
        let normal = &slice.layers[2..5];
        assert_eq!(
            normal.iter().map(|l| l.exposure_s).collect::<Vec<_>>(),
            vec![2.0, 0.5, 0.5]
        );
        assert_eq!(
            normal.iter().map(|l| l.thickness_mm).collect::<Vec<_>>(),
            vec![0.05, 0.0, 0.0]
        );
        // The first and last step keep the trip; the one between stays
        // put. A file runs it once: before the first step or after the
        // last, as it runs trips.
        let lifts: Vec<f32> = normal.iter().map(|l| l.motion.lift_mm).collect();
        assert_eq!(lifts, vec![s.lift_mm, 0.0, s.lift_mm]);
        let run = |at: TripAt| -> Vec<f32> {
            normal
                .iter()
                .map(|l| slice.trip_at(l, at).lift_mm)
                .collect()
        };
        assert_eq!(run(TripAt::Before), vec![s.lift_mm, 0.0, 0.0]);
        assert_eq!(run(TripAt::After), vec![0.0, 0.0, s.lift_mm]);
        // So the clock counts one trip a height, as one time would.
        let plain = slice_groups(
            vec![block(10.0, None), block(40.0, None), block(60.0, None)],
            &[],
            machine(),
            &s,
            None,
            None,
        )
        .unwrap();
        assert_eq!(plain.layers.len(), 20);
        let moving = |slice: &Slice| -> f32 {
            slice
                .layers
                .iter()
                .map(|l| slice.trip_at(l, TripAt::After).seconds())
                .sum()
        };
        assert!((moving(&slice) - moving(&plain)).abs() < 1e-3);
        assert_eq!(slice.step_of(2), (1, 3));
        assert_eq!(slice.step_of(4), (3, 3));
        assert_eq!(slice.step_of(0), (1, 1));
        let indices: Vec<u32> = slice.layers.iter().map(|l| l.index).collect();
        assert!(indices.iter().enumerate().all(|(i, &n)| n == i as u32));
        assert_eq!(slice.seconds, crate::open::estimate_seconds(&slice, &s));
        assert!(
            slice.cured_ml > 0.25 && slice.cured_ml < 0.35,
            "{}",
            slice.cured_ml
        );
    }

    #[test]
    fn one_time_slices_as_usual() {
        let s = settings();
        // The plate's own time given as a model's: still one time.
        let same = slice_groups(
            vec![block(10.0, None), block(40.0, Some(2.5))],
            &[],
            machine(),
            &s,
            None,
            None,
        )
        .unwrap();
        assert_eq!(same.layers.len(), 20);
        assert!(!same.stacks_exposures());
        // Everything with one own time cures for it, in one go.
        let own =
            slice_groups(vec![block(10.0, Some(3.5))], &[], machine(), &s, None, None).unwrap();
        assert_eq!(own.layers.len(), 20);
        assert!((own.layers[5].exposure_s - 3.5).abs() < 1e-4);
        assert!((own.layers[0].exposure_s - 20.0).abs() < 1e-4);
        assert_eq!(
            times(&[block(1.0, None), block(2.0, Some(3.5))], &s),
            vec![2.5, 3.5]
        );
    }

    #[test]
    fn variable_layers_give_way_to_own_times() {
        let mut s = settings();
        s.variable_layers = true;
        let slice = slice_groups(
            vec![block(10.0, Some(2.0)), block(40.0, None)],
            &[],
            machine(),
            &s,
            None,
            None,
        )
        .unwrap();
        assert!(
            slice
                .warnings
                .iter()
                .any(|w| w.contains("Variable layers off"))
        );
        let (thin, thick) = slice
            .layers
            .iter()
            .filter(|l| l.thickness_mm > 0.0)
            .fold((f32::MAX, 0.0f32), |(a, b), l| {
                (a.min(l.thickness_mm), b.max(l.thickness_mm))
            });
        assert!((thin - 0.05).abs() < 1e-5 && (thick - 0.05).abs() < 1e-5);
    }

    #[test]
    fn files_that_keep_steps_print_them_and_others_refuse() {
        let dir = std::env::temp_dir().join(format!("amber-stack-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let s = settings();
        let slice = three_times();
        for (format, ext, name) in [
            (PrintFormat::Ctb, "ctb", "CTB"),
            (PrintFormat::CtbEncrypted, "ctb", "ENCRYPTED"),
            (PrintFormat::Goo, "goo", "GOO"),
            (PrintFormat::ChituZip, "zip", "ZIP"),
            (PrintFormat::CxdlpV4, "cxdlp", "CXDLPV4"),
        ] {
            let mut m = machine();
            m.format_name = name;
            m.ctb_version = 4;
            assert!(m.stacks_exposures(format), "{name}");
            let path = dir.join(format!("steps-{name}.{ext}"));
            crate::formats::write_print(&path, &slice, m, &s, format).unwrap();
            let read = crate::open::open(&path).unwrap();
            assert!(read.slice.stacks_exposures(), "{name}");
            check_three(&read.slice, m);
            // Each height lifts once, whichever end of its steps the file
            // keeps the trip on, and so once again in any file it goes to.
            for at in [TripAt::Before, TripAt::After] {
                let lifts = read
                    .slice
                    .layers
                    .iter()
                    .filter(|l| read.slice.trip_at(l, at).lift_mm > 0.0)
                    .count();
                assert_eq!(lifts, 20, "{name} {at:?}");
            }
        }
        for format in [PrintFormat::Sl1, PrintFormat::Photon, PrintFormat::Cxdlp] {
            let m = machine();
            assert!(!m.stacks_exposures(format));
            let path = dir.join(format!("steps.{}", m.format_extension(format)));
            let err = crate::formats::write_print(&path, &slice, m, &s, format).unwrap_err();
            assert!(
                err.to_string().contains("cannot cure a layer in steps"),
                "{err}"
            );
        }
        let mut old = machine();
        old.format_name = "CTB";
        old.ctb_version = 2;
        assert!(!old.stacks_exposures(PrintFormat::Ctb));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
