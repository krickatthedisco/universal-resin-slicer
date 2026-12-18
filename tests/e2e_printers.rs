//! End-to-end integration tests exercising Amber's complete resin printing
//! workflow across realistic models (heroic miniature, hollowable bust, and
//! polyhedral die) and every major printer & slice format family, including
//! UniFormation GK3 / GK3 Ultra (16K CTB & JXS), Elegoo Saturn 4 Ultra 16K
//! (GOO), Anycubic Photon Mono M7 Pro, Prusa SL1S Speed (SL1), Creality Halot
//! Mage Pro (CXDLP), Phrozen Sonic Mighty 8K, and the built-in MCP server.

use amber::catalog;
use amber::cli;
use amber::mcp;
use amber::mesh::{self, Mesh};
use amber::printer::{Machine, PrintSettings};
use amber::slice::{self, Solid, rle_runs};
use amber::verify;
use serde_json::json;
use std::path::{Path, PathBuf};

fn append_box(m: &mut Mesh, min: [f32; 3], max: [f32; 3]) {
    let base = m.vertices.len() as u32;
    let [x0, y0, z0] = min;
    let [x1, y1, z1] = max;
    m.vertices.extend_from_slice(&[
        [x0, y0, z0],
        [x1, y0, z0],
        [x1, y1, z0],
        [x0, y1, z0],
        [x0, y0, z1],
        [x1, y0, z1],
        [x1, y1, z1],
        [x0, y1, z1],
    ]);
    let tris: &[[u32; 3]] = &[
        [0, 2, 1],
        [0, 3, 2], // bottom
        [4, 5, 6],
        [4, 6, 7], // top
        [0, 1, 5],
        [0, 5, 4], // front
        [2, 3, 7],
        [2, 7, 6], // back
        [0, 4, 7],
        [0, 7, 3], // left
        [1, 2, 6],
        [1, 6, 5], // right
    ];
    for t in tris {
        m.indices
            .extend_from_slice(&[base + t[0], base + t[1], base + t[2]]);
    }
}

/// Build a multi-feature miniature (roundish base + torso + outstretched overhanging arms + head).
fn build_miniature_mesh() -> Mesh {
    let mut m = Mesh::empty();
    // Base plinth (22x22x2.5 mm)
    append_box(&mut m, [-11.0, -11.0, 0.0], [11.0, 11.0, 2.5]);
    // Legs
    append_box(&mut m, [-5.0, -3.0, 2.5], [-1.0, 3.0, 12.0]);
    append_box(&mut m, [1.0, -3.0, 2.5], [5.0, 3.0, 12.0]);
    // Torso
    append_box(&mut m, [-6.0, -4.0, 12.0], [6.0, 4.0, 23.0]);
    // Outstretched overhanging arms (classic miniature islands/overhangs)
    append_box(&mut m, [-14.0, -2.0, 18.0], [-6.0, 2.0, 21.5]);
    append_box(&mut m, [6.0, -2.0, 18.0], [14.0, 2.0, 21.5]);
    // Head
    append_box(&mut m, [-3.5, -3.5, 23.0], [3.5, 3.5, 29.0]);
    m
}

/// Build a larger solid bust/housing (32x32x34 mm) ideal for hollowing + auto-drains + venting.
fn build_hollowable_bust_mesh() -> Mesh {
    let mut m = Mesh::empty();
    append_box(&mut m, [-16.0, -16.0, 0.0], [16.0, 16.0, 26.0]);
    append_box(&mut m, [-11.0, -11.0, 26.0], [11.0, 11.0, 34.0]);
    m
}

/// Build a tilted die-like polyhedron for continuous edge-fin + bottom-vent testing.
fn build_tilted_die_mesh() -> Mesh {
    let mut m = Mesh::empty();
    append_box(&mut m, [-8.0, -8.0, -8.0], [8.0, 8.0, 8.0]);
    let rot = glam::Quat::from_euler(glam::EulerRot::XYZ, 0.65, 0.55, 0.25);
    let mut min_z = f32::MAX;
    for v in &mut m.vertices {
        let p = rot * glam::Vec3::from_array(*v);
        *v = p.to_array();
        min_z = min_z.min(p.z);
    }
    for v in &mut m.vertices {
        v[2] -= min_z;
    }
    m
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("amber_e2e_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_test_models(dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let mini = dir.join("miniature.stl");
    let bust = dir.join("bust.stl");
    let die = dir.join("die.stl");
    mesh::save_mesh(&build_miniature_mesh(), &mini).expect("save miniature");
    mesh::save_mesh(&build_hollowable_bust_mesh(), &bust).expect("save bust");
    mesh::save_mesh(&build_tilted_die_mesh(), &die).expect("save die");
    (mini, bust, die)
}

#[test]
fn e2e_all_major_printers_full_workflow_and_verify() {
    let dir = temp_dir("printers");
    let (mini, bust, die) = write_test_models(&dir);

    // Matrix of real-world printers, workflows, and output formats.
    // Layer height 0.20 mm keeps 16K test runs fast while verifying full-resolution headers,
    // encryption, checksums, RLE pixel counts, Z bounds, and motion limits.
    let cases: &[(&str, &str, &Path, &[&str])] = &[
        // 1. UniFormation GK3 Ultra 16K -> Encrypted CTB v5 (miniature + hairpin supports + skate raft)
        (
            "uniformation-gk3-ultra",
            "gk3_ultra_mini.ctb",
            &mini,
            &[
                "--orient",
                "--supports",
                "hairpin",
                "--raft",
                "skate",
                "--layer",
                "0.20",
                "--verify",
            ],
        ),
        // 2. UniFormation GK3 Ultra 16K -> Encrypted CTB v5 (hollowed bust + lattice infill + auto-drains + vent-cups)
        (
            "uniformation-gk3-ultra",
            "gk3_ultra_bust.ctb",
            &bust,
            &[
                "--hollow",
                "2.0",
                "--infill",
                "lattice",
                "--vent-cups",
                "--supports",
                "medium",
                "--raft",
                "skate",
                "--layer",
                "0.20",
                "--verify",
            ],
        ),
        // 2b. UniFormation GKone -> Native JXS (miniature + supports + raft)
        (
            "uniformation-gkone",
            "gkone_mini.jxs",
            &mini,
            &[
                "--supports",
                "light",
                "--raft",
                "skate",
                "--layer",
                "0.20",
                "--verify",
            ],
        ),
        // 3. UniFormation GK3 16K -> Encrypted CTB v5 (tilted die + continuous edge fins with bottom vents)
        (
            "uniformation-gk3",
            "gk3_die.ctb",
            &die,
            &[
                "--edge-fins",
                "--raft",
                "skate",
                "--layer",
                "0.20",
                "--verify",
            ],
        ),
        // 4. UniFormation GKtwo -> GKtwo CTB v4
        (
            "uniformation-gktwo",
            "gktwo_mini.ctb",
            &mini,
            &[
                "--supports",
                "light",
                "--raft",
                "skate",
                "--layer",
                "0.20",
                "--verify",
            ],
        ),
        // 5. Elegoo Saturn 4 Ultra 16K -> GOO (hollowed bust + auto-drains + vent-cups)
        (
            "elegoo-saturn-4-ultra-16k",
            "saturn4u_bust.goo",
            &bust,
            &[
                "--hollow",
                "2.0",
                "--infill",
                "pillars",
                "--vent-cups",
                "--supports",
                "medium",
                "--raft",
                "solid",
                "--layer",
                "0.20",
                "--verify",
            ],
        ),
        // 6. Elegoo Mars 5 Ultra -> GOO (miniature + edge fins)
        (
            "elegoo-mars-5-ultra",
            "mars5u_die.goo",
            &die,
            &[
                "--edge-fins",
                "--raft",
                "skate",
                "--layer",
                "0.20",
                "--verify",
            ],
        ),
        // 7. Anycubic Photon Mono M7 Pro -> native Anycubic format
        (
            "anycubic-photon-mono-m7-pro",
            "m7pro_mini.pwsz",
            &mini,
            &[
                "--supports",
                "medium",
                "--raft",
                "skate",
                "--layer",
                "0.20",
                "--verify",
            ],
        ),
        // 8. Prusa SL1S Speed -> SL1
        (
            "prusa-sl1s-speed",
            "sl1s_bust.sl1",
            &bust,
            &[
                "--hollow",
                "2.0",
                "--vent-cups",
                "--supports",
                "light",
                "--raft",
                "grid",
                "--layer",
                "0.20",
                "--verify",
            ],
        ),
        // 9. Creality Halot Mage Pro -> CXDLP
        (
            "creality-halot-mage-pro-cl-103",
            "halot_mini.cxdlpv4",
            &mini,
            &[
                "--supports",
                "medium",
                "--raft",
                "skate",
                "--layer",
                "0.20",
                "--verify",
            ],
        ),
        // 10. Phrozen Sonic Mighty 8K -> PRZ (GOO container)
        (
            "phrozen-sonic-mighty-8k",
            "mighty8k_die.prz",
            &die,
            &[
                "--edge-fins",
                "--raft",
                "skate",
                "--layer",
                "0.20",
                "--verify",
            ],
        ),
    ];

    for &(printer_id, out_name, model_path, extra_flags) in cases {
        let profile = catalog::find(printer_id)
            .unwrap_or_else(|| panic!("printer profile {printer_id} missing from catalog"));
        let machine = Machine::from_profile(profile);
        let out_path = dir.join(out_name);

        let mut args: Vec<String> = vec![
            model_path.to_string_lossy().into_owned(),
            "--printer".into(),
            printer_id.into(),
            "-o".into(),
            out_path.to_string_lossy().into_owned(),
        ];
        for flag in extra_flags {
            args.push((*flag).to_string());
        }

        cli::run(&args).unwrap_or_else(|e| {
            panic!("workflow failed for {printer_id} -> {out_name}: {e:#}");
        });

        let report = verify::verify_file(&out_path, Some(machine));
        assert!(
            report.ok,
            "hardware safety verify failed for {printer_id} -> {out_name}: {:?}",
            report.errors
        );
        assert_eq!(report.res_x, machine.res_x, "{printer_id} res_x mismatch");
        assert_eq!(report.res_y, machine.res_y, "{printer_id} res_y mismatch");
        assert!(
            report.layer_count > 10,
            "{printer_id} too few layers: {}",
            report.layer_count
        );
        assert!(report.total_nonzero_px > 0, "{printer_id} blank output");
        assert!(
            report.max_z_mm <= machine.size_z + 0.15,
            "{printer_id} exceeded Z limit"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn aa_exclude_supports_keeps_supports_full_strength() {
    let machine = Machine::from_profile(catalog::find("prusa-sl1s-speed").expect("sl1s profile"));
    let mut model_mesh = Mesh::empty();
    append_box(&mut model_mesh, [20.0, 20.0, 0.0], [30.0, 30.0, 2.0]);
    let mut sup_mesh = Mesh::empty();
    append_box(&mut sup_mesh, [45.0, 20.0, 0.0], [45.6, 20.6, 2.0]);

    let solids = vec![
        Solid {
            vertices: model_mesh.vertices,
            indices: model_mesh.indices,
            hollow: None,
            negative: false,
            watertight: true,
            support: false,
        },
        Solid {
            vertices: sup_mesh.vertices,
            indices: sup_mesh.indices,
            hollow: None,
            negative: false,
            watertight: true,
            support: true,
        },
    ];

    let settings = PrintSettings {
        layer_mm: 0.20,
        anti_alias: 4,
        image_blur: 2,
        aa_exclude_supports: true,
        ..PrintSettings::default()
    };
    let sliced = slice::slice(slice::Request {
        solids: &solids,
        drains: &[],
        machine,
        settings: &settings,
        cancel: None,
        progress: None,
    })
    .expect("slice succeeds");

    // On a middle layer, the support pixels must contain pure full-strength 0xF (15/15) values
    // and not be blurred away.
    let mid = &sliced.layers[sliced.layers.len() / 2];
    let has_full_strength = rle_runs(&mid.rle).any(|(v, _)| v == 255);
    assert!(
        has_full_strength,
        "sharp supports must retain full-strength pixels"
    );
    assert!(mid.nonzero > 0);
}

#[test]
fn mcp_server_end_to_end_workflow() {
    let dir = temp_dir("mcp");
    let (mini, bust, _die) = write_test_models(&dir);
    let out_ctb = dir.join("mcp_gk3_ultra.ctb");

    // 1. Initialize
    let init = mcp::handle_request(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {}
    }))
    .expect("initialize response");
    assert_eq!(init["result"]["serverInfo"]["name"], "amber-slicer");

    // 2. tools/list
    let tools = mcp::handle_request(&json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list"
    }))
    .expect("tools/list response");
    let tool_arr = tools["result"]["tools"].as_array().expect("tools array");
    assert!(tool_arr.len() >= 7);

    // 3. List GK3 printers
    let printers = mcp::handle_request(&json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "amber_list_printers",
            "arguments": { "query": "gk3" }
        }
    }))
    .expect("list printers response");
    assert_eq!(printers["result"]["isError"], false);
    let txt = printers["result"]["content"][0]["text"].as_str().unwrap();
    assert!(txt.contains("uniformation-gk3-ultra"));

    // 4. Check miniature model
    let chk = mcp::handle_request(&json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/call",
        "params": {
            "name": "amber_check_model",
            "arguments": { "path": mini.to_string_lossy() }
        }
    }))
    .expect("check model response");
    assert_eq!(chk["result"]["isError"], false);

    // 5. Full slice workflow (miniature + hollowed bust -> GK3 Ultra .ctb + verify)
    let sliced = mcp::handle_request(&json!({
        "jsonrpc": "2.0",
        "id": 5,
        "method": "tools/call",
        "params": {
            "name": "amber_slice_workflow",
            "arguments": {
                "models": [mini.to_string_lossy(), bust.to_string_lossy()],
                "output": out_ctb.to_string_lossy(),
                "printer": "uniformation-gk3-ultra",
                "layer_mm": 0.20,
                "hollow_mm": 2.0,
                "infill": "lattice",
                "vent_cups": true,
                "supports": "medium",
                "raft": "skate",
                "verify": true
            }
        }
    }))
    .expect("slice workflow response");
    assert_eq!(
        sliced["result"]["isError"], false,
        "MCP slice workflow failed: {sliced}"
    );
    let body: serde_json::Value =
        serde_json::from_str(sliced["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["verification"]["ok"], true);
    assert_eq!(body["verification"]["res_x"], 15120);
    assert_eq!(body["verification"]["res_y"], 6230);

    // 6. Verify file explicitly
    let ver = mcp::handle_request(&json!({
        "jsonrpc": "2.0",
        "id": 6,
        "method": "tools/call",
        "params": {
            "name": "amber_verify_file",
            "arguments": {
                "path": out_ctb.to_string_lossy(),
                "printer": "uniformation-gk3-ultra"
            }
        }
    }))
    .expect("verify response");
    assert_eq!(ver["result"]["isError"], false);
    let vbody: serde_json::Value =
        serde_json::from_str(ver["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(vbody["ok"], true);

    let _ = std::fs::remove_dir_all(&dir);
}

/// Build a high-poly sculpted large model (~100K triangles, 120x80x110 mm) with:
/// - Sculpted skin ripples/wrinkles on the upper surface (must NOT trigger false red spots)
/// - An upper jaw overhanging 2.0 mm directly above a lower jaw (must get model-to-model bridge supports)
/// - A broad tilted underside lifted above the bed (must generate tree supports + skate raft fast)
fn build_large_sculpted_model() -> Mesh {
    let mut m = Mesh::empty();
    // High-resolution sculpted body sphere/ellipsoid (220 x 220 grid = 96,800 triangles)
    // with 0.35 mm sculpted skin ripples on the upper hemisphere.
    let nu = 220usize;
    let nv = 220usize;
    let base = m.vertices.len() as u32;
    for j in 0..=nv {
        let v = j as f32 / nv as f32;
        let phi = v * std::f32::consts::PI; // 0 (top) .. PI (bottom)
        let sin_p = phi.sin();
        let cos_p = phi.cos();
        for i in 0..=nu {
            let u = i as f32 / nu as f32;
            let theta = u * std::f32::consts::TAU;
            // Add realistic 0.35 mm sculpted skin grooves on the upper/side surfaces
            let ripple = if cos_p > -0.15 {
                0.35 * (theta * 14.0).sin() * (phi * 28.0).sin() * sin_p
            } else {
                0.0
            };
            let rx = 55.0 + ripple;
            let ry = 34.0 + ripple;
            let rz = 46.0 + ripple * 0.5;
            let x = rx * sin_p * theta.cos();
            let y = ry * sin_p * theta.sin();
            let z = 54.0 + rz * cos_p;
            m.vertices.push([x, y, z]);
        }
    }
    let stride = (nu + 1) as u32;
    for j in 0..nv as u32 {
        for i in 0..nu as u32 {
            let a = base + j * stride + i;
            let b = a + 1;
            let c = a + stride;
            let d = c + 1;
            m.indices.extend_from_slice(&[a, c, b, b, c, d]);
        }
    }
    // Lower jaw shelf protruding on +X, and upper jaw hovering 2.0 mm directly above it
    // (classic trapped overhang that needs model-to-model bridge supports).
    append_box(&mut m, [40.0, -14.0, 50.0], [72.0, 14.0, 54.0]);
    append_box(&mut m, [42.0, -12.0, 56.0], [70.0, 12.0, 61.0]);
    m
}

#[test]
fn large_high_poly_sculpted_model_supports_fast_clean_and_model_to_model() {
    let mesh = build_large_sculpted_model();
    assert!(mesh.triangle_count() >= 95_000);

    let mut doc = amber::scene::Document::new();
    let id = doc.add_mesh("whale_sculpt.stl".into(), mesh);
    doc.selection = amber::scene::Selection::Object(id);
    if let Some(obj) = doc.object_mut(id) {
        obj.support.platform_only = false;
        obj.support.raft = true;
        obj.support.raft_kind = amber::supports::RaftKind::Skate;
    }

    let t0 = std::time::Instant::now();
    let ok = doc.add_auto_supports();
    let t_auto = t0.elapsed();
    assert!(
        ok,
        "auto supports should place tips on large sculpted model"
    );

    let t1 = std::time::Instant::now();
    let forests = doc.routed_forests();
    let t_route = t1.elapsed();
    assert_eq!(forests.len(), 1);
    let routed = &forests[0].1;

    let t2 = std::time::Instant::now();
    let gaps = doc.unsupported_spots(id);
    let t_gaps = t2.elapsed();

    let stats = doc.support_stats(id);
    eprintln!(
        "Large ~100K-tri sculpted model: auto={:.2}s route+raft={:.2}s gaps={:.2}s | tips={} on_model={} failed={} unsupported={} raft_tris={}",
        t_auto.as_secs_f32(),
        t_route.as_secs_f32(),
        t_gaps.as_secs_f32(),
        stats.tips,
        stats.on_model,
        stats.failed,
        gaps.len(),
        routed.raft.as_ref().map_or(0, |r| r.triangle_count()),
    );

    // Must complete quickly without hanging or crashing.
    assert!(
        t_auto.as_secs_f32() < 15.0 && t_route.as_secs_f32() < 15.0 && t_gaps.as_secs_f32() < 10.0,
        "large model support pipeline too slow: auto={t_auto:?} route={t_route:?} gaps={t_gaps:?}"
    );
    // Must generate a valid skate raft.
    assert!(
        routed.raft.as_ref().is_some_and(|r| r.triangle_count() > 0),
        "expected non-empty skate raft"
    );
    // Trapped upper jaw above lower jaw must get model-to-model supports!
    assert!(
        stats.on_model > 0,
        "expected model-to-model supports between upper and lower jaw, got 0"
    );
    // Upper hemisphere sculpted skin ripples (z > 82 mm) should NOT produce false tips!
    let top_false_tips = doc
        .supports
        .iter()
        .filter(|s| s.object_id == id && doc.support_world(s).0.z > 82.0)
        .count();
    assert_eq!(
        top_false_tips, 0,
        "sculpted ripples on upper surface should not generate support tips, got {top_false_tips}"
    );
}
