//! One pass of automatic supports on a model, a slice at a printer's own
//! pixel size, and the islands the slicer still finds:
//! `cargo run --release --example islands -- model.stl [options]`
//!
//! Options:
//! * `--printer ID`: printer from the catalog (uniformation-gk3-ultra)
//! * `--layer MM`: layer height (0.05)
//! * `--presets 0,1,2,3`: support presets by number (all of them)
//! * `--modes tree,pillars`: how tips reach the plate (both)
//! * `--plate`: supports may stand only on the plate
//! * `--raft`: the raft Auto-Prepare adds
//! * `--orient`: turn the model the way auto orient does first
//! * `--repair`: repair the mesh first, as Auto-Prepare does
//! * `--no-check`: leave out the slice of the model alone that finds the
//!   islands the low-point sweep misses
//! * `--trunk N`: the most tips a trunk may carry (the preset's)
//! * `--trunk-after N`: the same, changed once the supports are there
//! * `--px MM`: coarser pixels, to go faster while tuning
//! * `--list N`: print the N biggest islands of each run (10)
//! * `--csv FILE`: every island of every run, for a closer look
//! * `--save FILE`: write the model as it stands on the plate, turned and
//!   repaired, to an STL file, to look at again without `--orient`

use amber::catalog;
use amber::mesh::load_mesh;
use amber::printer::{Machine, PrintSettings};
use amber::scene::{Document, Selection};
use amber::supports::{PRESETS, SupportMode};
use glam::Vec3;
use std::io::Write;
use std::path::Path;
use std::time::Instant;

struct Options {
    model: String,
    printer: String,
    layer: f32,
    presets: Vec<usize>,
    modes: Vec<SupportMode>,
    plate_only: bool,
    raft: bool,
    orient: bool,
    repair: bool,
    no_check: bool,
    trunk: Option<u32>,
    trunk_after: Option<u32>,
    px: Option<f32>,
    list: usize,
    csv: Option<String>,
    save: Option<String>,
}

fn options() -> Options {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut o = Options {
        model: String::new(),
        printer: "uniformation-gk3-ultra".into(),
        layer: 0.05,
        presets: (0..PRESETS.len()).collect(),
        modes: vec![SupportMode::Tree, SupportMode::Pillars],
        plate_only: false,
        raft: false,
        orient: false,
        repair: false,
        no_check: false,
        trunk: None,
        trunk_after: None,
        px: None,
        list: 10,
        csv: None,
        save: None,
    };
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let mut value = || {
            i += 1;
            args.get(i).cloned().unwrap_or_default()
        };
        match a {
            "--printer" => o.printer = value(),
            "--layer" => o.layer = value().parse().expect("layer"),
            "--presets" => {
                o.presets = value()
                    .split(',')
                    .map(|p| p.parse().expect("preset"))
                    .collect()
            }
            "--modes" => {
                o.modes = value()
                    .split(',')
                    .map(|m| match m {
                        "tree" => SupportMode::Tree,
                        "pillars" => SupportMode::Pillars,
                        _ => panic!("mode {m}"),
                    })
                    .collect()
            }
            "--plate" => o.plate_only = true,
            "--raft" => o.raft = true,
            "--orient" => o.orient = true,
            "--repair" => o.repair = true,
            "--no-check" => o.no_check = true,
            "--trunk" => o.trunk = Some(value().parse().expect("trunk")),
            "--trunk-after" => o.trunk_after = Some(value().parse().expect("trunk")),
            "--px" => o.px = Some(value().parse().expect("px")),
            "--list" => o.list = value().parse().expect("list"),
            "--csv" => o.csv = Some(value()),
            "--save" => o.save = Some(value()),
            _ => o.model = a.to_string(),
        }
        i += 1;
    }
    if o.model.is_empty() {
        eprintln!(
            "islands model.stl [--printer ID] [--layer MM] [--presets 0,1] [--modes tree,pillars] [--plate] [--raft] [--orient] [--trunk N] [--trunk-after N] [--px MM] [--list N] [--csv FILE] [--save FILE]"
        );
        std::process::exit(2);
    }
    o
}

fn main() {
    let o = options();
    let start = Instant::now();
    let mesh = load_mesh(Path::new(&o.model)).expect("model");
    eprintln!(
        "{}: {} triangles, loaded in {:.1} s",
        o.model,
        mesh.indices.len() / 3,
        start.elapsed().as_secs_f32()
    );
    let profile = catalog::find(&o.printer).expect("printer");
    let mut machine = Machine::from_profile(profile);
    if let Some(px) = o.px {
        machine.res_x = (machine.size_x / px).round() as u32;
        machine.res_y = (machine.size_y / px).round() as u32;
        machine.pixel_um = px * 1000.0;
        machine.pixel_um_y = px * 1000.0;
    }
    let mut csv = o
        .csv
        .as_ref()
        .map(|p| std::fs::File::create(p).expect("csv"));
    if let Some(f) = csv.as_mut() {
        writeln!(f, "preset,mode,x,y,z,area_px,on_model").unwrap();
    }
    println!(
        "{:<8} {:<8} {:>6} {:>6} {:>8} {:>8} {:>10} {:>8} {:>9} {:>7} {:>7}",
        "preset",
        "mode",
        "tips",
        "failed",
        "onmodel",
        "up-tips",
        "short i/o",
        "islands",
        "model-isl",
        "sup s",
        "slice s"
    );
    let mut islands = 0;
    for &preset in &o.presets {
        for &mode in &o.modes {
            let mut doc = Document::new();
            let id = doc.add_mesh("model".into(), mesh.clone());
            doc.selection = Selection::Object(id);
            if o.repair {
                let h = doc.repair(id).unwrap();
                let after = doc.object(id).unwrap().mesh.health();
                eprintln!(
                    "repaired: closed {} holes, now {} open edges, {} nonmanifold, {} disagreeing",
                    h.closed_holes, after.open_edges, after.nonmanifold_edges, after.flipped
                );
            }
            if o.orient {
                doc.auto_orient(id);
            }
            doc.center_on_plate(id, machine.size_x, machine.size_y);
            doc.drop_object(id);
            if let Some(path) = &o.save {
                let world = Document::world_mesh(doc.object(id).unwrap());
                amber::mesh::save_mesh(&world, Path::new(path)).expect("save");
            }
            doc.set_preset(preset);
            if !o.no_check {
                doc.print = Some((
                    machine,
                    PrintSettings {
                        layer_mm: o.layer,
                        ..Default::default()
                    },
                ));
            }
            if let Some(obj) = doc.object_mut(id) {
                obj.support.style.mode = mode;
                obj.support.platform_only = o.plate_only;
                obj.support.raft = o.raft;
                if let Some(n) = o.trunk {
                    obj.support.style.max_tips_per_trunk = n;
                }
            }
            doc.touch();
            let t = Instant::now();
            doc.add_auto_supports();
            if let Some(n) = o.trunk_after {
                doc.object_mut(id).unwrap().support.style.max_tips_per_trunk = n;
                doc.touch();
            }
            let forests = doc.routed_forests();
            let sup_s = t.elapsed().as_secs_f32();
            let failed: usize = forests.iter().map(|(_, r)| r.forest.failed.len()).sum();
            let on_model: usize = forests.iter().map(|(_, r)| r.forest.on_model.len()).sum();
            // Short supports standing on the model: struts under 5 mm, the
            // scars a model would rather not have. Islands need theirs.
            let on_model_ids: std::collections::HashSet<u64> = forests
                .iter()
                .flat_map(|(_, r)| r.forest.on_model.iter().copied())
                .collect();
            let (mut short_island, mut short_other) = (0, 0);
            {
                let (_, bvh) = doc.shape(doc.object(id).unwrap());
                for s in doc.supports.iter().filter(|s| on_model_ids.contains(&s.id)) {
                    let p = doc.support_world(s).0;
                    if bvh.ray_any(p - Vec3::Z * 0.02, -Vec3::Z, 5.0) {
                        if s.island {
                            short_island += 1;
                        } else {
                            short_other += 1;
                        }
                    }
                }
            }
            // Tips that touch a face looking sideways or up.
            let up_tips = doc
                .supports
                .iter()
                .filter(|s| doc.support_world(s).1.z > -0.02)
                .count();
            let t = Instant::now();
            let settings = PrintSettings {
                layer_mm: o.layer,
                ..Default::default()
            };
            let solids = doc.solids();
            let sliced = amber::slice::slice(amber::slice::Request {
                solids: &solids,
                drains: &[],
                machine,
                settings: &settings,
                cancel: None,
                progress: None,
            })
            .expect("slice");
            let slice_s = t.elapsed().as_secs_f32();
            let (_, bvh) = doc.shape(doc.object(id).unwrap());
            let mut found = Vec::new();
            for layer in &sliced.layers {
                for isl in &layer.islands {
                    let p = Vec3::new(isl.x_mm, isl.y_mm, isl.z_mm);
                    let near = bvh.closest_point(p, 0.3).is_some_and(|(d, ..)| d <= 0.3);
                    let on_model = near || bvh.inside_wound(p);
                    found.push((isl.clone(), on_model));
                }
            }
            let model_islands = found.iter().filter(|(_, m)| *m).count();
            islands += found.len();
            println!(
                "{:<8} {:<8} {:>6} {:>6} {:>8} {:>8} {:>10} {:>8} {:>9} {:>7.1} {:>7.1}",
                PRESETS[preset].name,
                mode.label(),
                doc.supports.len(),
                failed,
                on_model,
                up_tips,
                format!("{short_island}/{short_other}"),
                found.len(),
                model_islands,
                sup_s,
                slice_s
            );
            if let Some(f) = csv.as_mut() {
                for (isl, m) in &found {
                    writeln!(
                        f,
                        "{},{},{:.2},{:.2},{:.3},{},{}",
                        PRESETS[preset].name,
                        mode.label(),
                        isl.x_mm,
                        isl.y_mm,
                        isl.z_mm,
                        isl.area_px,
                        *m as u8
                    )
                    .unwrap();
                }
            }
            found.sort_by(|a, b| b.0.area_px.cmp(&a.0.area_px));
            for (isl, m) in found.iter().take(o.list) {
                println!(
                    "    island at ({:.1}, {:.1}, {:.2}) {} px {}",
                    isl.x_mm,
                    isl.y_mm,
                    isl.z_mm,
                    isl.area_px,
                    if *m { "model" } else { "support" }
                );
            }
        }
    }
    // So that a script or a build can tell.
    if islands > 0 {
        eprintln!("{islands} islands found");
        std::process::exit(1);
    }
}
