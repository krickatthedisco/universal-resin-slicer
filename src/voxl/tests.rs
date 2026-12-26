use super::*;
use crate::mesh::box_mesh;
use glam::Mat4;

/// A scene from its chunks, each stored plain or packed in turn.
fn scene(version: u16, chunks: &[(&[u8; 4], u16, Vec<u8>)]) -> Vec<u8> {
    let mut out = b"VOXL".to_vec();
    out.extend_from_slice(&version.to_le_bytes());
    out.extend_from_slice(&[0, 0]);
    out.extend_from_slice(&(chunks.len() as u32).to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    let mut at = HEADER + chunks.len() * ENTRY;
    let mut body = Vec::new();
    for (k, (tag, index, bytes)) in chunks.iter().enumerate() {
        let packed = if k % 2 == 0 {
            bytes.clone()
        } else {
            let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), Default::default());
            zlib.write_all(bytes).unwrap();
            zlib.finish().unwrap()
        };
        out.extend_from_slice(*tag);
        out.extend_from_slice(&index.to_le_bytes());
        out.extend_from_slice(&((k % 2) as u16).to_le_bytes());
        for n in [at, packed.len(), bytes.len()] {
            out.extend_from_slice(&(n as u32).to_le_bytes());
        }
        at += packed.len();
        body.extend(packed);
    }
    out.extend(body);
    out
}

fn text(v: &Value) -> Vec<u8> {
    serde_json::to_vec(v).unwrap()
}

fn xyz(x: f32, y: f32, z: f32) -> Value {
    json!({ "x": x, "y": y, "z": z })
}

fn entry(id: &str, at: Value, turn: Value, scale: Value) -> Value {
    json!({
        "id": id, "name": id, "visible": true, "color": "#fff", "polygonCount": 12,
        "transform": { "position": at, "rotation": turn, "scale": scale },
        "mesh": { "mode": "embedded-chunk", "fileName": "m.stl" }
    })
}

fn stl(size: [f32; 3]) -> Vec<u8> {
    // Off the middle, as nothing says it must be on it.
    mesh::stl_bytes(&box_mesh(
        [3.0, 4.0, 5.0],
        [3.0 + size[0], 4.0 + size[1], 5.0 + size[2]],
    ))
}

fn machine() -> Machine {
    Machine::from_profile(catalog::find("elegoo-saturn-4-ultra-12k").unwrap())
}

fn bounds(obj: &crate::scene::Object) -> (Vec3, Vec3) {
    Document::world_bounds(obj).unwrap()
}

fn close(a: Vec3, b: Vec3) -> bool {
    (a - b).abs().max_element() < 1e-2
}

#[test]
fn models_come_in_where_and_how_they_stand() {
    let m = machine();
    let middle = Vec3::new(m.size_x, m.size_y, 0.0) * 0.5;
    let turn = Vec3::new(0.5, -0.3, 1.1);
    let models = json!([
        entry(
            "cube",
            xyz(10.0, -5.0, 4.0),
            xyz(0.0, 0.0, 0.0),
            xyz(1.0, 1.0, 1.0)
        ),
        entry(
            "turned",
            xyz(-20.0, 8.0, 12.0),
            xyz(turn.x, turn.y, turn.z),
            xyz(1.5, 1.0, -2.0)
        ),
    ]);
    let data = scene(
        2,
        &[
            (b"MODL", 0, text(&models)),
            (b"MESH", 0, stl([6.0, 6.0, 8.0])),
            (b"MESH", 1, stl([4.0, 6.0, 8.0])),
            (b"????", 7, vec![1, 2, 3]),
        ],
    );
    let opened = read_bytes(&data, m).unwrap();
    let list = &opened.plate.objects;
    assert_eq!(list.len(), 2);
    assert!(!opened.known && opened.plate.more.is_empty());
    let (lo, hi) = bounds(&list[0]);
    assert!(close(lo, middle + Vec3::new(7.0, -8.0, 0.0)), "{lo}");
    assert!(close(hi, middle + Vec3::new(13.0, -2.0, 8.0)), "{hi}");
    // Scaled, then turned about the plate's X, then Y, then Z.
    let place = Mat4::from_translation(middle + Vec3::new(-20.0, 8.0, 12.0))
        * Mat4::from_rotation_z(turn.z)
        * Mat4::from_rotation_y(turn.y)
        * Mat4::from_rotation_x(turn.x)
        * Mat4::from_scale(Vec3::new(1.5, 1.0, -2.0));
    let ours = Document::matrix(&list[1]);
    for corner in [Vec3::new(2.0, 3.0, 4.0), Vec3::new(-2.0, 3.0, -4.0)] {
        let (a, b) = (
            place.transform_point3(corner),
            ours.transform_point3(corner),
        );
        assert!(close(a, b), "{a} {b}");
    }
}

#[test]
fn shared_meshes_plates_names_and_hidden_models_come_in() {
    let mut models = json!([
        entry(
            "first",
            xyz(0.0, 0.0, 4.0),
            xyz(0.0, 0.0, 0.0),
            xyz(1.0, 1.0, 1.0)
        ),
        entry(
            "copy",
            xyz(20.0, 0.0, 4.0),
            xyz(0.0, 0.0, 0.0),
            xyz(1.0, 1.0, 1.0)
        ),
        entry(
            "far a",
            xyz(500.0, 0.0, 4.0),
            xyz(0.0, 0.0, 0.0),
            xyz(1.0, 1.0, 1.0)
        ),
        entry(
            "far b",
            xyz(530.0, 0.0, 4.0),
            xyz(0.0, 0.0, 0.0),
            xyz(1.0, 1.0, 1.0)
        ),
        entry(
            "gone",
            xyz(0.0, 0.0, 0.0),
            xyz(0.0, 0.0, 0.0),
            xyz(1.0, 1.0, 1.0)
        ),
    ]);
    for k in 1..4 {
        models[k]["mesh"]["chunkIndex"] = 0.into();
    }
    models[1]["visible"] = false.into();
    models[2]["plateId"] = "b".into();
    models[3]["plateId"] = "b".into();
    models[0]["meshModifiers"] = json!({
        "hollowing": { "enabled": true, "mode": "infill", "infillMode": "pillar",
                       "shellThicknessMm": 1.5, "infillCellMm": 6.0, "infillBeamRadiusMm": 0.5 },
        "holePunches": [{ "id": "h" }]
    });
    let meta = json!({ "printer": { "version": 1, "printer": {
        "name": "Saturn 4 Ultra", "officialPresetId": "elegoo-saturn-4-ultra",
        "buildVolumeMm": { "width": 218.88, "depth": 122.88, "height": 220 } } } });
    let state = json!({
        "plates": [{ "id": "a", "name": "Knights" }, { "id": "b" }], "activePlateId": "b"
    });
    let chunks = [
        (b"META", 0, text(&meta)),
        (b"SCNE", 0, text(&state)),
        (b"MODL", 0, text(&models)),
        (b"MESH", 0, stl([6.0, 6.0, 8.0])),
    ];
    let other = Machine::photon_m3_max();
    let opened = read_bytes(&scene(3, &chunks), other).unwrap();
    assert!(opened.known);
    assert_eq!(opened.plate.machine_id, "elegoo-saturn-4-ultra-12k");
    let m = machine();
    let plate = &opened.plate;
    assert_eq!(plate.names, ["Knights", "Plate 2"]);
    assert_eq!(
        (plate.shown, plate.objects.len(), plate.more.len()),
        (1, 2, 1)
    );
    // Not printed there, so beside the plate here.
    assert!(bounds(&plate.objects[1]).0.x > m.size_x);
    let first = &plate.objects[0];
    assert!(first.hollow && first.wall_mm == 1.5);
    assert_eq!(first.infill, InfillPattern::Pillars);
    assert_eq!(
        (first.infill_spacing_mm, first.infill_thickness_mm),
        (6.0, 1.0)
    );
    // The second plate's two, as far apart, in its middle.
    let [a, b] = [0, 1].map(|k| plate.more[0].objects[k].position);
    assert!((b.x - a.x - 30.0).abs() < 1e-3);
    assert!(((a.x + b.x) * 0.5 - m.size_x * 0.5).abs() < 1e-3);
    assert!(opened.notes.iter().any(|n| n.contains("no mesh")));
    assert!(opened.notes.iter().any(|n| n.contains("holes")));
    // Before meshes were shared each model had its own: no guessing.
    assert_eq!(
        read_bytes(&scene(2, &chunks), other)
            .unwrap()
            .plate
            .objects
            .len(),
        1
    );
}

#[test]
fn positions_can_count_from_the_plates_corner() {
    let m = machine();
    let models = json!([entry(
        "c",
        xyz(30.0, 20.0, 4.0),
        xyz(0.0, 0.0, 0.0),
        xyz(1.0, 1.0, 1.0)
    )]);
    let data = scene(
        2,
        &[
            (b"MODL", 0, text(&models)),
            (b"MESH", 0, stl([6.0, 6.0, 8.0])),
            (
                b"EXTD",
                0,
                text(&json!({ "plateOriginMode": "front_left" })),
            ),
        ],
    );
    let at = read_bytes(&data, m).unwrap().plate.objects[0].position;
    assert!(close(at, Vec3::new(30.0, 20.0, 4.0)), "{at}");
}

/// Every kind of support DragonFruit has, under and beside a slab.
fn all_supports() -> Value {
    let cone = |x: f32, y: f32, z: f32, up: f32| {
        json!({ "id": "c", "pos": xyz(x, y, z), "normal": xyz(0.0, 0.0, up),
                "profile": { "type": "disk", "contactDiameterMm": 0.4, "bodyDiameterMm": 1.0,
                             "lengthMm": 2.0, "penetrationMm": 0.1 } })
    };
    let root = |id: &str, x: f32, y: f32| {
        json!({ "id": id, "modelId": "slab",
                "transform": { "pos": xyz(x, y, 0.0), "rot": { "x": 0, "y": 0, "z": 0, "w": 1 } },
                "diameter": 4.0, "diskHeight": 0.5, "coneHeight": 1.5 })
    };
    let joint = |x: f32, y: f32, z: f32| json!({ "id": "j", "pos": xyz(x, y, z), "diameter": 1.2 });
    let knot = |id: &str, x: f32, y: f32, z: f32| json!({ "id": id, "parentShaftId": "s", "pos": xyz(x, y, z), "diameter": 1.2 });
    json!({
        "version": 1,
        "meta": { "source": "dragonfruit", "objectCenter": xyz(0.0, 0.0, 0.0) },
        "roots": [root("r1", 0.0, 0.0), root("r2", 10.0, 0.0)],
        "trunks": [
            { "id": "t1", "modelId": "slab", "rootId": "r1", "contactCone": cone(0.0, 0.0, 20.0, 1.0),
              "segments": [
                  { "id": "s1", "diameter": 1.0, "topJoint": joint(0.0, 0.0, 9.0) },
                  { "id": "s2", "diameter": 1.0, "topJoint": joint(0.0, 0.0, 18.0) } ] },
            { "id": "t2", "modelId": "slab", "rootId": "r2", "contactCone": cone(10.0, 0.0, 20.0, 1.0),
              "segments": [ { "id": "s3", "diameter": 1.0 } ] }
        ],
        "knots": [
            knot("k1", 0.0, 0.0, 10.0), knot("k2", 10.0, 0.0, 12.0),
            knot("k3", 0.0, 0.0, 15.0), knot("k4", 10.0, 0.0, 6.0), knot("k5", 0.0, 0.0, 6.0)
        ],
        "branches": [
            { "id": "b1", "modelId": "slab", "parentKnotId": "k1", "contactCone": cone(5.0, 0.0, 20.0, 1.0),
              "segments": [ { "id": "s4", "diameter": 0.8, "type": "bezier", "resolution": 8,
                              "controlPoint1": xyz(2.0, 0.0, 12.0), "controlPoint2": xyz(5.0, 0.0, 14.0),
                              "topJoint": joint(5.0, 0.0, 18.0) } ] }
        ],
        "leaves": [ { "id": "l1", "modelId": "slab", "parentKnotId": "k3",
                      "contactCone": cone(-2.0, 0.0, 20.0, 1.0) } ],
        "braces": [ { "id": "x1", "modelId": "slab", "startKnotId": "k5", "endKnotId": "k2",
                      "profile": { "diameter": 0.8 } } ],
        "stumps": [ { "id": "u1", "modelId": "slab", "rootPos": xyz(0.0, 10.0, 0.0),
                      "rootBaseDiameter": 2.0, "rootTopDiameter": 1.5, "rootHeight": 1.0,
                      "joint": joint(0.0, 10.0, 1.0),
                      "segments": [ { "id": "s5", "diameter": 1.0, "topJoint": joint(0.0, 10.0, 18.0) } ],
                      "contactCone": cone(0.0, 10.0, 20.0, 1.0) } ],
        "sticks": [ { "id": "i1", "modelId": "slab", "segments": [],
                      "contactConeA": cone(5.0, 5.0, 24.0, -1.0), "contactConeB": cone(5.0, 5.0, 34.0, 1.0) } ],
        "twigs": [ { "id": "w1", "modelId": "slab",
                     "segments": [ { "id": "s6", "diameter": 0.6 } ],
                     "contactDiskA": { "pos": xyz(8.0, 5.0, 24.0) },
                     "contactDiskB": { "pos": xyz(8.0, 5.0, 27.0) } } ],
        "kickstands": [ { "root": root("r3", 15.0, 0.0), "hostKnot": knot("k9", 10.0, 0.0, 8.0),
                          "kickstand": { "id": "q1", "modelId": "slab", "rootId": "r3", "hostKnotId": "k9",
                              "segments": [ { "id": "s7", "diameter": 1.0, "topJoint": joint(15.0, 0.0, 4.0) } ],
                              "profile": { "bodyDiameterMm": 1.0, "terminalStartDiameterMm": 1.0,
                                           "terminalEndDiameterMm": 0.8 } } } ]
    })
}

#[test]
fn every_kind_of_support_comes_in_solid_and_joined_up() {
    let m = machine();
    let models = json!([entry(
        "slab",
        xyz(5.0, 5.0, 22.0),
        xyz(0.0, 0.0, 0.0),
        xyz(1.0, 1.0, 1.0)
    )]);
    let data = scene(
        2,
        &[
            (b"MODL", 0, text(&models)),
            (b"MESH", 0, stl([20.0, 16.0, 4.0])),
            (b"SUPP", 0, text(&all_supports())),
        ],
    );
    let opened = read_bytes(&data, m).unwrap();
    let list = &opened.plate.objects;
    assert_eq!(list.len(), 2);
    let supports = &list[1];
    assert_eq!(supports.name, "slab supports");
    // They move with their model, and are solid.
    assert_eq!(supports.assembly_id(), list[0].assembly_id());
    let health = supports.mesh.health();
    assert!(health.closed() && health.flipped == 0, "{health:?}");
    let ball = ball(Vec3::new(1.0, 2.0, 3.0), 2.0);
    let whole = ball.volume_mm3() / (4.0 / 3.0 * std::f32::consts::PI * 8.0);
    assert!((0.9..1.0).contains(&whole), "{whole}");
    let (lo, hi) = bounds(supports);
    assert!(
        lo.z.abs() < 1e-3 && (33.9..34.3).contains(&hi.z),
        "{lo} {hi}"
    );
    let shells = crate::mesh::connected_shells(&supports.mesh).len();
    assert!(shells > 30, "{shells} pieces");

    // Sliced, everything from the plate to the slab hangs together: only
    // the slab's own first layer could start in the air, and it does not.
    let mut doc = Document::new();
    doc.load_plate(opened.plate.objects, Vec::new(), Vec::new());
    let settings = crate::printer::PrintSettings::default();
    let solids = doc.solids();
    let sliced = crate::slice::slice(crate::slice::Request {
        solids: &solids,
        drains: &[],
        machine: m,
        settings: &settings,
        cancel: None,
        progress: None,
    })
    .unwrap();
    let adrift: Vec<_> = sliced.layers.iter().flat_map(|l| &l.islands).collect();
    assert!(adrift.is_empty(), "{adrift:?}");
    assert!(sliced.layers.iter().all(|l| l.nonzero > 0));
}

#[test]
fn what_amber_writes_it_reads_back() {
    let m = machine();
    let parts = vec![
        (
            "Rook".to_string(),
            box_mesh([20.0, 30.0, 0.0], [32.0, 41.0, 25.0]),
        ),
        (
            "Supports".to_string(),
            box_mesh([50.0, 30.0, 0.0], [51.0, 31.0, 9.0]),
        ),
    ];
    let data = to_bytes(&parts, "Supports", m).unwrap();
    // As DragonFruit wants it: version 2, a support model marked as one.
    assert_eq!((&data[..4], u16_at(&data, 4)), (&b"VOXL"[..], 2));
    let mut file = Container::open(&data).unwrap();
    let models = file.json(b"MODL").unwrap();
    assert!(models[0]["isSupportGeometry"].is_null());
    assert_eq!(models[1]["isSupportGeometry"], true);
    for tag in [b"META", b"SCNE", b"SUPP", b"EXTD"] {
        assert!(file.json(tag).unwrap().is_object());
    }
    let back = read_bytes(&data, m).unwrap().plate.objects;
    for (obj, (name, mesh)) in back.iter().zip(&parts) {
        assert_eq!(&obj.name, name);
        let (lo, hi) = mesh.bounds().unwrap();
        let (a, b) = bounds(obj);
        assert!(close(a, Vec3::from_array(lo)) && close(b, Vec3::from_array(hi)));
    }
    // The supports belong to the model again.
    assert_eq!(back[0].assembly_id(), back[1].assembly_id());
}

#[test]
fn damaged_scenes_are_refused_not_crashed_on() {
    let m = machine();
    let models = json!([entry(
        "slab",
        xyz(5.0, 5.0, 22.0),
        xyz(0.0, 0.0, 0.0),
        xyz(1.0, 1.0, 1.0)
    )]);
    let good = scene(
        2,
        &[
            (b"MODL", 0, text(&models)),
            (b"MESH", 0, stl([20.0, 16.0, 4.0])),
            (b"SUPP", 0, text(&all_supports())),
            (b"SCNE", 0, text(&json!({ "plates": [{ "id": "a" }] }))),
        ],
    );
    assert!(read_bytes(&good, m).is_ok());
    let says = |data: &[u8]| format!("{:#}", read_bytes(data, m).err().unwrap());
    assert!(says(b"{\"magic\":\"VOXL\"}").contains("first release"));
    assert!(says(b"PK\x03\x04").contains("not a DragonFruit scene"));
    let mut newer = good.clone();
    newer[4] = 4;
    assert!(says(&newer).contains("newer DragonFruit"));
    // A chunk that says it unpacks to nearly 4 GB.
    let mut huge = good.clone();
    huge[HEADER + 16..HEADER + 20].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(says(&huge).contains("unpacks to"));
    for cut in (0..good.len()).step_by(37) {
        let _ = read_bytes(&good[..cut], m);
    }
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    for _ in 0..600 {
        let mut bad = good.clone();
        for _ in 0..3 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let span = if seed & 1 == 0 { 100 } else { bad.len() };
            let at = (seed >> 8) as usize % span;
            bad[at] = (seed >> 40) as u8;
        }
        let _ = read_bytes(&bad, m);
    }
}
