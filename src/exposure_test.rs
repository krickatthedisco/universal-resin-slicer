//! The exposure test: a card of pins, fins, slits and holes that shows how
//! a resin cures, printed in several copies at once. Each copy cures for
//! its own time and carries that time on its base.
//!
//! Too little light and the thinnest pins and fins are missing or bent;
//! too much and the narrow slits and small holes close up. The card that
//! keeps the most of both is the time to use.
//!
//! The copies print together on files that can cure a layer in steps (see
//! [`crate::slice::stack`]). Anycubic printers run their own test, the
//! RERF, on eight numbered copies. Other printers print a card per time.

use crate::csg;
use crate::emboss::Flat;
use crate::mesh::Mesh;
use crate::printer::{Machine, PrintFormat, PrintSettings};
use crate::scene::NewModel;
use crate::text::{self, TextStyle};
use glam::Vec3;
use lyon_tessellation::FillRule;
use lyon_tessellation::math::point;
use lyon_tessellation::path::Path;
use rayon::prelude::*;

/// The card's width and depth on the plate.
pub const CARD_MM: [f32; 2] = [30.0, 20.0];

/// Room between cards, and from the cards to the edge of the plate.
const GAP_MM: f32 = 4.0;
const EDGE_MM: f32 = 3.0;

/// The most copies one test takes.
pub const MOST: usize = 16;

/// Pins, thinnest first: underexposed, the thin ones are missing.
pub const PINS_MM: [f32; 8] = [0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 1.0, 1.2];
/// Free-standing fins, thinnest first.
pub const FINS_MM: [f32; 6] = [0.2, 0.3, 0.4, 0.5, 0.6, 0.8];
/// Slits between walls, narrowest first: overexposed, they close.
pub const SLITS_MM: [f32; 6] = [0.1, 0.15, 0.2, 0.3, 0.4, 0.5];
/// Holes into a block, smallest first: overexposed, they close.
pub const HOLES_MM: [f32; 6] = [0.3, 0.4, 0.5, 0.6, 0.8, 1.0];

const PIN_TALL: f32 = 2.5;
const FIN_TALL: f32 = 3.0;
const SLIT_TALL: f32 = 2.0;
const HOLE_TALL: f32 = 2.0;
const LABEL_TALL: f32 = 0.8;
/// Features start a little inside the base, so they join it.
const SINK: f32 = 0.05;

/// `count` times from `from` to `to` seconds, evenly apart, each to a
/// hundredth of a second, short to long. Times that round together count
/// once.
pub fn times(from: f32, to: f32, count: usize) -> Vec<f32> {
    let (lo, hi) = (from.min(to).max(0.1), from.max(to).max(0.1));
    let count = count.clamp(1, MOST);
    let mut out: Vec<f32> = (0..count)
        .map(|i| {
            let t = if count == 1 {
                lo
            } else {
                lo + (hi - lo) * i as f32 / (count - 1) as f32
            };
            (t * 100.0).round() / 100.0
        })
        .collect();
    out.dedup_by(|a, b| (*a - *b).abs() < 0.005);
    out
}

/// A range round `exposure`: half of it to half again, in tenths.
pub fn range_round(exposure: f32) -> (f32, f32) {
    let e = if exposure.is_finite() && exposure > 0.0 {
        exposure
    } else {
        2.5
    };
    let tenth = |v: f32| ((v * 10.0).round() / 10.0).max(0.1);
    (tenth(e * 0.5), tenth(e * 1.5))
}

/// What a card with `time` says: tenths when every time is a whole
/// tenth, else hundredths.
pub fn label(time: f32, all: &[f32]) -> String {
    let tenths = all
        .iter()
        .chain(std::iter::once(&time))
        .all(|t| ((t * 10.0).round() - t * 10.0).abs() < 0.01);
    if tenths {
        format!("{time:.1}s")
    } else {
        format!("{time:.2}s")
    }
}

/// How thick the base is: past the bottom and transition layers, which
/// every card shares, so the test starts on normal layers.
pub fn base_mm(settings: &PrintSettings) -> f32 {
    let s = settings.sanitized();
    let shared = (s.bottom_layers + s.transition_layers) as f32 * s.layer_mm;
    (shared + 0.4).max(1.0)
}

/// The card, labelled `text`, its base `base` mm thick, from the plate's
/// corner `[0, 0]` up to [`CARD_MM`].
pub fn card(text: &str, base: f32) -> Mesh {
    let [w, d] = CARD_MM;
    let top = base - SINK;
    let mut parts: Vec<Mesh> = vec![prism(&rings_flat(&[rect(0.0, 0.0, w, d)]), 0.0, base)];

    // Front row: the label, and a block with holes.
    if let Some(label) = label_flat(text, [1.5, 1.5], [13.0, 5.0]) {
        parts.push(prism(&label, top, base + LABEL_TALL));
    }
    let mut block = vec![rect(16.0, 1.5, 29.0, 6.5)];
    for (i, &hole) in HOLES_MM.iter().enumerate() {
        block.push(circle([17.0 + 2.2 * i as f32, 4.0], hole * 0.5, true));
    }
    parts.push(prism(&rings_flat(&block), top, base + HOLE_TALL));

    // Middle row: fins on the left, slits between walls on the right.
    for (i, &fin) in FINS_MM.iter().enumerate() {
        let x = 2.5 + 2.2 * i as f32;
        parts.push(prism(
            &rings_flat(&[rect(x - fin * 0.5, 8.0, x + fin * 0.5, 12.0)]),
            top,
            base + FIN_TALL,
        ));
    }
    let wall = 1.0;
    let span = SLITS_MM.iter().sum::<f32>() + wall * (SLITS_MM.len() + 1) as f32;
    let mut x = 22.5 - span * 0.5;
    for i in 0..=SLITS_MM.len() {
        parts.push(prism(
            &rings_flat(&[rect(x, 8.0, x + wall, 12.0)]),
            top,
            base + SLIT_TALL,
        ));
        x += wall + SLITS_MM.get(i).copied().unwrap_or(0.0);
    }

    // Back row: pins.
    for (i, &pin) in PINS_MM.iter().enumerate() {
        let c = [2.0 + 3.7 * i as f32, 16.0];
        parts.push(prism(
            &rings_flat(&[circle(c, pin * 0.5, false)]),
            top,
            base + PIN_TALL,
        ));
    }
    join(parts)
}

/// The parts as one closed shell, or as overlapping shells, which the
/// slicer fills as one, when the kernel will not join them.
fn join(parts: Vec<Mesh>) -> Mesh {
    let solids: Option<Vec<csg::Solid>> = parts
        .iter()
        .map(|m| csg::Solid::from_mesh(m).ok())
        .collect();
    if let Some(solids) = solids
        && let Ok(Some(one)) = csg::Solid::union_all(solids, None)
    {
        let mesh = one.to_mesh();
        if mesh.triangle_count() > 0 {
            return mesh;
        }
    }
    let mut all = Mesh::empty();
    for part in &parts {
        all.append(part);
    }
    all
}

/// Where `count` cards go on a `plate` mm plate: the middle of each, in
/// rows from the front left. `None` when they do not fit.
pub fn layout(count: usize, plate: [f32; 2]) -> Option<Vec<[f32; 2]>> {
    let [w, d] = CARD_MM;
    let fit = |room: f32, size: f32| ((room - 2.0 * EDGE_MM + GAP_MM) / (size + GAP_MM)).floor();
    let cols = fit(plate[0], w).max(0.0) as usize;
    let rows = fit(plate[1], d).max(0.0) as usize;
    if count == 0 || cols == 0 || rows == 0 || cols * rows < count {
        return None;
    }
    // As few rows as fit, then as few columns as keep that many rows, so
    // five cards go three and two rather than four and one; centred.
    let mut use_cols = cols.min(count);
    while use_cols > 1 && count.div_ceil(use_cols - 1) == count.div_ceil(use_cols) {
        use_cols -= 1;
    }
    let use_rows = count.div_ceil(use_cols);
    let block = [
        use_cols as f32 * (w + GAP_MM) - GAP_MM,
        use_rows as f32 * (d + GAP_MM) - GAP_MM,
    ];
    let x0 = (plate[0] - block[0]) * 0.5 + w * 0.5;
    let y0 = (plate[1] - block[1]) * 0.5 + d * 0.5;
    Some(
        (0..count)
            .map(|i| {
                let (col, row) = (i % use_cols, i / use_cols);
                [
                    x0 + col as f32 * (w + GAP_MM),
                    y0 + row as f32 * (d + GAP_MM),
                ]
            })
            .collect(),
    )
}

/// Where the eight cards of a RERF go on a `plate` mm plate: the middle
/// of each in zone order, and whether each turns a quarter so it fits its
/// zone. `None` when the zones are too small for a card either way.
pub fn rerf_layout(plate: [f32; 2]) -> Option<(Vec<[f32; 2]>, bool)> {
    let slots = crate::scene::rerf_slots(plate[0], plate[1]);
    let first = slots.first()?;
    let [w, d] = CARD_MM;
    let turn = if first.width >= w && first.depth >= d {
        false
    } else if first.width >= d && first.depth >= w {
        true
    } else {
        return None;
    };
    let spots = slots.iter().map(|s| [s.center_x, s.center_y]).collect();
    Some((spots, turn))
}

/// Whether `machine` runs Anycubic's own test from a file named R_E_R_F.
pub fn runs_rerf(machine: Machine) -> bool {
    machine.vendor.eq_ignore_ascii_case("Anycubic")
}

/// How `machine` prints a test in `format` files: every card in one print
/// when a file it reads can cure a layer in steps, else its own RERF on an
/// Anycubic, else one card at a time.
pub fn plan_for(machine: Machine, format: PrintFormat) -> Plan {
    if machine.stacks_exposures(format) || !crate::formats::stacking_formats(machine).is_empty() {
        Plan::Steps
    } else if runs_rerf(machine) {
        Plan::Rerf
    } else {
        Plan::One
    }
}

/// How a test prints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plan {
    /// A card for each time, all in one print, each cured for its own
    /// time.
    Steps,
    /// Eight cards numbered by zone for an Anycubic printer's own test: a
    /// file named R_E_R_F, whose time the printer steps from zone to zone.
    Rerf,
    /// One card, cured for the plate's time.
    One,
}

/// What each card of a test says, where its middle goes, whether the cards
/// turn a quarter, and each card's own time.
struct Cards {
    texts: Vec<String>,
    spots: Vec<[f32; 2]>,
    turn: bool,
    own: Vec<Option<f32>>,
}

/// The cards of a test, ready for
/// [`crate::scene::Document::add_models`]. `times` are the cards' times for
/// [`Plan::Steps`]; the other plans cure for the plate's.
pub fn models(
    plan: Plan,
    times: &[f32],
    settings: &PrintSettings,
    plate: [f32; 2],
) -> Result<Vec<NewModel>, String> {
    let plate_s = settings.exposure_s;
    let Cards {
        texts,
        spots,
        turn,
        own,
    } = match plan {
        Plan::Steps => {
            if times.is_empty() {
                return Err("Give the test at least one time.".into());
            }
            if times.len() > MOST {
                return Err(format!("A test takes {MOST} cards at most."));
            }
            let spots = layout(times.len(), plate).ok_or_else(|| match room_for(plate) {
                0 => "A card does not fit this plate.".to_string(),
                room => format!("{} cards do not fit this plate; {room} do.", times.len()),
            })?;
            Cards {
                texts: times.iter().map(|&t| label(t, times)).collect(),
                spots,
                turn: false,
                own: times.iter().map(|&t| Some(t)).collect(),
            }
        }
        Plan::Rerf => {
            let (spots, turn) =
                rerf_layout(plate).ok_or("This plate's RERF zones are too small for a card.")?;
            Cards {
                texts: (1..=spots.len()).map(|zone| zone.to_string()).collect(),
                own: vec![None; spots.len()],
                spots,
                turn,
            }
        }
        Plan::One => Cards {
            texts: vec![label(plate_s, &[plate_s])],
            spots: layout(1, plate).ok_or("A card does not fit this plate.")?,
            turn: false,
            own: vec![None],
        },
    };
    let base = base_mm(settings);
    let [w, d] = CARD_MM;
    let meshes: Vec<Mesh> = texts
        .par_iter()
        .map(|text| card(text, base).transformed(|p| [p[0] - w * 0.5, p[1] - d * 0.5, p[2]]))
        .collect();
    Ok(meshes
        .into_iter()
        .zip(texts)
        .zip(spots)
        .zip(own)
        .map(|(((mesh, text), at), exposure_s)| NewModel {
            name: match plan {
                Plan::Rerf => format!("RERF zone {text}"),
                _ => format!("Exposure {text}"),
            },
            mesh,
            at: Vec3::new(at[0], at[1], 0.0),
            turn_deg: if turn { 90.0 } else { 0.0 },
            exposure_s,
        })
        .collect())
}

/// How many cards fit on a `plate` mm plate.
pub fn room_for(plate: [f32; 2]) -> usize {
    let [w, d] = CARD_MM;
    let fit = |room: f32, size: f32| ((room - 2.0 * EDGE_MM + GAP_MM) / (size + GAP_MM)).floor();
    (fit(plate[0], w).max(0.0) * fit(plate[1], d).max(0.0)) as usize
}

/// A closed ring of points, counter-clockwise for a solid.
type Ring = Vec<[f32; 2]>;

fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> Ring {
    vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
}

/// A circle as a polygon fine enough to look round at any screen's
/// pixels, clockwise when it is a hole.
fn circle(c: [f32; 2], r: f32, hole: bool) -> Ring {
    let n = ((r * 80.0).ceil() as usize).clamp(16, 64);
    let mut ring: Ring = (0..n)
        .map(|i| {
            let a = std::f32::consts::TAU * i as f32 / n as f32;
            [c[0] + r * a.cos(), c[1] + r * a.sin()]
        })
        .collect();
    if hole {
        ring.reverse();
    }
    ring
}

/// The area inside `rings`, a ring inside another a hole.
fn rings_flat(rings: &[Ring]) -> Flat {
    let mut b = Path::builder();
    for ring in rings {
        b.begin(point(ring[0][0], ring[0][1]));
        for p in &ring[1..] {
            b.line_to(point(p[0], p[1]));
        }
        b.end(true);
    }
    Flat::fill(&b.build(), 0.001, FillRule::EvenOdd).unwrap_or_default()
}

/// `text` in bold, as large as fits a `size` box at `at`, centred in it.
fn label_flat(text: &str, at: [f32; 2], size: [f32; 2]) -> Option<Flat> {
    let style = TextStyle {
        weight: 700.0,
        height_mm: 3.5,
        ..TextStyle::default()
    };
    let laid = text::layout(text, &style).ok()?;
    let mut flat = Flat::fill(&laid.path, 0.01, FillRule::NonZero)?;
    let (lo, hi) = flat.bounds();
    let ink = [hi[0] - lo[0], hi[1] - lo[1]];
    if !(ink[0] > 0.0 && ink[1] > 0.0) {
        return None;
    }
    let scale = (size[0] / ink[0]).min(size[1] / ink[1]).min(1.0);
    for p in &mut flat.points {
        p[0] = at[0] + (size[0] - ink[0] * scale) * 0.5 + (p[0] - lo[0]) * scale;
        p[1] = at[1] + (size[1] - ink[1] * scale) * 0.5 + (p[1] - lo[1]) * scale;
    }
    Some(flat)
}

/// `flat` pushed straight up from `z0` to `z1`: a closed solid.
fn prism(flat: &Flat, z0: f32, z1: f32) -> Mesh {
    let n = flat.points.len() as u32;
    let mut vertices = Vec::with_capacity(flat.points.len() * 2);
    for z in [z0, z1] {
        vertices.extend(flat.points.iter().map(|p| [p[0], p[1], z]));
    }
    let mut indices = Vec::with_capacity(flat.tris.len() * 6);
    for &[a, b, c] in &flat.tris {
        indices.extend_from_slice(&[a, c, b]);
        indices.extend_from_slice(&[a + n, b + n, c + n]);
    }
    // The outline runs with the inside on its left, so the outside of each
    // wall faces right.
    for [p, q] in flat.boundary() {
        indices.extend_from_slice(&[p, q, q + n, p, q + n, p + n]);
    }
    Mesh { vertices, indices }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_spread_evenly_and_round_to_hundredths() {
        assert_eq!(times(1.0, 3.0, 5), vec![1.0, 1.5, 2.0, 2.5, 3.0]);
        assert_eq!(times(3.0, 1.0, 3), vec![1.0, 2.0, 3.0]);
        let t = times(1.25, 3.75, 8);
        assert_eq!(t.len(), 8);
        assert!((t[1] - 1.61).abs() < 1e-4, "{t:?}");
        // Times that round together count once.
        assert_eq!(times(2.0, 2.001, 4), vec![2.0]);
        assert_eq!(times(2.0, 2.0, 1), vec![2.0]);
    }

    #[test]
    fn labels_use_tenths_when_they_can() {
        let all = [1.0, 1.5, 2.0];
        assert_eq!(label(1.5, &all), "1.5s");
        let all = [1.25, 1.61];
        assert_eq!(label(1.25, &all), "1.25s");
        assert_eq!(range_round(2.5), (1.3, 3.8));
        assert_eq!(range_round(f32::NAN), (1.3, 3.8));
    }

    #[test]
    fn the_card_is_one_closed_solid_with_every_feature() {
        let base = 1.2;
        let mesh = card("2.40s", base);
        let (lo, hi) = mesh.bounds().unwrap();
        assert!(
            lo[0].abs() < 1e-3 && lo[1].abs() < 1e-3 && lo[2].abs() < 1e-3,
            "{lo:?}"
        );
        assert!((hi[0] - CARD_MM[0]).abs() < 1e-3 && (hi[1] - CARD_MM[1]).abs() < 1e-3);
        assert!((hi[2] - (base + FIN_TALL)).abs() < 1e-3, "{hi:?}");
        let solid = csg::Solid::from_mesh(&mesh).expect("closed");
        let volume = solid.volume() as f32;
        // The base, plus the features: the hole block and walls most of it.
        let slab = CARD_MM[0] * CARD_MM[1] * base;
        assert!(
            volume > slab + 200.0 && volume < slab + 300.0,
            "{volume} vs {slab}"
        );
    }

    #[test]
    fn prisms_are_closed_and_face_out() {
        let flat = rings_flat(&[rect(0.0, 0.0, 4.0, 3.0), circle([2.0, 1.5], 0.5, true)]);
        let mesh = prism(&flat, 0.0, 2.0);
        let solid = csg::Solid::from_mesh(&mesh).expect("closed");
        let want = 4.0 * 3.0 * 2.0 - std::f32::consts::PI * 0.25 * 2.0;
        assert!(
            ((solid.volume() as f32) - want).abs() < 0.05,
            "{}",
            solid.volume()
        );
        // Outward: the signed volume is positive without any turning over.
        let signed: f32 = mesh
            .indices
            .chunks_exact(3)
            .map(|t| {
                let [a, b, c] = [0, 1, 2].map(|k| glam::Vec3::from(mesh.vertices[t[k] as usize]));
                a.dot(b.cross(c)) / 6.0
            })
            .sum();
        assert!(signed > 0.0);
    }

    #[test]
    fn cards_lay_out_on_the_plate_without_touching() {
        let plate = [143.0, 89.0];
        let spots = layout(8, plate).unwrap();
        assert_eq!(spots.len(), 8);
        let [w, d] = CARD_MM;
        for (i, a) in spots.iter().enumerate() {
            assert!(a[0] - w * 0.5 >= 0.0 && a[0] + w * 0.5 <= plate[0], "{a:?}");
            assert!(a[1] - d * 0.5 >= 0.0 && a[1] + d * 0.5 <= plate[1], "{a:?}");
            for b in &spots[i + 1..] {
                let apart = (a[0] - b[0]).abs() >= w + 1.0 || (a[1] - b[1]).abs() >= d + 1.0;
                assert!(apart, "{a:?} {b:?}");
            }
        }
        assert!(layout(40, plate).is_none());
        assert!(room_for(plate) >= 8);
        assert!(layout(1, [40.0, 30.0]).is_some());
        assert!(layout(1, [20.0, 20.0]).is_none());
    }

    fn plate_settings() -> PrintSettings {
        PrintSettings {
            layer_mm: 0.05,
            exposure_s: 2.0,
            bottom_layers: 4,
            transition_layers: 2,
            ..PrintSettings::default()
        }
    }

    #[test]
    fn a_card_per_time_carries_its_time_and_fits_the_plate() {
        let s = plate_settings();
        let t = times(1.0, 3.0, 5);
        let plate = [120.0, 70.0];
        let cards = models(Plan::Steps, &t, &s, plate).unwrap();
        assert_eq!(cards.len(), 5);
        for (model, &time) in cards.iter().zip(&t) {
            assert_eq!(model.exposure_s, Some(time));
            assert_eq!(model.turn_deg, 0.0);
            assert!(model.name.ends_with(&label(time, &t)), "{}", model.name);
            // The mesh sits round its own middle, on the plate.
            let (min, max) = model.mesh.bounds().unwrap();
            assert!((min[0] + max[0]).abs() < 0.05 && (min[1] + max[1]).abs() < 0.05);
            assert!(min[2].abs() < 1e-4);
            assert!(
                model.at.x - CARD_MM[0] * 0.5 >= 0.0 && model.at.x + CARD_MM[0] * 0.5 <= plate[0]
            );
            assert!(
                model.at.y - CARD_MM[1] * 0.5 >= 0.0 && model.at.y + CARD_MM[1] * 0.5 <= plate[1]
            );
        }
        let err = models(Plan::Steps, &times(1.0, 3.0, 16), &s, plate).unwrap_err();
        assert!(err.contains("do not fit"), "{err}");
        assert!(models(Plan::Steps, &[], &s, plate).is_err());
    }

    #[test]
    fn rerf_cards_fill_the_zones_in_order_and_turn_on_narrow_plates() {
        let s = plate_settings();
        // Wide zones take the card as it is.
        let (spots, turn) = rerf_layout([298.0, 165.0]).unwrap();
        assert!(!turn);
        assert_eq!(spots.len(), 8);
        assert!(spots[0][0] < spots[1][0] && spots[0][1] < spots[4][1]);
        // A 4K plate's zones are too narrow for the card, but not on end.
        let (_, turn) = rerf_layout([132.8, 74.7]).unwrap();
        assert!(turn);
        assert!(rerf_layout([100.0, 40.0]).is_none());
        let cards = models(Plan::Rerf, &[], &s, [132.8, 74.7]).unwrap();
        assert_eq!(cards.len(), 8);
        assert!(
            cards
                .iter()
                .all(|m| m.exposure_s.is_none() && m.turn_deg == 90.0)
        );
        assert_eq!(cards[0].name, "RERF zone 1");
        // One card cures for the plate's time.
        let one = models_for_one(&s);
        assert_eq!(one.len(), 1);
        assert!(one[0].exposure_s.is_none());
        assert_eq!(one[0].name, "Exposure 2.0s");
    }

    fn models_for_one(s: &PrintSettings) -> Vec<NewModel> {
        models(Plan::One, &[], s, [120.0, 70.0]).unwrap()
    }

    #[test]
    fn each_printer_gets_a_test_it_can_print() {
        let m = Machine::photon_m3_max();
        assert_eq!(plan_for(m, m.default_format()), Plan::Rerf);
        let mut chitu = m;
        chitu.vendor = "Elegoo";
        chitu.format_name = "GOO";
        chitu.native_photon = false;
        assert_eq!(plan_for(chitu, PrintFormat::Goo), Plan::Steps);
        let mut other = chitu;
        other.format_name = "SL1";
        assert_eq!(plan_for(other, PrintFormat::Sl1), Plan::One);
    }
}
