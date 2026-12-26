use super::*;
use std::f32::consts::PI;

/// A picture that runs from black on the left to white on the right.
fn ramp(width: u32, height: u32) -> Picture {
    let gray = (0..height)
        .flat_map(|_| (0..width).map(move |x| x as f32 / (width - 1) as f32))
        .collect();
    Picture::from_gray(width, height, gray).unwrap()
}

/// White with a black square in the middle.
fn spot(width: u32, height: u32) -> Picture {
    let gray = (0..height)
        .flat_map(|y| {
            (0..width).map(move |x| {
                let (dx, dy) = (
                    (x as f32 + 0.5) / width as f32 - 0.5,
                    (y as f32 + 0.5) / height as f32 - 0.5,
                );
                if dx.abs() < 0.15 && dy.abs() < 0.15 {
                    0.0
                } else {
                    1.0
                }
            })
        })
        .collect();
    Picture::from_gray(width, height, gray).unwrap()
}

/// Every piece closed, wound one way and outside out, standing on the bed.
fn check(made: &Made, what: &str) {
    assert!(!made.pieces.is_empty(), "{what}: nothing made");
    let mut group_lo_x = f32::INFINITY;
    let mut group_hi_x = f32::NEG_INFINITY;
    let mut prev_hi_x: Option<f32> = None;
    for piece in &made.pieces {
        let m = &piece.mesh;
        assert!(m.triangle_count() > 0, "{what}: {} is empty", piece.name);
        let health = m.health();
        assert!(health.closed(), "{what}: {} {health:?}", piece.name);
        assert_eq!(health.flipped, 0, "{what}: {} {health:?}", piece.name);
        assert!(
            m.signed_volume_mm3() > 0.0,
            "{what}: {} inside out",
            piece.name
        );
        let (lo, hi) = m.bounds().unwrap();
        assert!(
            lo[2].abs() < 1e-4,
            "{what}: {} floats at {}",
            piece.name,
            lo[2]
        );
        assert!(
            (lo[1] + hi[1]).abs() < 1e-3,
            "{what}: {} is off centre in Y",
            piece.name
        );
        if let Some(prev) = prev_hi_x {
            assert!(
                prev < lo[0],
                "{what}: {} overlaps previous piece ({prev} >= {})",
                piece.name,
                lo[0]
            );
        }
        prev_hi_x = Some(hi[0]);
        group_lo_x = group_lo_x.min(lo[0]);
        group_hi_x = group_hi_x.max(hi[0]);
    }
    assert!(
        (group_lo_x + group_hi_x).abs() < 1e-3,
        "{what}: pieces are off centre in X ({group_lo_x}..{group_hi_x})"
    );
}

fn size(m: &Mesh) -> [f32; 3] {
    let (lo, hi) = m.bounds().unwrap();
    [hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]]
}

/// Quick settings: coarse samples keep the tests fast.
fn quick(shape: Shape) -> Litho {
    Litho {
        shape,
        step_mm: 0.6,
        ..Litho::default()
    }
}

#[test]
fn a_flat_plate_is_as_big_as_asked_and_reads_from_the_front() {
    let s = Litho {
        width_mm: 40.0,
        frame_mm: 2.0,
        bevel: false,
        step_mm: 0.5,
        ..Litho::default()
    };
    let made = make(&[ramp(80, 60)], None, &s).unwrap();
    check(&made, "flat");
    let m = &made.pieces[0].mesh;
    // 40 wide, and as tall as the picture keeps its shape: 36 × 27 inside
    // a 2 mm frame.
    let [x, y, z] = size(m);
    assert!(
        (x - 40.0).abs() < 0.02 && (z - 31.0).abs() < 0.02,
        "{x} {z}"
    );
    assert!((y - s.frame_thick_mm).abs() < 0.01, "{y}");
    // Seen from the front (−y), −x is on the left, where the picture is
    // black: thickest there, thinnest on the right.
    let depth_at = |x: f32| {
        m.vertices
            .iter()
            .filter(|v| (v[0] - x).abs() < 0.3 && (v[2] - 15.0).abs() < 0.3)
            .fold(f32::MIN, |d, v| d.max(v[1]))
    };
    let front = m.vertices.iter().map(|v| v[1]).fold(f32::MAX, f32::min);
    assert!((depth_at(-17.0) - front - 3.0).abs() < 0.1);
    assert!((depth_at(17.0) - front - 0.8).abs() < 0.1);
    // The plain front is drawn in strips: far fewer triangles than samples.
    let samples = (40.0 / 0.5) * (31.0 / 0.5);
    assert!((m.triangle_count() as f32) < 3.0 * samples);
}

#[test]
fn negative_and_outside_relief() {
    let base = Litho {
        width_mm: 40.0,
        frame_mm: 0.0,
        step_mm: 0.5,
        ..Litho::default()
    };
    // The deepest and shallowest points at a place across, partway up.
    let at = |m: &Mesh, x: f32| {
        m.vertices
            .iter()
            .filter(|v| (v[0] - x).abs() < 0.3 && (v[2] - 10.0).abs() < 0.3)
            .fold((f32::MAX, f32::MIN), |(lo, hi), v| {
                (lo.min(v[1]), hi.max(v[1]))
            })
    };
    let faces = |m: &Mesh| {
        let (lo, hi) = m.bounds().unwrap();
        (lo[1], hi[1])
    };
    let negative = Litho {
        negative: true,
        ..base.clone()
    };
    let made = make(&[ramp(80, 60)], None, &negative).unwrap();
    check(&made, "negative");
    let m = &made.pieces[0].mesh;
    let (front, _) = faces(m);
    // Black on the left is thin now, and white on the right thick.
    assert!(at(m, -19.0).1 - front < 1.0);
    assert!(at(m, 19.0).1 - front > 2.5);
    // Relief outside: the back is flat and the front carries the picture.
    let outside = Litho {
        relief_outside: true,
        ..base
    };
    let made = make(&[ramp(80, 60)], None, &outside).unwrap();
    check(&made, "outside");
    let m = &made.pieces[0].mesh;
    let (_, back) = faces(m);
    assert!((back - at(m, -19.0).0 - 3.0).abs() < 0.15);
    assert!((back - at(m, 19.0).0 - 0.8).abs() < 0.15);
}

#[test]
fn every_outline_frame_and_hanger_makes_a_closed_plate() {
    let pic = spot(60, 60);
    for outline in Outline::ALL {
        for style in FrameStyle::ALL {
            let s = Litho {
                outline,
                frame_style: *style,
                width_mm: 50.0,
                corner_mm: 6.0,
                hanger: Hanger::Hole,
                ..quick(Shape::Flat)
            };
            let made = make(std::slice::from_ref(&pic), None, &s).unwrap();
            check(&made, &format!("{outline:?} {style:?}"));
            // The hanger tab sits above the plate, or in a heart's dip.
            let tall = size(&made.pieces[0].mesh)[2];
            assert!(tall > 50.5 || outline.dips(), "{outline:?}: {tall}");
        }
    }
    for hanger in Hanger::ALL {
        for stand in Stand::ALL {
            let s = Litho {
                hanger: *hanger,
                stand: *stand,
                outline: Outline::Heart,
                width_mm: 60.0,
                ..quick(Shape::Flat)
            };
            let made = make(std::slice::from_ref(&pic), None, &s).unwrap();
            check(&made, &format!("{hanger:?} {stand:?}"));
            if *stand == Stand::Foot {
                // The foot reaches out front and back.
                assert!(size(&made.pieces[0].mesh)[1] >= 29.9);
            }
        }
    }
}

#[test]
fn curved_plates_keep_their_arc() {
    for curve in [30.0f32, 120.0, 300.0] {
        let s = Litho {
            shape: Shape::Curved,
            width_mm: 90.0,
            frame_mm: 3.0,
            curve_deg: curve,
            stand: Stand::Foot,
            hanger: Hanger::Loop,
            ..quick(Shape::Curved)
        };
        let made = make(&[ramp(60, 40)], None, &s).unwrap();
        check(&made, &format!("{curve}°"));
        assert!(made.notes.is_empty(), "{:?}", made.notes);
        // Without the foot and loop, the outside's arc is the plate's
        // width, so its radius follows.
        let bare = Litho {
            stand: Stand::None,
            hanger: Hanger::None,
            ..s
        };
        let m = &make(&[ramp(60, 40)], None, &bare).unwrap().pieces[0].mesh;
        let radius = 90.0 / curve.to_radians();
        let (lo, hi) = m.bounds().unwrap();
        let axis = [(lo[0] + hi[0]) * 0.5, lo[1] + radius];
        let (mut outer, mut inner) = (0.0f32, f32::MAX);
        for v in &m.vertices {
            let d = (v[0] - axis[0]).hypot(v[1] - axis[1]);
            outer = outer.max(d);
            inner = inner.min(d);
        }
        assert!(
            (outer - radius).abs() < 2e-3 * radius,
            "{curve}°: {outer} vs {radius}"
        );
        assert!(
            (radius - inner - bare.frame_thick_mm).abs() < 0.02,
            "{curve}°: {inner}"
        );
    }
    // Too tight a curve for its thickness is eased, with a note.
    let tight = Litho {
        shape: Shape::Curved,
        width_mm: 20.0,
        thickest_mm: 5.0,
        frame_thick_mm: 5.0,
        curve_deg: 330.0,
        ..quick(Shape::Curved)
    };
    let made = make(&[ramp(20, 20)], None, &tight).unwrap();
    check(&made, "tight");
    assert_eq!(made.notes.len(), 1);
}

#[test]
fn lamps_are_as_big_as_asked() {
    let pic = spot(90, 60);
    let cases = [
        (Shape::Cylinder, [80.0, 80.0, 100.0]),
        (Shape::Lampshade, [110.0, 110.0, 100.0]),
        (Shape::Cube, [80.0, 60.0, 100.0]),
        (Shape::Globe, [100.0, 100.0, 0.0]),
    ];
    for (shape, want) in cases {
        let s = Litho {
            height_mm: 100.0,
            cube_mm: [80.0, 60.0],
            ..quick(shape)
        };
        let made = make(std::slice::from_ref(&pic), None, &s).unwrap();
        check(&made, &format!("{shape:?}"));
        let got = size(&made.pieces[0].mesh);
        for axis in 0..3 {
            if want[axis] > 0.0 {
                assert!(
                    (got[axis] - want[axis]).abs() < 0.01 * want[axis] + 0.05,
                    "{shape:?}: {got:?}"
                );
            }
        }
    }
    // A prism of six 45 mm sides is 90 mm across its corners.
    let made = make(std::slice::from_ref(&pic), None, &quick(Shape::Prism)).unwrap();
    check(&made, "prism");
    let got = size(&made.pieces[0].mesh);
    assert!((got[0] - 90.0).abs() < 0.05, "{got:?}");
    // A globe a hair under 100 mm tall: its opening is cut off the bottom.
    let made = make(std::slice::from_ref(&pic), None, &quick(Shape::Globe)).unwrap();
    let tall = size(&made.pieces[0].mesh)[2];
    let cut = 50.0 - (50.0f32 * 50.0 - 30.0 * 30.0).sqrt();
    assert!((tall - (100.0 - cut)).abs() < 0.5, "{tall}");
}

/// How deep the wall of a lamp `radius` round is at `angle` degrees round
/// from +x, halfway up: where a cut across it there reaches furthest in.
fn wall_at(m: &Mesh, radius: f32, angle: f32) -> f32 {
    let (lo, hi) = m.bounds().unwrap();
    let c = [(lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5];
    let z = (lo[2] + hi[2]) * 0.5 + 0.0123;
    let a = angle.to_radians();
    let mut deepest = 0.0f32;
    for t in m.indices.chunks(3) {
        let p = [0, 1, 2].map(|j| m.vertices[t[j] as usize]);
        for e in 0..3 {
            let (p0, p1) = (p[e], p[(e + 1) % 3]);
            if (p0[2] - z) * (p1[2] - z) >= 0.0 {
                continue;
            }
            let f = (z - p0[2]) / (p1[2] - p0[2]);
            let x = p0[0] + f * (p1[0] - p0[0]) - c[0];
            let y = p0[1] + f * (p1[1] - p0[1]) - c[1];
            let off = (y.atan2(x) - a + PI).rem_euclid(2.0 * PI) - PI;
            if off.abs() < 0.04 {
                deepest = deepest.max(radius - x.hypot(y));
            }
        }
    }
    deepest
}

#[test]
fn the_picture_faces_the_front_and_turns_over_with_a_hanging_lamp() {
    // A dark square in the middle of the picture comes out thickest at
    // the front, −y, and thin at the back.
    let s = Litho {
        height_mm: 60.0,
        frame_mm: 2.0,
        ..quick(Shape::Cylinder)
    };
    let made = make(&[spot(120, 40)], None, &s).unwrap();
    let m = &made.pieces[0].mesh;
    assert!(wall_at(m, 40.0, -90.0) > 2.8, "{}", wall_at(m, 40.0, -90.0));
    assert!(wall_at(m, 40.0, 90.0) < 1.0);
    // The picture runs left to right counterclockwise seen from above, so
    // the seam is at the back: its left edge, black, just past 90°.
    let made = make(&[ramp(120, 40)], None, &s).unwrap();
    let m = &made.pieces[0].mesh;
    assert!(wall_at(m, 40.0, 100.0) > wall_at(m, 40.0, 80.0) + 1.5);
    // Hanging from its socket it prints upside down, so the seam prints
    // at the front and the picture runs the other way; turned over to
    // hang, it is just like the standing one.
    let hanging = Litho {
        fitting: Fitting::Socket,
        at_top: true,
        socket: Socket::E14,
        ..s.clone()
    };
    let made = make(&[ramp(120, 40)], None, &hanging).unwrap();
    check(&made, "hanging");
    let m = &made.pieces[0].mesh;
    assert!(wall_at(m, 40.0, -100.0) > wall_at(m, 40.0, -80.0) + 1.5);
    let made = make(&[spot(120, 40)], None, &hanging).unwrap();
    assert!(wall_at(&made.pieces[0].mesh, 40.0, 90.0) > 2.8);
    // A cube's sides keep their pictures the right way round too.
    let cube = Litho {
        height_mm: 50.0,
        frame_mm: 2.0,
        ..quick(Shape::Cube)
    };
    let made = make(&[spot(60, 40), ramp(60, 40)], None, &cube).unwrap();
    let m = &made.pieces[0].mesh;
    assert!(wall_at(m, 40.0, -90.0) > 2.8, "front shows the spot");
    let made = make(
        &[spot(60, 40), ramp(60, 40)],
        None,
        &Litho {
            fitting: Fitting::Socket,
            at_top: true,
            ..cube
        },
    )
    .unwrap();
    check(&made, "hanging cube");
    assert!(
        wall_at(&made.pieces[0].mesh, 40.0, 90.0) > 2.8,
        "turned over"
    );
}

#[test]
fn fittings_bases_and_notches_close() {
    let pic = spot(60, 60);
    for shape in [
        Shape::Cylinder,
        Shape::Lampshade,
        Shape::Prism,
        Shape::Cube,
        Shape::Globe,
    ] {
        for fitting in Fitting::ALL {
            for notch in [false, true] {
                for spokes in [0, 3] {
                    let s = Litho {
                        fitting: *fitting,
                        notch,
                        spokes,
                        height_mm: 60.0,
                        socket: Socket::E14,
                        ..quick(shape)
                    };
                    let made = make(std::slice::from_ref(&pic), None, &s).unwrap();
                    check(
                        &made,
                        &format!("{shape:?} {fitting:?} notch {notch} spokes {spokes}"),
                    );
                    if *fitting == Fitting::Light {
                        // The base raises the lamp by the light's height.
                        let tall = size(&made.pieces[0].mesh)[2];
                        assert!(
                            tall > 60.0 + 15.0 || shape == Shape::Globe,
                            "{shape:?}: {tall}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn cubes_and_prisms_take_a_picture_a_side_and_a_lid() {
    let pics = [spot(40, 40), ramp(40, 40), spot(30, 50)];
    let s = Litho {
        lid: true,
        height_mm: 50.0,
        cube_mm: [60.0, 50.0],
        ..quick(Shape::Cube)
    };
    let made = make(&pics, None, &s).unwrap();
    check(&made, "cube with lid");
    assert_eq!(made.pieces.len(), 2);
    // The lid slides into the groove round the top with 45° wedge corners
    // that fill the cube's top back corners and sit flush with its top rim.
    // It prints standing upside down with its widest back edge on the bed.
    let lid = &made.pieces[1].mesh;
    let [x, y, z] = size(lid);
    let wall = s.frame_thick_mm.max(s.thickest_mm);
    let want_x = s.cube_mm[0];
    let want_y = 2.0 + wall + 2.0 * s.lid_fit_mm;
    let want_z = s.cube_mm[1] - (wall + 1.0);
    assert!(
        (x - want_x).abs() < 0.05 && (z - want_z).abs() < 0.05,
        "{x} {z} vs {want_x} {want_z}"
    );
    assert!((y - want_y).abs() < 0.05, "{y} vs {want_y}");
    let with_picture = make(&pics, Some(&spot(50, 40)), &s).unwrap();
    check(&with_picture, "cube with a picture on its lid");
    let panorama = Litho {
        panorama: true,
        lid: false,
        ..s.clone()
    };
    let made = make(&pics, None, &panorama).unwrap();
    check(&made, "panorama cube");
    assert_eq!(made.pieces.len(), 1);
    for sides in [3, 5, 8, 12] {
        let s = Litho {
            sides,
            side_mm: 30.0,
            height_mm: 40.0,
            ..quick(Shape::Prism)
        };
        check(&make(&pics, None, &s).unwrap(), &format!("{sides} sides"));
    }
}

#[test]
fn globes_close_or_vent_at_the_top_and_stand_flat() {
    let pic = ramp(80, 40);
    for top in Top::ALL {
        for whole_sphere in [true, false] {
            let s = Litho {
                top: *top,
                whole_sphere,
                globe_mm: 70.0,
                opening_mm: 40.0,
                ..quick(Shape::Globe)
            };
            let made = make(std::slice::from_ref(&pic), None, &s).unwrap();
            check(&made, &format!("{top:?}"));
            // Vents at the opening let resin in, however the top closes.
            let sealed = made.notes.iter().any(|n| n.contains("sealed"));
            assert!(!sealed, "{top:?}: {:?}", made.notes);
            // It stands on a flat ring: points on the bed from the inside
            // of the opening's rim to its outside.
            let m = &made.pieces[0].mesh;
            let (lo, hi) = m.bounds().unwrap();
            let c = [(lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5];
            let on_bed: Vec<f32> = m
                .vertices
                .iter()
                .filter(|v| v[2] < 1e-3)
                .map(|v| (v[0] - c[0]).hypot(v[1] - c[1]))
                .collect();
            let (near, far) = on_bed
                .iter()
                .fold((f32::MAX, 0.0f32), |(a, b), &r| (a.min(r), b.max(r)));
            assert!(near < 18.5 && far > 19.9, "{top:?}: {near} to {far}");
        }
    }
    // Small openings lean out a long way: a note says so.
    let s = Litho {
        opening_mm: 30.0,
        ..quick(Shape::Globe)
    };
    let made = make(std::slice::from_ref(&pic), None, &s).unwrap();
    assert!(
        made.notes.iter().any(|n| n.contains("opening")),
        "{:?}",
        made.notes
    );
    // Without them, a closed top seals the hollow it prints round.
    for top in Top::ALL {
        let s = Litho {
            top: *top,
            vents: false,
            globe_mm: 70.0,
            opening_mm: 40.0,
            ..quick(Shape::Globe)
        };
        let notes = make(std::slice::from_ref(&pic), None, &s).unwrap().notes;
        let sealed = notes.iter().any(|n| n.contains("sealed"));
        assert_eq!(sealed, *top != Top::Vent, "{top:?}: {notes:?}");
    }
}

#[test]
fn lampshades_stand_flat_on_their_rim() {
    let s = Litho {
        height_mm: 80.0,
        ..quick(Shape::Lampshade)
    };
    let made = make(&[ramp(80, 40)], None, &s).unwrap();
    check(&made, "lampshade");
    let m = &made.pieces[0].mesh;
    let (lo, hi) = m.bounds().unwrap();
    let c = [(lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5];
    // The rim's inside and outside both reach the bed.
    let radii: Vec<f32> = m
        .vertices
        .iter()
        .filter(|v| v[2] < 1e-3)
        .map(|v| (v[0] - c[0]).hypot(v[1] - c[1]))
        .collect();
    let lowest = radii.iter().copied().fold(f32::MAX, f32::min);
    let highest = radii.iter().copied().fold(0.0f32, f32::max);
    assert!(
        (highest - 55.0).abs() < 0.05 && lowest < 52.5,
        "{lowest} {highest}"
    );
}

#[test]
fn fine_detail_turns_to_shading() {
    // One-pixel stripes, far finer than the samples: the plate comes out
    // mid-gray all over instead of picking stripes at random.
    let (w, h) = (400u32, 100u32);
    let gray = (0..h)
        .flat_map(|_| (0..w).map(|x| (x % 2) as f32))
        .collect();
    let picture = Picture::from_gray(w, h, gray).unwrap();
    let s = Litho {
        width_mm: 20.0,
        frame_mm: 0.0,
        step_mm: 0.5,
        ..Litho::default()
    };
    let m = &make(&[picture], None, &s).unwrap().pieces[0].mesh;
    let front = m.vertices.iter().map(|v| v[1]).fold(f32::MAX, f32::min);
    let middle = (0.8 + 3.0) * 0.5;
    for v in m.vertices.iter().filter(|v| v[1] > front + 0.01) {
        assert!((v[1] - front - middle).abs() < 0.15, "{v:?}");
    }
}

#[test]
fn big_lamps_keep_to_the_sample_budget() {
    let s = Litho {
        shape: Shape::Cylinder,
        diameter_mm: 300.0,
        height_mm: 300.0,
        step_mm: 0.05,
        ..Litho::default()
    };
    let built = shapes::build(
        &s.sanitized(),
        &[ramp(400, 300)],
        None,
        Detail::Preview(100.0),
    )
    .unwrap();
    assert!(
        built.body.samples.len() < 15_000,
        "{}",
        built.body.samples.len()
    );
    // The full budget, worked out without building it.
    let corners = (PI * 300.0) * 300.0 / 0.05f32.max((PI * 300.0 * 300.0 / 1.6e6).sqrt()).powi(2);
    assert!(corners <= 1.7e6, "{corners}");
}

#[test]
fn previews_show_light_where_it_is_thin() {
    let s = Litho {
        width_mm: 60.0,
        frame_mm: 4.0,
        outline: Outline::Oval,
        ..Litho::default()
    };
    let Preview {
        size: [w, h], rgba, ..
    } = preview(&[ramp(90, 60)], &s, 200).unwrap();
    assert!(w <= 220 && h <= 220 && w > 100, "{w} × {h}");
    let px = |x: usize, y: usize| &rgba[(y * w + x) * 4..][..4];
    // The corners are outside the oval: clear.
    assert_eq!(px(0, 0)[3], 0);
    // Right of the middle is lighter than left of it.
    let (left, right) = (px(w / 3, h / 2), px(2 * w / 3, h / 2));
    assert!(left[3] == 255 && right[3] == 255);
    assert!(right[0] > left[0], "{left:?} {right:?}");
    for shape in Shape::ALL {
        let s = Litho {
            shape: *shape,
            ..Litho::default()
        };
        let Preview {
            size: [w, h], rgba, ..
        } = preview(&[spot(60, 40)], &s, 160).unwrap();
        assert_eq!(rgba.len(), w * h * 4, "{shape:?}");
        assert!(rgba.chunks(4).any(|p| p[3] == 255), "{shape:?}");
    }
}

#[test]
fn odd_settings_still_make_closed_pieces() {
    let s = Litho {
        width_mm: -5.0,
        height_mm: f32::NAN,
        thinnest_mm: 5.0,
        thickest_mm: 1.0,
        frame_mm: -3.0,
        curve_deg: 999.0,
        step_mm: f32::NAN,
        sides: 99,
        repeat: 0,
        ..Litho::default()
    };
    for shape in Shape::ALL {
        let s = Litho {
            shape: *shape,
            ..s.clone()
        };
        let made = make(&[ramp(3, 2)], None, &s).unwrap();
        check(&made, &format!("odd {shape:?}"));
    }
    let tall = ramp(2, 400);
    check(&make(&[tall], None, &quick(Shape::Flat)).unwrap(), "tall");
    assert!(make::<Picture>(&[], None, &Litho::default()).is_err());
    assert_eq!(Shape::from_name("Globe"), Some(Shape::Globe));
    assert_eq!(Socket::from_name("e27"), Some(Socket::E27));
    assert!(Shape::names().contains("lampshade"));
}

#[test]
fn previews_know_how_big_it_prints_and_what_to_watch() {
    let cases = [
        (
            "plate on a foot",
            Litho {
                stand: Stand::Foot,
                ..quick(Shape::Flat)
            },
        ),
        (
            "curved plate with a loop",
            Litho {
                hanger: Hanger::Loop,
                stand: Stand::Foot,
                ..quick(Shape::Curved)
            },
        ),
        (
            "lampshade on a light base",
            Litho {
                fitting: Fitting::Light,
                light: Light::Puck,
                ..quick(Shape::Lampshade)
            },
        ),
        (
            "prism on a light base",
            Litho {
                fitting: Fitting::Light,
                rim_mm: 5.0,
                ..quick(Shape::Prism)
            },
        ),
        (
            "cube with a socket",
            Litho {
                fitting: Fitting::Socket,
                ..quick(Shape::Cube)
            },
        ),
        (
            "globe on a light, with a loop",
            Litho {
                fitting: Fitting::Light,
                top: Top::Loop,
                ..quick(Shape::Globe)
            },
        ),
    ];
    for (what, s) in cases {
        let pic = [ramp(60, 40)];
        let made = make(&pic, None, &s).unwrap();
        let real = size(&made.pieces[0].mesh);
        let seen = preview(&pic, &s, 240).unwrap();
        for axis in 0..3 {
            // Within a preview sample or two of the real thing.
            let slack = 0.03 * real[axis].max(10.0) + 1.5;
            assert!(
                (seen.extent[axis] - real[axis]).abs() < slack,
                "{what}: {:?} against {real:?}",
                seen.extent
            );
        }
        assert_eq!(seen.notes, made.notes, "{what}");
        assert!(seen.sheet[2] <= seen.extent[2] + 1e-3, "{what}");
    }
    // A plate's own height is the one asked for, its foot aside.
    let plate = Litho {
        height_mm: 60.0,
        stand: Stand::Foot,
        ..quick(Shape::Flat)
    };
    let seen = preview(&[ramp(60, 40)], &plate, 240).unwrap();
    assert!((seen.sheet[2] - 60.0).abs() < 1.0, "{:?}", seen.sheet);
    assert!(seen.extent[2] > seen.sheet[2] + 1.0, "{:?}", seen.extent);
    // Notes about the light come before anything is made.
    let tight = Litho {
        fitting: Fitting::Light,
        light: Light::Custom,
        light_mm: [90.0, 20.0],
        ..quick(Shape::Cylinder)
    };
    let seen = preview(&[ramp(60, 40)], &tight, 120).unwrap();
    assert!(
        seen.notes.iter().any(|n| n.contains("Light wider")),
        "{:?}",
        seen.notes
    );
}

#[test]
fn every_ready_made_design_prints_without_warnings() {
    for (name, _) in Litho::PRESETS {
        let s = Litho {
            step_mm: 0.8,
            ..Litho::preset(name).unwrap()
        };
        let lid = spot(40, 40);
        let made = make(&[ramp(60, 40)], Some(&lid), &s).unwrap();
        check(&made, name);
        assert!(made.notes.is_empty(), "{name}: {:?}", made.notes);
        assert_eq!(made.pieces.len(), if s.has_lid() { 2 } else { 1 }, "{name}");
    }
    assert!(Litho::preset("no such thing").is_none());
    assert_eq!(Litho::preset("Night light").unwrap().shape, Shape::Prism);
    // A design keeps the thickness and picture settings it is given.
    let tuned = Litho {
        thickest_mm: 4.0,
        negative: true,
        ..Litho::default()
    };
    let moon = Litho::preset("moon").unwrap().with_look_of(&tuned);
    assert_eq!(moon.shape, Shape::Globe);
    assert!(moon.negative && moon.thickest_mm == 4.0);
}

/// The corners of triangle `t`.
fn corners(m: &Mesh, t: usize) -> [[f32; 3]; 3] {
    let i = &m.indices[t * 3..t * 3 + 3];
    [0, 1, 2].map(|k| m.vertices[i[k] as usize])
}

/// Black above white, or black left of white when `across`.
fn halves(width: u32, height: u32, across: bool) -> Picture {
    let gray = (0..height)
        .flat_map(|y| {
            (0..width).map(move |x| {
                let dark = if across {
                    x < width / 2
                } else {
                    y < height / 2
                };
                if dark { 0.0 } else { 1.0 }
            })
        })
        .collect();
    Picture::from_gray(width, height, gray).unwrap()
}

/// How light the preview is on average inside `[x0, x1] × [y0, y1]`, as
/// parts of its width and height from the top left.
fn light_in(look: &Preview, [x0, x1, y0, y1]: [f32; 4]) -> f32 {
    let [w, h] = look.size;
    let (mut sum, mut n) = (0.0, 0);
    for y in (y0 * h as f32) as usize..(y1 * h as f32) as usize {
        for x in (x0 * w as f32) as usize..(x1 * w as f32) as usize {
            let px = &look.rgba[(y * w + x) * 4..][..4];
            if px[3] == 255 {
                sum += f32::from(px[0]);
                n += 1;
            }
        }
    }
    assert!(n > 0, "nothing lit in that part");
    sum / n as f32
}

#[test]
fn each_side_turns_and_crops_its_own_picture() {
    let s = Litho {
        width_mm: 60.0,
        height_mm: 60.0,
        ..Litho::default()
    };
    let upright = preview(&[halves(40, 40, false)], &s, 120).unwrap();
    let top = light_in(&upright, [0.3, 0.7, 0.2, 0.4]);
    let bottom = light_in(&upright, [0.3, 0.7, 0.6, 0.8]);
    assert!(top + 60.0 < bottom, "dark above light: {top} {bottom}");
    // A quarter turn right takes the dark top to the right.
    let mut turned = s.clone();
    turned.set_turn(0, 1);
    let look = preview(&[halves(40, 40, false)], &turned, 120).unwrap();
    let left = light_in(&look, [0.2, 0.4, 0.3, 0.7]);
    let right = light_in(&look, [0.6, 0.8, 0.3, 0.7]);
    assert!(right + 60.0 < left, "turned right: {left} {right}");
    // A picture twice as wide as its space shows its middle, or the side
    // it is cropped toward.
    let wide = halves(80, 40, true);
    let middle = |crop: f32| {
        let mut s = s.clone();
        s.set_crop(0, [crop, 0.0]);
        light_in(
            &preview(std::slice::from_ref(&wide), &s, 120).unwrap(),
            [0.3, 0.7, 0.3, 0.7],
        )
    };
    let (left, centre, right) = (middle(-1.0), middle(0.0), middle(1.0));
    assert!(
        left + 60.0 < centre && centre + 60.0 < right,
        "{left} {centre} {right}"
    );
    // Settings with nothing turned or cropped read the same as none.
    let mut plain = s.clone();
    plain.set_turn(3, 0);
    plain.set_crop(2, [0.0, 0.0]);
    assert_eq!(plain.sanitized(), s.sanitized());
}

#[test]
fn a_cube_lit_through_its_back_has_a_floor_and_a_way_in() {
    let pics = [spot(40, 40), ramp(40, 40)];
    let base = Litho {
        cube_mm: [80.0, 80.0],
        height_mm: 80.0,
        frame_mm: 3.0,
        lid: true,
        light_back: true,
        fitting: Fitting::Socket,
        socket: Socket::E27,
        bulb_mm: [45.0, 60.0],
        ..quick(Shape::Cube)
    };
    let made = make(&pics, None, &base).unwrap();
    check(&made, "cube lit through its back");
    assert_eq!(made.pieces.len(), 2, "a lid too");
    assert!(made.notes.is_empty(), "{:?}", made.notes);
    // The floor is closed: the whole footprint is on the bed.
    let floor: f32 = {
        let m = &made.pieces[0].mesh;
        (0..m.triangle_count())
            .filter_map(|t| {
                let [a, b, c] = corners(m, t);
                let low = [a, b, c].iter().all(|p| p[2].abs() < 1e-3);
                low.then(|| {
                    let (u, v) = ([b[0] - a[0], b[1] - a[1]], [c[0] - a[0], c[1] - a[1]]);
                    (u[0] * v[1] - u[1] * v[0]).abs() * 0.5
                })
            })
            .sum()
    };
    assert!(floor > 80.0 * 80.0 * 0.95, "floor {floor}");
    // The socket's hole goes right through the back wall.
    let small = Litho {
        socket: Socket::Custom,
        hole_mm: 2.0,
        ..base.clone()
    };
    let solid = make(&pics, None, &small).unwrap().pieces[0]
        .mesh
        .signed_volume_mm3();
    let holed = made.pieces[0].mesh.signed_volume_mm3();
    let hole = PI * (20.5f32.powi(2) - 1.0) * base.frame_thick_mm;
    let taken = solid - holed;
    assert!((taken - hole).abs() < hole * 0.15, "{taken} vs {hole}");
    // A long bulb is called out; a light slides in through a doorway.
    let long = Litho {
        bulb_mm: [45.0, 90.0],
        ..base.clone()
    };
    let notes = make(&pics, None, &long).unwrap().notes;
    assert!(
        notes.iter().any(|n| n.contains("Bulb reaches")),
        "{notes:?}"
    );
    for fitting in [Fitting::Light, Fitting::Open] {
        let s = Litho {
            fitting,
            light: Light::Puck,
            ..base.clone()
        };
        let made = make(&pics, None, &s).unwrap();
        check(&made, &format!("{fitting:?} through the back"));
        assert!(made.notes.is_empty(), "{fitting:?}: {:?}", made.notes);
    }
}

#[test]
fn a_light_box_holds_the_plate_and_stands_on_a_foot() {
    let s = Litho {
        width_mm: 80.0,
        height_mm: 60.0,
        light_box: true,
        box_depth_mm: 20.0,
        ..quick(Shape::Flat)
    };
    let made = make(&[spot(40, 30)], None, &s).unwrap();
    check(&made, "plate with a light box");
    assert_eq!(made.pieces.len(), 2);
    assert_eq!(made.pieces[1].name, "Light box");
    let [x, y, z] = size(&made.pieces[1].mesh);
    let rim = 2.0 * (s.box_wall_mm + s.box_fit_mm);
    assert!((x - (80.0 + rim)).abs() < 0.6, "{x}");
    assert!((y - (60.0 + rim)).abs() < 0.6, "{y}");
    let tall = s.box_wall_mm + s.box_depth_mm + s.frame_thick_mm;
    assert!((z - tall).abs() < 0.3, "{z} vs {tall}");
    // A keyhole and a cord hole take a little from the box.
    let plain = Litho {
        cord_mm: 0.0,
        ..s.clone()
    };
    let hung = Litho {
        keyhole: true,
        ..s.clone()
    };
    let volume = |s: &Litho| {
        make(&[spot(40, 30)], None, s).unwrap().pieces[1]
            .mesh
            .signed_volume_mm3()
    };
    let (v_plain, v_cord, v_hung) = (volume(&plain), volume(&s), volume(&hung));
    assert!(
        v_cord < v_plain && v_hung < v_cord,
        "{v_plain} {v_cord} {v_hung}"
    );
    // A heart's box gets a flat foot to stand on: printed on its back, the
    // bottom in use is low y.
    let heart = Litho {
        outline: Outline::Heart,
        ..s.clone()
    };
    for (foot, wide) in [(true, true), (false, false)] {
        let s = Litho {
            box_foot: foot,
            ..heart.clone()
        };
        let made = make(&[spot(40, 30)], None, &s).unwrap();
        check(&made, &format!("heart box, foot {foot}"));
        let m = &made.pieces[1].mesh;
        let (lo, _) = m.bounds().unwrap();
        let (mut x0, mut x1) = (f32::MAX, f32::MIN);
        for t in 0..m.triangle_count() {
            for p in corners(m, t) {
                if p[1] < lo[1] + 0.3 {
                    x0 = x0.min(p[0]);
                    x1 = x1.max(p[0]);
                }
            }
        }
        assert_eq!(x1 - x0 > 30.0, wide, "foot {foot}: {}", x1 - x0);
    }
    // The plate itself has no stand or hanger in a box.
    let stood = Litho {
        stand: Stand::Foot,
        hanger: Hanger::Loop,
        ..s.clone()
    };
    let a = size(&make(&[spot(40, 30)], None, &stood).unwrap().pieces[0].mesh);
    let b = size(&made.pieces[0].mesh);
    assert!(
        (a[2] - b[2]).abs() < 0.05 && (a[1] - b[1]).abs() < 0.05,
        "{a:?} {b:?}"
    );
}

/// The suction cups the slicer finds in each piece, standing alone in the
/// middle of the Photon M3 Max at 0.25 mm layers.
fn suction_cups(made: &Made) -> Vec<String> {
    use crate::printer::{Machine, PrintSettings};
    use crate::slice::{Request, Solid, slice};
    let mut machine = Machine::photon_m3_max();
    machine.rotate_180 = false;
    let settings = PrintSettings {
        layer_mm: 0.25,
        ..Default::default()
    };
    let mut found = Vec::new();
    for piece in &made.pieces {
        let mut mesh = piece.mesh.clone();
        mesh.translate([150.0, 82.0, 0.0]);
        let solid = Solid {
            vertices: mesh.vertices,
            indices: mesh.indices,
            hollow: None,
            negative: false,
            watertight: true,
            support: false,
        };
        let sliced = slice(Request {
            solids: std::slice::from_ref(&solid),
            drains: &[],
            machine,
            settings: &settings,
            cancel: None,
            progress: None,
        })
        .unwrap();
        found.extend(sliced.cups.iter().map(|c| {
            format!(
                "{}: {:.0} mm² from {:.2} to {:.2} mm",
                piece.name, c.area_mm2, c.z_mm, c.top_mm
            )
        }));
    }
    found
}

#[test]
fn lamps_globes_and_boxes_vent_their_insides_at_the_bed() {
    let pics = [spot(40, 40)];
    let lamp = |shape, fitting, spokes| Litho {
        fitting,
        light: Light::Puck,
        spokes,
        diameter_mm: 70.0,
        height_mm: 60.0,
        cube_mm: [70.0, 70.0],
        globe_mm: 80.0,
        ..quick(shape)
    };
    let mut designs = Vec::new();
    for shape in [Shape::Cylinder, Shape::Globe, Shape::Lampshade] {
        for (fitting, spokes) in [
            (Fitting::Open, 3),
            (Fitting::Light, 3),
            (Fitting::Socket, 3),
            (Fitting::Socket, 0),
        ] {
            designs.push((
                format!("{shape:?} {fitting:?} {spokes}"),
                lamp(shape, fitting, spokes),
            ));
        }
    }
    designs.push((
        "cube with a lid".into(),
        Litho {
            lid: true,
            ..lamp(Shape::Cube, Fitting::Open, 3)
        },
    ));
    designs.push((
        "cube lit through its back".into(),
        Litho {
            light_back: true,
            bulb_mm: [30.0, 40.0],
            ..lamp(Shape::Cube, Fitting::Socket, 3)
        },
    ));
    let light_box = Litho {
        width_mm: 60.0,
        height_mm: 50.0,
        outline: Outline::Heart,
        light_box: true,
        ..quick(Shape::Flat)
    };
    designs.push(("light box".into(), light_box.clone()));
    designs.push((
        "light box with no cord".into(),
        Litho {
            cord_mm: 0.0,
            ..light_box.clone()
        },
    ));
    for (what, s) in &designs {
        let made = make(&pics, None, s).unwrap();
        let cups = suction_cups(&made);
        assert!(cups.is_empty(), "{what}: {cups:?}");
        // Without the vents, or a light box's cord hole, the inside pulls
        // like a suction cup.
        let shut = Litho {
            vents: false,
            cord_mm: 0.0,
            ..s.clone()
        };
        let cups = suction_cups(&make(&pics, None, &shut).unwrap());
        assert!(!cups.is_empty(), "{what} without vents");
    }
    // A keyhole through the back, on the bed, is a small pocket of its own
    // while the back prints, and nothing more.
    let hung = Litho {
        keyhole: true,
        ..light_box
    };
    let cups = suction_cups(&make(&pics, None, &hung).unwrap());
    assert_eq!(cups.len(), 1, "{cups:?}");
    assert!(cups[0].contains("from 0.00 to 2.00"), "{cups:?}");
}

#[test]
fn the_bevel_slopes_from_the_frame_and_leaves_the_picture_its_relief() {
    // At the finest detail, where the edge's distance is measured only a
    // little way in, the middle of a white plate is still thin.
    let s = Litho {
        width_mm: 40.0,
        height_mm: 40.0,
        step_mm: 0.1,
        ..Litho::default()
    };
    let white = Picture::from_gray(20, 20, vec![1.0; 400]).unwrap();
    // How thick a plate standing up is at `x` across, half way up: where
    // the line through it front to back meets the faces.
    let thick = |m: &Mesh, x: f32| {
        let (lo, hi) = m.bounds().unwrap();
        let (x, z) = (lo[0] + x, (lo[2] + hi[2]) * 0.5 + 0.0137);
        let (mut a, mut b) = (f32::MAX, f32::MIN);
        for t in 0..m.triangle_count() {
            let [p, q, r] = corners(m, t);
            let d = (q[0] - p[0]) * (r[2] - p[2]) - (q[2] - p[2]) * (r[0] - p[0]);
            if d.abs() < 1e-9 {
                continue;
            }
            let w1 = ((x - p[0]) * (r[2] - p[2]) - (z - p[2]) * (r[0] - p[0])) / d;
            let w2 = ((q[0] - p[0]) * (z - p[2]) - (q[2] - p[2]) * (x - p[0])) / d;
            if w1 >= 0.0 && w2 >= 0.0 && w1 + w2 <= 1.0 {
                let y = p[1] + w1 * (q[1] - p[1]) + w2 * (r[1] - p[1]);
                a = a.min(y);
                b = b.max(y);
            }
        }
        b - a
    };
    let m = &make(std::slice::from_ref(&white), None, &s).unwrap().pieces[0].mesh;
    let middle = thick(m, 20.0);
    assert!((middle - s.thinnest_mm).abs() < 0.05, "{middle}");
    // A bevel, not a step: a millimetre in from the frame it is part way
    // down.
    let x = s.frame_mm + 1.05;
    let part = thick(m, x);
    assert!(
        part > s.thinnest_mm + 0.5 && part < s.frame_thick_mm - 0.5,
        "{part}"
    );
    // Without it the step is square.
    let square = Litho { bevel: false, ..s };
    let m = &make(std::slice::from_ref(&white), None, &square)
        .unwrap()
        .pieces[0]
        .mesh;
    let flat = thick(m, x);
    assert!((flat - square.thinnest_mm).abs() < 0.05, "{flat}");
}

#[test]
fn an_older_amber_s_cube_comes_back_as_a_light_box() {
    // Saved before designs had a round: a cube with no floor, light or
    // lid, at the old detail, and a picture tuned brighter.
    let old = r#"{"shape":"Cube","lid":false,"light_back":false,"fitting":"Open",
        "step_mm":0.2,"tone":{"brightness":0.3}}"#;
    let saved: Litho = serde_json::from_str(old).unwrap();
    assert_eq!(saved.design, 0);
    let s = saved.clone().upgraded();
    assert!(s.has_lid() && s.lit_from_back() && s.fitting == Fitting::Socket);
    assert_eq!(s.step_mm, 0.15);
    assert_eq!(s.tone.brightness, saved.tone.brightness);
    assert_eq!(s.design, DESIGN);
    // Settings saved now stay as they are.
    let mine = Litho {
        lid: false,
        ..Litho::for_shape(Shape::Cube, &Litho::default())
    };
    assert_eq!(mine.clone().upgraded(), mine);
    // Every shape faces its relief out, the light box too.
    for shape in [Shape::Flat, Shape::Cylinder, Shape::Cube, Shape::Globe] {
        assert!(Litho::for_shape(shape, &Litho::default()).relief_outside);
    }
    for name in ["photo", "tealight", "box"] {
        assert!(Litho::preset(name).unwrap().relief_outside, "{name}");
    }
}

#[test]
fn a_light_box_lid_slides_into_a_groove_over_the_back_wall() {
    let s = Litho {
        step_mm: 0.6,
        ..Litho::for_shape(Shape::Cube, &Litho::default())
    };
    let made = make(&[spot(40, 40)], Some(&ramp(40, 40)), &s).unwrap();
    check(&made, "light box with a sliding lid");
    let [w, d] = s.cube_mm;
    let (top, face) = (s.height_mm, s.frame_thick_mm);
    let gap = s.frame_thick_mm.max(s.thickest_mm) + 2.0 * s.lid_fit_mm;
    let ceiling = top - 2.0;
    let floor = ceiling - gap;
    let m = &made.pieces[0].mesh;
    // Whether the box has material at a point: the line up through it meets
    // its faces an odd number of times.
    let solid = |p: [f32; 3]| {
        let mut crossings = 0;
        for t in 0..m.triangle_count() {
            let [a, b, c] = corners(m, t);
            let det = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
            if det.abs() < 1e-9 {
                continue;
            }
            let w1 = ((p[0] - a[0]) * (c[1] - a[1]) - (p[1] - a[1]) * (c[0] - a[0])) / det;
            let w2 = ((b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])) / det;
            if w1 >= 0.0 && w2 >= 0.0 && w1 + w2 <= 1.0 {
                let z = a[2] + w1 * (b[2] - a[2]) + w2 * (c[2] - a[2]);
                if z > p[2] {
                    crossings += 1;
                }
            }
        }
        crossings % 2 == 1
    };
    let (lo, hi) = m.bounds().unwrap();
    let (cx, cy) = ((lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5);
    let at = |x: f32, y: f32, z: f32| solid([cx + x + 0.0131, cy + y + 0.0173, z]);
    // Up the front wall's inside, a groove: a rail under it, a lip over
    // it, and room between for the lid. The sides have the same.
    let inside = -d * 0.5 + face + 1.0;
    assert!(at(0.0, inside, floor - 0.3), "rail under the groove");
    assert!(
        !at(0.0, inside, (floor + ceiling) * 0.5),
        "the groove is open"
    );
    assert!(at(0.0, inside, ceiling + 0.5), "lip over the groove");
    let side = w * 0.5 - face - 1.0;
    assert!(at(side, 0.0, floor - 0.3) && !at(side, 0.0, (floor + ceiling) * 0.5));
    // The back wall stops at the groove's floor, so the lid slides in over
    // it; below that it is a wall.
    let back = d * 0.5 - face * 0.5;
    assert!(
        at(-w * 0.25, back, floor - 3.0),
        "back wall below the groove"
    );
    assert!(
        !at(-w * 0.25, back, (floor + ceiling) * 0.5),
        "back open above it"
    );
    // The lid's raised crown fills from the groove floor up to the box's
    // top rim, and its upper flange (above the back wedge corners) reaches
    // under the rails at the sides without touching the walls.
    let lid_mesh = &made.pieces[1].mesh;
    let [_, ly, _] = size(lid_mesh);
    assert!((ly - (2.0 + gap)).abs() < 0.05, "{ly}");
    let (mut u_lo, mut u_hi) = (f32::INFINITY, f32::NEG_INFINITY);
    for v in &lid_mesh.vertices {
        if v[2] > face + 2.0 {
            u_lo = u_lo.min(v[0]);
            u_hi = u_hi.max(v[0]);
        }
    }
    let reach = (u_hi - u_lo) * 0.5;
    let wall = w * 0.5 - face;
    assert!(reach > wall - 2.5 && reach < wall, "{}", u_hi - u_lo);
}

#[test]
fn default_frame_is_45_degree_beveled() {
    let d = Litho::default();
    assert_eq!(FrameStyle::default(), FrameStyle::Flat);
    assert_eq!(d.frame_style, FrameStyle::Flat);
    assert!(d.bevel);
    assert!(d.frame_thick_mm > d.thickest_mm);
    // For every shape picked in the UI, the default frame is 45° beveled
    // with relief on the outside.
    for &shape in Shape::ALL {
        let s = Litho::for_shape(shape, &d);
        assert_eq!(s.frame_style, FrameStyle::Flat, "{shape:?}");
        assert!(s.bevel, "{shape:?}");
        assert!(s.relief_outside, "{shape:?}");
    }
}

#[test]
fn cube_has_clean_mitered_corners_and_bevels_all_four_sides() {
    let s = Litho {
        step_mm: 0.4,
        ..Litho::for_shape(Shape::Cube, &Litho::default())
    };
    let white = Picture::from_gray(24, 24, vec![1.0; 576]).unwrap();
    let made = make(&[white], None, &s).unwrap();
    check(&made, "default beveled cube light box");
    let m = &made.pieces[0].mesh;
    let [w, d] = s.cube_mm;
    let wall = s.frame_thick_mm.max(s.thickest_mm);
    let (lo, hi) = m.bounds().unwrap();
    let (cx, cy) = ((lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5);
    // Front face (y = -d/2): verify the 45° inner bevel slopes smoothly inward
    // from BOTH the vertical frame border (left/right) and the horizontal
    // frame border (bottom/top), and reaches thinnest_mm in the middle.
    let front_depth = |x_from_left: f32, z: f32| {
        let (x, z) = (lo[0] + x_from_left + 0.0137, z + 0.0191);
        let mut front = f32::MAX;
        let mut back = f32::MIN;
        for t in 0..m.triangle_count() {
            let [p, q, r] = corners(m, t);
            if p[1].max(q[1]).max(r[1]) > cy {
                continue;
            }
            let det = (q[0] - p[0]) * (r[2] - p[2]) - (q[2] - p[2]) * (r[0] - p[0]);
            if det.abs() < 1e-9 {
                continue;
            }
            let w1 = ((x - p[0]) * (r[2] - p[2]) - (z - p[2]) * (r[0] - p[0])) / det;
            let w2 = ((q[0] - p[0]) * (z - p[2]) - (q[2] - p[2]) * (x - p[0])) / det;
            if w1 >= 0.0 && w2 >= 0.0 && w1 + w2 <= 1.0 {
                let y = p[1] + w1 * (q[1] - p[1]) + w2 * (r[1] - p[1]);
                front = front.min(y);
                back = back.max(y);
            }
        }
        back - front
    };
    let mid_thick = front_depth(w * 0.5, s.height_mm * 0.5);
    assert!(
        (mid_thick - s.thinnest_mm).abs() < 0.1,
        "center should be thinnest_mm, got {mid_thick}"
    );
    // 1.5 mm inside the LEFT vertical frame border at mid-height: should be
    // partway down the 45° bevel (not a raw vertical cliff down to thinnest_mm).
    let left_bevel = front_depth(s.frame_mm + 1.5, s.height_mm * 0.5);
    assert!(
        left_bevel > s.thinnest_mm + 0.5 && left_bevel < wall - 0.5,
        "left vertical border must have a 45° bevel, got {left_bevel}"
    );
    // 1.5 mm inside the BOTTOM horizontal frame border at mid-width: also on
    // the 45° bevel, and the left vertical bevel slopes monotonically inward.
    let bottom_bevel = front_depth(w * 0.5, s.frame_mm + 1.5);
    assert!(
        bottom_bevel > s.thinnest_mm + 0.5 && bottom_bevel < wall - 0.5,
        "bottom horizontal border must have a 45° bevel, got {bottom_bevel}"
    );
    let left_outer = front_depth(s.frame_mm + 0.5, s.height_mm * 0.5);
    let left_inner = front_depth(s.frame_mm + 3.0, s.height_mm * 0.5);
    assert!(
        left_outer > left_bevel && left_bevel > left_inner,
        "left vertical bevel must slope smoothly inward: {left_outer} > {left_bevel} > {left_inner}"
    );
    // Verify no inverted/folded inner-corner vertices poke outside the mitered
    // inside-wall perimeter at mid-height.
    for v in &m.vertices {
        if (v[2] - s.height_mm * 0.5).abs() < 1.0 {
            let rx = (v[0] - cx).abs();
            let ry = (v[1] - cy).abs();
            assert!(
                rx <= w * 0.5 + 0.02 && ry <= d * 0.5 + 0.02,
                "vertex out of cube bounds: {v:?}"
            );
        }
    }
}

#[test]
fn lightbox_independent_back_wall_floor_and_cord_side() {
    let pic = Picture::from_gray(16, 16, vec![0.5; 256]).unwrap();
    let base = Litho {
        shape: Shape::Flat,
        width_mm: 80.0,
        height_mm: 60.0,
        light_box: true,
        box_depth_mm: 20.0,
        box_wall_mm: 2.0,
        step_mm: 0.6,
        ..Litho::default()
    };
    let custom = Litho {
        box_back_mm: 5.0,
        box_floor_mm: 6.0,
        box_ledge_mm: 3.0,
        box_ledge_width_mm: 4.0,
        cord_side: CordSide::Bottom,
        keyhole: true,
        keyhole_head_mm: 10.0,
        keyhole_drop_mm: 18.0,
        vent_size_mm: [6.0, 3.5],
        ..base.clone()
    };
    let m_base = make(&[pic.clone()], None, &base).unwrap();
    let m_custom = make(&[pic], None, &custom).unwrap();
    assert_eq!(m_base.pieces.len(), 2);
    assert_eq!(m_custom.pieces.len(), 2);
    let (b_lo, b_hi) = m_base.pieces[1].mesh.bounds().unwrap();
    let (c_lo, c_hi) = m_custom.pieces[1].mesh.bounds().unwrap();
    // Custom back wall is 3 mm thicker (5 mm vs 2 mm) -> box Z height grows by ~3 mm.
    let base_z = b_hi[2] - b_lo[2];
    let custom_z = c_hi[2] - c_lo[2];
    assert!(
        (custom_z - base_z - 3.0).abs() < 0.3,
        "expected +3 mm Z from box_back_mm=5 vs 2, got base={base_z} custom={custom_z}"
    );
    // Custom bottom floor is 4 mm thicker (6 mm vs 2 mm) -> box Y extent grows by ~4 mm.
    let base_y = b_hi[1] - b_lo[1];
    let custom_y = c_hi[1] - c_lo[1];
    assert!(
        (custom_y - base_y - 4.0).abs() < 0.5,
        "expected +4 mm Y from box_floor_mm=6 vs 2, got base={base_y} custom={custom_y}"
    );
}

#[test]
fn pro_relief_curves_double_sided_and_tone_filters() {
    let mut gray = Vec::with_capacity(32 * 32);
    for _y in 0..32 {
        for x in 0..32 {
            gray.push(x as f32 / 31.0);
        }
    }
    let pic = Picture::from_gray(32, 32, gray).unwrap();
    for curve in [
        ReliefCurve::Linear,
        ReliefCurve::BeerLambert,
        ReliefCurve::Sigmoid,
    ] {
        let s = Litho {
            shape: Shape::Flat,
            width_mm: 50.0,
            height_mm: 50.0,
            step_mm: 0.5,
            relief_curve: curve,
            double_sided: curve == ReliefCurve::BeerLambert,
            bevel_angle_deg: 35.0,
            zoom: 1.25,
            tone: Tone {
                blur_px: 1.0,
                sharpen: 0.4,
                black_point: 0.05,
                white_point: 0.95,
                flip_v: true,
                ..Tone::default()
            },
            ..Litho::default()
        };
        let made = make(&[pic.clone()], None, &s).unwrap();
        assert!(made.pieces[0].mesh.triangle_count() > 100);
    }
}

#[test]
fn cube_independent_floor_and_back_wall_thickness() {
    let pic = Picture::from_gray(16, 16, vec![0.5; 256]).unwrap();
    let s = Litho {
        shape: Shape::Cube,
        cube_mm: [60.0, 60.0],
        height_mm: 60.0,
        light_back: true,
        lid: true,
        cube_floor_mm: 6.0,
        cube_back_mm: 5.0,
        lid_groove_mm: 3.5,
        step_mm: 0.8,
        ..Litho::default()
    };
    let made = make(&[pic], None, &s).unwrap();
    assert_eq!(made.pieces.len(), 2);
    assert!(made.pieces[0].mesh.triangle_count() > 100);
}

/// Ray test along +z to check whether `p` lies inside closed mesh `m`.
fn mesh_contains(m: &Mesh, p: [f32; 3]) -> bool {
    let mut crossings = 0;
    for t in 0..m.triangle_count() {
        let [a, b, c] = corners(m, t);
        let det = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        if det.abs() < 1e-9 {
            continue;
        }
        let w1 = ((p[0] - a[0]) * (c[1] - a[1]) - (p[1] - a[1]) * (c[0] - a[0])) / det;
        let w2 = ((b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])) / det;
        if w1 >= 0.0 && w2 >= 0.0 && w1 + w2 <= 1.0 {
            let z = a[2] + w1 * (b[2] - a[2]) + w2 * (c[2] - a[2]);
            if z > p[2] {
                crossings += 1;
            }
        }
    }
    crossings % 2 == 1
}

#[test]
fn cube_frame_corners_meet_cleanly_with_no_stray_blocks() {
    for angle in [45.0_f32, 60.0] {
        let s = Litho {
            step_mm: 0.6,
            bevel_angle_deg: angle,
            ..Litho::for_shape(Shape::Cube, &Litho::default())
        };
        let made = make(&[spot(40, 40)], Some(&ramp(40, 40)), &s).unwrap();
        check(&made, &format!("cube frame {angle}°"));
        let m = &made.pieces[0].mesh;
        let [w, d] = s.cube_mm;
        let top = s.height_mm;
        let face = s.frame_thick_mm.max(s.thickest_mm);
        let (lo, hi) = m.bounds().unwrap();
        let (cx, cy) = ((lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5);
        // Nothing sticks out past the cube's outer faces.
        for v in &m.vertices {
            assert!(
                (v[0] - cx).abs() <= w * 0.5 + 0.02
                    && (v[1] - cy).abs() <= d * 0.5 + 0.02
                    && v[2] >= -0.02
                    && v[2] <= top + 0.02,
                "{angle}°: vertex outside cube bounds: {v:?}"
            );
        }
        // Above the slot floor, the back-corner cuts follow the 45° mitre with
        // no stray back-wall stubs while keeping the side walls solid to the top.
        let ceiling = top - 2.0;
        let floor = ceiling - (face + 2.0 * s.lid_fit_mm);
        let mid_z = (floor + ceiling) * 0.5;
        for sign in [-1.0_f32, 1.0] {
            let back_side = [
                cx + sign * (w * 0.5 - face * 0.5) + 0.0131,
                cy + d * 0.5 - 0.5 + 0.0173,
                mid_z,
            ];
            assert!(
                !mesh_contains(m, back_side),
                "{angle}°: stray back-corner stub at {back_side:?}"
            );
            let wall_side = [
                cx + sign * (w * 0.5 - 0.5) + 0.0131,
                cy + d * 0.5 - face * 0.5 + 0.0173,
                mid_z,
            ];
            assert!(
                mesh_contains(m, wall_side),
                "{angle}°: side wall missing near back corner at {wall_side:?}"
            );
        }
    }
}

#[test]
fn cube_lid_fits_slot_with_set_clearance() {
    for fit in [0.38_f32, 0.8] {
        let s = Litho {
            step_mm: 0.6,
            lid_fit_mm: fit,
            ..Litho::for_shape(Shape::Cube, &Litho::default())
        };
        let made = make(&[spot(40, 40)], Some(&ramp(40, 40)), &s).unwrap();
        check(&made, &format!("cube lid fit {fit}"));
        assert_eq!(made.pieces.len(), 2);
        let box_mesh = &made.pieces[0].mesh;
        let lid_mesh = &made.pieces[1].mesh;
        let [w, d] = s.cube_mm;
        let face = s.frame_thick_mm.max(s.thickest_mm);
        let ceiling = s.height_mm - 2.0;
        let floor = ceiling - (face + 2.0 * fit);
        let (lo, hi) = box_mesh.bounds().unwrap();
        let (cx, cy) = ((lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5);
        // Slot stays open for the lid's thickness plus clearance above and below,
        // and closes immediately below floor and above ceiling.
        let probe_y = cy - d * 0.5 + face + 1.0 + 0.0173;
        let probe_x = cx + 0.0131;
        assert!(mesh_contains(box_mesh, [probe_x, probe_y, floor - 0.2]));
        assert!(!mesh_contains(box_mesh, [probe_x, probe_y, floor + 0.2]));
        assert!(!mesh_contains(box_mesh, [probe_x, probe_y, ceiling - 0.2]));
        assert!(mesh_contains(box_mesh, [probe_x, probe_y, ceiling + 0.2]));
        // Lid height from slot floor to crown top is flush with the box top;
        // upper flange width and depth engage the grooves without touching the
        // outer walls.
        let [_, ly, lz] = size(lid_mesh);
        assert!(
            (floor + ly - s.height_mm).abs() < 0.05,
            "slot floor {floor} + lid {ly} vs box top {}",
            s.height_mm
        );
        let (mut u_lo, mut u_hi) = (f32::INFINITY, f32::NEG_INFINITY);
        for v in &lid_mesh.vertices {
            if v[2] > face + 2.0 {
                u_lo = u_lo.min(v[0]);
                u_hi = u_hi.max(v[0]);
            }
        }
        let upper_w = u_hi - u_lo;
        assert!(
            upper_w < w - 2.0 * face && upper_w > w - 2.0 * (face + s.lid_groove_mm),
            "lid flange width {upper_w} must engage side grooves"
        );
        assert!(
            lz < d - face && lz > d - (face + s.lid_groove_mm),
            "lid depth {lz} must engage front groove"
        );
    }
}

#[test]
fn light_box_export_folder_writes_expected_files() {
    let s = Litho {
        step_mm: 0.8,
        ..Litho::for_shape(Shape::Cube, &Litho::default())
    };
    // Red on the left, blue on the right, so mirroring and colour retention
    // can be verified on the exported colour pages.
    let mut rgba = Vec::with_capacity(24 * 24 * 4);
    for _y in 0..24 {
        for x in 0..24 {
            if x < 12 {
                rgba.extend_from_slice(&[230, 30, 30, 255]);
            } else {
                rgba.extend_from_slice(&[30, 50, 230, 255]);
            }
        }
    }
    let color_pic = Picture::from_rgba(24, 24, rgba).unwrap();
    let lid_pic = ramp(24, 24);
    let sides = [color_pic];
    let made = make(&sides, Some(&lid_pic), &s).unwrap();
    let root = std::env::temp_dir().join(format!("amber-litho-export-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let src_dir = root.join("sources");
    let out_parent = root.join("project");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&out_parent).unwrap();
    let names = ["sunset.png", "side2.png", "side3.png", "lid.png"];
    let mut sources = Vec::new();
    for (i, name) in names.iter().enumerate() {
        let file = src_dir.join(name);
        std::fs::write(&file, format!("dummy-image-{i}")).unwrap();
        sources.push(file);
    }
    let exported = export_folder(
        &made,
        &sides,
        Some(&lid_pic),
        &s,
        "sunset",
        &out_parent,
        &sources,
    )
    .unwrap();
    assert_eq!(exported.dir, out_parent.join("sunset"));
    for expected in [
        "sunset box.stl",
        "sunset top.stl",
        "sunset.json",
        "sunset.png",
        "side2.png",
        "side3.png",
        "lid.png",
        "Color Images Page 1.png",
    ] {
        let path = exported.dir.join(expected);
        assert!(path.is_file(), "missing exported file: {}", path.display());
        assert!(
            std::fs::metadata(&path).unwrap().len() > 0,
            "empty exported file: {}",
            path.display()
        );
    }
    let saved_json = std::fs::read_to_string(exported.dir.join("sunset.json")).unwrap();
    let loaded: Litho = serde_json::from_str(&saved_json).unwrap();
    assert_eq!(loaded, s.sanitized());
    // Verify PNG pHYs metadata (300 DPI) and horizontal mirroring + colour
    // retention on the first tile of Color Images Page 1.png.
    let page1_path = exported.dir.join("Color Images Page 1.png");
    let dec = png::Decoder::new(std::io::BufReader::new(
        std::fs::File::open(&page1_path).unwrap(),
    ));
    let reader = dec.read_info().unwrap();
    let info = reader.info();
    assert_eq!(info.width, COLOR_PAGE_W_PX);
    assert_eq!(info.height, COLOR_PAGE_H_PX);
    let dims = info.pixel_dims.expect("PNG must carry pHYs DPI metadata");
    assert_eq!(dims.unit, png::Unit::Meter);
    let expected_dpm = (300.0_f64 / 0.0254).round() as u32;
    assert_eq!(dims.xppu, expected_dpm);
    assert_eq!(dims.yppu, expected_dpm);
    let decoded = image::open(&page1_path).unwrap().to_rgba8();
    let margin = mm_to_px(COLOR_PAGE_MARGIN_MM);
    let win_px = mm_to_px(s.cube_mm[0] - 2.0 * s.frame_mm);
    // Original had red on left, blue on right; mirrored backing sheet has blue
    // on left and red on right.
    let left_px = decoded
        .get_pixel(margin + win_px / 4, margin + win_px / 2)
        .0;
    let right_px = decoded
        .get_pixel(margin + (win_px * 3) / 4, margin + win_px / 2)
        .0;
    assert!(
        left_px[2] > left_px[0] + 100 && right_px[0] > right_px[2] + 100,
        "expected mirrored colour tile (blue left, red right), got left={left_px:?} right={right_px:?}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// The colour behind each spot of the print is the colour of the same spot
/// of the picture, however it is turned, cropped, zoomed or fitted.
#[test]
fn colour_pages_line_up_with_the_print() {
    // Gray across in one picture, up in the other, wide and tall.
    let across = |w: u32, h: u32| ramp(w, h);
    let up = |w: u32, h: u32| {
        let gray = (0..h)
            .flat_map(|y| (0..w).map(move |_| y as f32 / (h - 1) as f32))
            .collect();
        Picture::from_gray(w, h, gray).unwrap()
    };
    let pictures = [
        across(400, 100),
        up(400, 100),
        across(100, 400),
        up(100, 400),
    ];
    let window = [50.0, 40.0];
    for picture in &pictures {
        for fit in [Fit::Fill, Fit::Fit, Fit::Stretch] {
            for (zoom, turn, own, mirror, flip_v) in [
                (1.0, 0, 0, false, false),
                (1.0, 1, 2, true, false),
                (1.7, 0, 1, false, true),
                (0.6, 3, 0, false, false),
            ] {
                let mut s = Litho {
                    fit,
                    zoom,
                    ..Litho::default()
                };
                s.tone = Tone {
                    turn: own,
                    mirror,
                    flip_v,
                    ..Tone::default()
                };
                s.set_turn(0, turn);
                for crop in [[0.0, 0.0], [-1.0, 0.5], [0.7, -1.0]] {
                    let page = render_color_panel(picture, turn, crop, &s, window).unwrap();
                    let (w, h) = page.dimensions();
                    for (x, y) in [(0.5, 0.5), (0.2, 0.3), (0.85, 0.75), (0.07, 0.9)] {
                        let printed = shapes::printed_gray(picture, window, &s, crop, [x, y]);
                        let at = page.get_pixel(
                            ((1.0 - x) * w as f32) as u32,
                            ((1.0 - y) * h as f32) as u32,
                        );
                        let paper = f32::from(at.0[0]) / 255.0;
                        assert!(
                            (printed - paper).abs() < 0.03,
                            "{fit:?} zoom {zoom} turn {turn}+{own} mirror {mirror} \
                             flip {flip_v} crop {crop:?} at {x}, {y}: print {printed}, page {paper}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn colour_pages_take_the_height_the_box_prints_at() {
    // Height 0 follows the picture; two pictures take turns round the box.
    let mut s = Litho {
        step_mm: 0.8,
        height_mm: 0.0,
        ..Litho::for_shape(Shape::Cube, &Litho::default())
    };
    let sides = [ramp(60, 40), ramp(60, 40)];
    let made = make(&sides, None, &s).unwrap();
    let tall = size(&made.pieces[0].mesh)[2];
    let [w, _] = s.cube_mm;
    let across = w - 2.0 * s.frame_mm;
    assert!((shapes::tube_height(&s, across, 0.0, 1.5) - tall).abs() < 0.05);
    let dir = std::env::temp_dir().join(format!("amber-colour-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for panorama in [false, true] {
        s.panorama = panorama;
        let pages = write_color_pages(&sides, None, &s.sanitized(), &dir).unwrap();
        assert!(!pages.is_empty());
        let page = image::open(&pages[0]).unwrap().to_rgba8();
        let ink = |x: u32, y: u32| page.get_pixel(x, y).0[0] < 250;
        let margin = mm_to_px(COLOR_PAGE_MARGIN_MM);
        // Well down the first picture there is still picture.
        assert!(ink(
            margin + mm_to_px(across * 0.7),
            margin + mm_to_px(tall * 0.6)
        ));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn light_box_layout_and_wedged_lid_flush_on_bed() {
    let s = Litho {
        step_mm: 0.6,
        ..Litho::for_shape(Shape::Cube, &Litho::default())
    };
    let made = make(&[spot(40, 40)], Some(&ramp(40, 40)), &s).unwrap();
    check(&made, "light box layout and wedged lid");
    assert_eq!(made.pieces.len(), 2);

    let box_mesh = &made.pieces[0].mesh;
    let lid_mesh = &made.pieces[1].mesh;
    assert_eq!(
        crate::mesh::connected_shells(lid_mesh).len(),
        1,
        "lid must be one closed shell"
    );

    let (b_lo, b_hi) = box_mesh.bounds().unwrap();
    let (l_lo, l_hi) = lid_mesh.bounds().unwrap();
    // Box stands on the left, lid stands upright to its right with a clear gap
    // and its face parallel to the box's front (thin in Y, tall in Z).
    assert!(
        b_hi[0] + 1.0 < l_lo[0],
        "box ({}..{}) and lid ({}..{}) must not overlap on the plate",
        b_lo[0],
        b_hi[0],
        l_lo[0],
        l_hi[0]
    );
    let [lx, ly, lz] = size(lid_mesh);
    assert!(
        ly < lx * 0.25 && lz > ly,
        "lid should stand upright parallel to the box front: {lx} x {ly} x {lz}"
    );

    // The lid is flipped upside down so its lowest layer on the bed is its
    // widest (the back wedge corners), with every higher layer narrower or equal.
    let band_width = |z0: f32, z1: f32| {
        let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
        for v in &lid_mesh.vertices {
            if v[2] >= z0 && v[2] <= z1 {
                lo = lo.min(v[0]);
                hi = hi.max(v[0]);
            }
        }
        hi - lo
    };
    let bottom_w = band_width(-0.05, 0.5);
    assert!(
        (bottom_w - s.cube_mm[0]).abs() < 0.1,
        "lowest layer width {bottom_w} vs cube width {}",
        s.cube_mm[0]
    );
    let step = 4.0_f32;
    let mut z = 1.0_f32;
    while z < l_hi[2] - 1.0 {
        let w = band_width(z, (z + step).min(l_hi[2]));
        assert!(
            w <= bottom_w + 0.05,
            "layer at z={z} ({w} mm) is wider than lowest layer ({bottom_w} mm)"
        );
        z += step;
    }
    let face = s.frame_thick_mm.max(s.thickest_mm);
    let upper_w = band_width(face + 2.0, l_hi[2]);
    assert!(
        upper_w < bottom_w - 2.0 * face,
        "upper flange ({upper_w} mm) should taper inward from wedge base ({bottom_w} mm)"
    );

    // Placed in its slot (resting on the groove floor), the lid's top sits
    // flush with the box's top rim within 0.05 mm.
    let ceiling = s.height_mm - 2.0;
    let floor = ceiling - (face + 2.0 * s.lid_fit_mm);
    let lid_top_in_slot = floor + ly;
    assert!(
        (lid_top_in_slot - b_hi[2]).abs() < 0.05,
        "lid top in slot ({lid_top_in_slot}) vs box top ({})",
        b_hi[2]
    );
}
