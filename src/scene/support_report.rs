//! A report on automatic supports across shapes that are hard to support,
//! for tuning the tip finder and the router. Run it with
//! `cargo test -j 3 support_report -- --ignored --nocapture`.
//!
//! For each shape and preset it prints the tips placed, the tips that found
//! no way down, the tips that stand on the model, the islands the slicer
//! still finds, the support resin, and two measures of how far a layer
//! reaches past the one below it: the longest reach, and the area that
//! reaches more than 1 mm. A ceiling between tips reaches about half the tip
//! spacing; much more than that is resin cured on nothing.

use super::*;
use crate::mesh::box_mesh;
use crate::printer::{Machine, PrintSettings};
use crate::shapes;

/// Pixel size of the report's printer: coarse, so a run stays quick.
const PX_MM: f32 = 0.1;

fn machine() -> Machine {
    let mut m = Machine::photon_m3_max();
    m.size_x = 100.0;
    m.size_y = 100.0;
    m.res_x = (m.size_x / PX_MM).round() as u32;
    m.res_y = (m.size_y / PX_MM).round() as u32;
    m.pixel_um = PX_MM * 1000.0;
    m.pixel_um_y = PX_MM * 1000.0;
    m
}

fn rotate_x(mesh: Mesh, deg: f32) -> Mesh {
    let (s, c) = deg.to_radians().sin_cos();
    mesh.transformed(|[x, y, z]| [x, y * c - z * s, y * s + z * c])
}

fn moved(mut mesh: Mesh, by: [f32; 3]) -> Mesh {
    mesh.translate(by);
    mesh
}

fn joined(parts: Vec<Mesh>) -> Mesh {
    let mut out = Mesh {
        vertices: Vec::new(),
        indices: Vec::new(),
    };
    for part in &parts {
        out.append(part);
    }
    out
}

/// A capsule lying along X, centred on `at`.
fn arm(at: [f32; 3], radius: f32, length: f32) -> Mesh {
    let lying = shapes::capsule(radius, length).transformed(|[x, y, z]| [z, y, -x]);
    let (min, max) = bounds(&lying);
    let centre = [
        (min[0] + max[0]) / 2.0,
        (min[1] + max[1]) / 2.0,
        (min[2] + max[2]) / 2.0,
    ];
    moved(
        lying,
        [at[0] - centre[0], at[1] - centre[1], at[2] - centre[2]],
    )
}

fn bounds(mesh: &Mesh) -> ([f32; 3], [f32; 3]) {
    let mut min = [f32::MAX; 3];
    let mut max = [f32::MIN; 3];
    for v in &mesh.vertices {
        for k in 0..3 {
            min[k] = min[k].min(v[k]);
            max[k] = max[k].max(v[k]);
        }
    }
    (min, max)
}

fn shapes_to_report() -> Vec<(&'static str, Mesh)> {
    let figure = joined(vec![
        moved(shapes::capsule(5.0, 30.0), [0.0, 0.0, 0.0]),
        moved(shapes::sphere(5.5), [0.0, 0.0, 36.0]),
        arm([0.0, 0.0, 26.0], 2.2, 44.0),
        moved(shapes::sphere(3.2), [-23.0, 0.0, 24.0]),
        moved(shapes::sphere(3.2), [23.0, 0.0, 24.0]),
    ]);
    let tee = joined(vec![
        box_mesh([0.0, 0.0, 0.0], [6.0, 6.0, 20.0]),
        box_mesh([-24.0, 0.0, 20.0], [30.0, 6.0, 24.0]),
    ]);
    let slot = crate::csg::boolean(
        &box_mesh([0.0, 0.0, 0.0], [30.0, 20.0, 15.0]),
        &box_mesh([14.0, -1.0, -1.0], [16.0, 21.0, 10.0]),
        BooleanOp::Difference,
        None,
    )
    .unwrap();
    let mushroom = joined(vec![
        shapes::cylinder(3.0, 14.0),
        moved(shapes::cylinder(14.0, 3.0), [0.0, 0.0, 14.0]),
    ]);
    let mut stairs = vec![shapes::cylinder(3.0, 40.0)];
    for step in 0..10 {
        let turn = (step as f32 * 36.0).to_radians();
        let (s, c) = turn.sin_cos();
        let z = 4.0 + step as f32 * 3.5;
        stairs.push(
            box_mesh([0.0, -3.0, z], [16.0, 3.0, z + 1.5])
                .transformed(|[x, y, z]| [x * c - y * s, x * s + y * c, z]),
        );
    }
    let hole = |r: f32| {
        let block = box_mesh([0.0, 0.0, 0.0], [30.0, 20.0, 20.0]);
        let drill = moved(
            rotate_x(shapes::cylinder(r, 22.0), -90.0),
            [15.0, -1.0, 10.0],
        );
        crate::csg::boolean(&block, &drill, BooleanOp::Difference, None).unwrap()
    };
    vec![
        ("benchy", shapes::benchy()),
        ("hole 3 mm", hole(1.5)),
        ("hole 12 mm", hole(6.0)),
        ("ball", shapes::sphere(10.0)),
        ("ring upright", rotate_x(shapes::torus(12.0, 3.0), 90.0)),
        (
            "tilted plate",
            rotate_x(shapes::slab(40.0, 30.0, 2.0), 30.0),
        ),
        ("tee", tee),
        ("slot 2 mm", slot),
        ("mushroom", mushroom),
        ("figure", figure),
        ("stairs", joined(stairs)),
    ]
}

struct Row {
    tips: usize,
    failed: usize,
    on_model: usize,
    islands: usize,
    support_ml: f32,
    reach_mm: f32,
    far_mm2: f32,
    ms: u128,
}

fn slice_doc(doc: &Document, layer: f32) -> crate::slice::Slice {
    let settings = PrintSettings {
        layer_mm: layer,
        ..Default::default()
    };
    let solids = doc.solids();
    crate::slice::slice(crate::slice::Request {
        solids: &solids,
        drains: &[],
        machine: machine(),
        settings: &settings,
        cancel: None,
        progress: None,
    })
    .unwrap()
}

/// How far each layer reaches past the one below: the longest reach, and
/// the area of new pixels more than 1 mm from any pixel of the layer below.
fn reach(slice: &crate::slice::Slice) -> (f32, f32) {
    let (w, h) = (slice.width as usize, slice.height as usize);
    let cap = 1_000_000u32;
    let mut prev: Option<Vec<bool>> = None;
    let mut worst = 0u32;
    let mut far = 0usize;
    let mut dist = vec![cap; w * h];
    for layer in &slice.layers {
        let img = crate::slice::decode_rle(&layer.rle, slice.width, slice.height).unwrap();
        let cur: Vec<bool> = img.iter().map(|&v| v >= 128).collect();
        if let Some(below) = &prev
            && below.iter().any(|&b| b)
        {
            // Chamfer distance (3 straight, 4 diagonal) from the layer below.
            for (d, &b) in dist.iter_mut().zip(below) {
                *d = if b { 0 } else { cap };
            }
            for y in 0..h {
                for x in 0..w {
                    let i = y * w + x;
                    let mut d = dist[i];
                    if x > 0 {
                        d = d.min(dist[i - 1] + 3);
                    }
                    if y > 0 {
                        d = d.min(dist[i - w] + 3);
                        if x > 0 {
                            d = d.min(dist[i - w - 1] + 4);
                        }
                        if x + 1 < w {
                            d = d.min(dist[i - w + 1] + 4);
                        }
                    }
                    dist[i] = d;
                }
            }
            for y in (0..h).rev() {
                for x in (0..w).rev() {
                    let i = y * w + x;
                    let mut d = dist[i];
                    if x + 1 < w {
                        d = d.min(dist[i + 1] + 3);
                    }
                    if y + 1 < h {
                        d = d.min(dist[i + w] + 3);
                        if x + 1 < w {
                            d = d.min(dist[i + w + 1] + 4);
                        }
                        if x > 0 {
                            d = d.min(dist[i + w - 1] + 4);
                        }
                    }
                    dist[i] = d;
                }
            }
            for (i, &c) in cur.iter().enumerate() {
                if c && !below[i] && dist[i] < cap {
                    worst = worst.max(dist[i]);
                    if dist[i] as f32 / 3.0 * PX_MM > 1.0 {
                        far += 1;
                    }
                }
            }
        }
        prev = Some(cur);
    }
    (worst as f32 / 3.0 * PX_MM, far as f32 * PX_MM * PX_MM)
}

fn run(mesh: &Mesh, preset: usize) -> Row {
    let mut doc = Document::new();
    let id = doc.add_mesh("part".into(), mesh.clone());
    doc.center_on_plate(id, 100.0, 100.0);
    doc.drop_object(id);
    doc.set_preset(preset);
    // REPORT_ORIENT=1 turns each shape the way auto orient does first.
    if std::env::var_os("REPORT_ORIENT").is_some() {
        doc.auto_orient(id);
    }
    let start = std::time::Instant::now();
    doc.add_auto_supports();
    let forests = doc.routed_forests();
    let ms = start.elapsed().as_millis();
    let failed = forests.iter().map(|(_, r)| r.forest.failed.len()).sum();
    let on_model = forests.iter().map(|(_, r)| r.forest.on_model.len()).sum();
    let sliced = slice_doc(&doc, 0.05);
    let islands = sliced.layers.iter().map(|l| l.islands.len()).sum();
    let (reach_mm, far_mm2) = reach(&sliced);
    let tips = doc.supports.len();
    let with = sliced.cured_ml;
    doc.supports.clear();
    doc.touch();
    let bare = slice_doc(&doc, 0.05).cured_ml;
    Row {
        tips,
        failed,
        on_model,
        islands,
        support_ml: with - bare,
        reach_mm,
        far_mm2,
        ms,
    }
}

#[test]
#[ignore]
fn support_report() {
    let only = std::env::var("REPORT_SHAPE").ok();
    println!(
        "{:<14} {:<8} {:>5} {:>6} {:>8} {:>7} {:>8} {:>8} {:>8} {:>6}",
        "shape", "preset", "tips", "failed", "on model", "islands", "ml", "reach", "far mm²", "ms"
    );
    for (name, mesh) in shapes_to_report() {
        if only.as_deref().is_some_and(|o| !name.contains(o)) {
            continue;
        }
        for (p, preset) in crate::supports::PRESETS.iter().enumerate() {
            let row = run(&mesh, p);
            println!(
                "{:<14} {:<8} {:>5} {:>6} {:>8} {:>7} {:>8.2} {:>8.2} {:>8.1} {:>6}",
                name,
                preset.name,
                row.tips,
                row.failed,
                row.on_model,
                row.islands,
                row.support_ml,
                row.reach_mm,
                row.far_mm2,
                row.ms
            );
        }
    }
}

/// Lists the islands the slicer still finds, each with the tip nearest it,
/// and the tips that found no way down, for one shape and preset:
/// `REPORT_SHAPE=stairs REPORT_PRESET=0 cargo test -j 3 support_report_failed
/// -- --ignored --nocapture`. `REPORT_ORIENT=1` turns the shape first.
#[test]
#[ignore]
fn support_report_failed() {
    let wanted = std::env::var("REPORT_SHAPE").unwrap_or_else(|_| "benchy".into());
    let preset = std::env::var("REPORT_PRESET")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(1);
    let (_, mesh) = shapes_to_report()
        .into_iter()
        .find(|(n, _)| n.contains(wanted.as_str()))
        .expect("a shape of that name");
    let mut doc = Document::new();
    let id = doc.add_mesh("part".into(), mesh);
    doc.center_on_plate(id, 100.0, 100.0);
    doc.drop_object(id);
    doc.set_preset(preset);
    if std::env::var_os("REPORT_ORIENT").is_some() {
        doc.auto_orient(id);
    }
    let start = std::time::Instant::now();
    doc.add_auto_supports();
    let supports_ms = start.elapsed().as_millis();
    let start = std::time::Instant::now();
    let sliced = slice_doc(&doc, 0.05);
    println!(
        "supports {supports_ms} ms, slice {} ms for {} layers",
        start.elapsed().as_millis(),
        sliced.layers.len()
    );
    for layer in &sliced.layers {
        for island in &layer.islands {
            let at = Vec3::new(island.x_mm, island.y_mm, island.z_mm);
            let nearest = doc
                .supports
                .iter()
                .map(|s| doc.support_world(s))
                .min_by(|a, b| (a.0 - at).length().total_cmp(&(b.0 - at).length()));
            println!(
                "island at ({:6.2} {:6.2} {:6.2}) {} px, nearest tip {:?}",
                island.x_mm, island.y_mm, island.z_mm, island.area_px, nearest
            );
        }
    }
    for (_, routed) in doc.routed_forests() {
        for s in doc
            .supports
            .iter()
            .filter(|s| routed.forest.failed.contains(&s.id))
        {
            let (p, n) = doc.support_world(s);
            println!(
                "failed at ({:6.2} {:6.2} {:6.2}) facing ({:5.2} {:5.2} {:5.2})",
                p.x, p.y, p.z, n.x, n.y, n.z
            );
        }
    }
}
