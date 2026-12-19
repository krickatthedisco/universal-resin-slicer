//! UniFormation GKone `.jxs`: a zip of 24-bit PNG layers (`00000.png`, ...),
//! `config.ini` with the print settings, and `control.json`, the action list
//! the printer runs in order: G-code lines, layer images, blank screens and
//! delays. Z moves are relative (`G91`) with feed rates in mm/min, and the
//! board does not wait for a move to finish, so each move is followed by a
//! delay as long as the move.
//!
//! The GKone's screen is 4920 x 2880. The GK3 printers also list `.jxs`
//! files, but theirs are encrypted CTB; Amber writes those as `.ctb`.
//!
//! Layout as documented by UVtools.

use crate::archive::{self, PngKind, num, one_line};
use crate::printer::{Leg, LiftSupport, Machine, PrintSettings};
use crate::slice::{Slice, TripAt};
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::io::{self, BufWriter, Seek, Write};
use std::path::Path;
use zip::ZipWriter;

/// The only screen the format drives.
pub const RESOLUTION: (u32, u32) = (4920, 2880);
const HEADER: [&str; 4] = ["G21", "G91", "M17", "M106 S0"];
const LIGHT_OFF: &str = "M106 S0";

/// The light on at `power`, 0 to 255.
fn light_on(power: u16) -> String {
    format!("M106 S{power}")
}

pub fn write_jxs(
    path: &Path,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
) -> io::Result<()> {
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("print")
        .to_string();
    let bytes = encode_jxs(slice, machine, settings, &name)?;
    let mut out = BufWriter::new(std::fs::File::create(path)?);
    out.write_all(&bytes)?;
    out.flush()
}

pub fn encode_jxs(
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    name: &str,
) -> io::Result<Vec<u8>> {
    let mut out = io::Cursor::new(Vec::new());
    encode_into(&mut out, slice, machine, settings, name)?;
    Ok(out.into_inner())
}

fn encode_into<W: Write + Seek>(
    w: &mut W,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    name: &str,
) -> io::Result<()> {
    if slice.layers.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "nothing to export",
        ));
    }
    if (slice.width, slice.height) != RESOLUTION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "JXS files drive the UniFormation GKone's {}x{} screen; this print is {}x{}",
                RESOLUTION.0, RESOLUTION.1, slice.width, slice.height
            ),
        ));
    }
    let s = settings.sanitized();
    let plan = plan(slice, machine, &s);
    let mut zip = ZipWriter::new(w);
    archive::write_layers(&mut zip, slice, PngKind::Rgb, |i| format!("{i:05}.png"))?;
    archive::write_text(
        &mut zip,
        "config.ini",
        config(slice, &s, name, &plan).as_bytes(),
    )?;
    let control = json!({
        "total_time": slice.seconds as f32,
        "total_slices": slice.layers.len(),
        "used_material": round3(slice.cured_ml),
        "action_list": plan.actions,
    });
    let text = serde_json::to_string_pretty(&control).map_err(io::Error::other)?;
    archive::write_text(&mut zip, "control.json", text.as_bytes())?;
    zip.finish()?;
    Ok(())
}

/// The action list, and the last move, which `config.ini` repeats.
struct Plan {
    actions: Vec<Value>,
    footer: String,
}

fn ms(seconds: f32) -> u32 {
    (seconds.max(0.0) * 1000.0).round() as u32
}

/// Microns as millimetres, three decimals.
fn mm(um: i64) -> String {
    num(um as f32 / 1000.0, 3)
}

fn round3(v: f32) -> f64 {
    (v as f64 * 1000.0).round() / 1000.0
}

/// A relative move, then the time it takes. Distances are whole microns so
/// the relative steps add up to each layer's height exactly.
fn push_move(actions: &mut Vec<Value>, um: i64, speed_mm_s: f32) -> String {
    let speed = speed_mm_s.max(0.05);
    let line = format!("G0 Z{} F{}", mm(um), num(speed * 60.0, 2));
    actions.push(json!(["gcode", line]));
    let secs = um.unsigned_abs() as f32 / 1000.0 / speed;
    actions.push(json!(["delay", ((secs * 1000.0).ceil() as u32).max(1)]));
    line
}

fn plan(slice: &Slice, machine: Machine, s: &PrintSettings) -> Plan {
    let before_cure = ms(s.light_off_s + s.rest_before_s);
    let after_lift = ms(s.rest_after_lift_s);
    let mut actions = Vec::with_capacity(slice.layers.len() * 12 + 8);
    for line in HEADER {
        actions.push(json!(["gcode", line]));
    }
    let mut z_um = 0i64;
    let mut footer = String::new();
    for (i, layer) in slice.layers.iter().enumerate() {
        let exposure_s = layer.exposure_s;
        let trip = slice.written_move(layer, s, LiftSupport::ALL, TripAt::Before);
        let target = (layer.z_top_mm as f64 * 1000.0).round() as i64;
        let step = target - z_um;
        let lift = (trip.lift_mm as f64 * 1000.0).round() as i64;
        if lift > step && lift > 0 {
            let mm = |um: i64| um as f32 / 1000.0;
            let legs = trip.path(mm(z_um), mm(z_um + lift), mm(target));
            let mut at = z_um;
            for (k, &(to, speed, leg)) in legs.iter().enumerate() {
                let to = (to as f64 * 1000.0).round() as i64;
                footer = push_move(&mut actions, to - at, speed);
                at = to;
                let top = matches!(leg, Leg::Peel | Leg::Lift)
                    && legs
                        .get(k + 1)
                        .is_some_and(|next| matches!(next.2, Leg::Retract | Leg::Approach));
                if top && after_lift > 0 {
                    actions.push(json!(["delay", after_lift]));
                }
            }
        } else if step != 0 {
            footer = push_move(&mut actions, step, trip.lift_speed);
        }
        let rest = before_cure + ms(s.extra_rest_at(layer.index, layer.z_top_mm));
        if rest > 0 {
            actions.push(json!(["delay", rest]));
        }
        actions.push(json!(["layerno", i + 1]));
        actions.push(json!(["slice", format!("{{PWD}}/{i:05}.png")]));
        let power = s.light_pwm(layer.index < s.bottom_layers);
        actions.push(json!(["gcode", light_on(power)]));
        actions.push(json!(["delay", ms(exposure_s)]));
        actions.push(json!(["gcode", LIGHT_OFF]));
        actions.push(json!(["slice", "<BLANK>"]));
        z_um = target;
    }
    // Lift the part clear of the vat, up to the top of the axis.
    let top = (machine.size_z as f64 * 1000.0).round() as i64;
    if top > z_um {
        footer = push_move(&mut actions, top - z_um, s.one_stage().lift_speed);
    }
    Plan { actions, footer }
}

fn config(slice: &Slice, s: &PrintSettings, name: &str, plan: &Plan) -> String {
    let before_cure = ms(s.light_off_s + s.rest_before_s);
    let mut c = String::with_capacity(1024);
    let mut line = |key: &str, value: String| {
        let _ = write!(c, "{key}={value}\r\n");
    };
    line("Action", "print".into());
    line("FirstLayerTime", ms(s.bottom_exposure_s).to_string());
    line("LayerTime", ms(s.exposure_s).to_string());
    line("NumFade", s.transition_layers.to_string());
    line("NumLayers", slice.layers.len().to_string());
    line("UsedMaterial", num(slice.cured_ml, 3));
    line("layerHeight", num(s.layer_mm, 3));
    line("nJobName", one_line(name));
    line("NumBottomLayers", s.bottom_layers.to_string());
    let normal = s.layer_move(s.bottom_layers);
    let [(lift1, up1), (lift2, up2)] = normal.lift_stages();
    line("LiftDistance1", num(lift1, 2));
    line("LiftFeedrate1", num(up1 * 60.0, 2));
    if lift2 > 0.0 {
        line("LiftDistance2", num(lift2, 2));
        line("LiftFeedrate2", num(up2 * 60.0, 2));
    } else {
        line("LiftDistance2", "0".into());
        line("LiftFeedrate2", num(s.retract_speed * 60.0, 2));
    }
    line(
        "BottomLiftFeedrate",
        num(s.one_stage().bottom_lift_speed * 60.0, 2),
    );
    line(
        "RetractFeedrate",
        num(s.one_stage().retract_speed * 60.0, 2),
    );
    line("ZMoveTimeCompensation", before_cure.to_string());
    line("ZMoveTimeCompensationBottom", before_cure.to_string());
    line("OnLightCode", light_on(s.light_pwm(false)));
    line("OffLightCode", LIGHT_OFF.into());
    line("GcodeHeader", HEADER.join("|"));
    line("GcodeFooter", plan.footer.clone());
    line("ApplicationName", format!("Amber {}", crate::VERSION));
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctb::tests::pw0;
    use crate::slice::Layer;
    use std::io::Read;

    fn gkone() -> Machine {
        Machine::from_profile(crate::catalog::find("uniformation-gkone").unwrap())
    }

    fn slice_of(w: u32, h: u32, images: &[Vec<u8>]) -> Slice {
        let layers = images
            .iter()
            .enumerate()
            .map(|(i, img)| Layer {
                index: i as u32,
                z_top_mm: 0.05 * (i + 1) as f32,
                thickness_mm: 0.05,
                exposure_s: 2.5,
                motion: crate::printer::PrintSettings::default().layer_move(i as u32),
                rle: pw0(img),
                nonzero: 0,
                coverage: 0.0,
                islands: Vec::new(),
                seals_cavity_px: 0,
            })
            .collect();
        Slice {
            width: w,
            height: h,
            layers,
            cured_ml: 1.5,
            weight_g: 1.65,
            seconds: 600,
            warnings: Vec::new(),
            thumbnail: crate::thumbs::Picture::default(),
            cavity_ml: 0.0,
            sealed_layers: 0,
            cups: Vec::new(),
        }
    }

    /// A slice on the GKone's screen: a filled square that grows each layer.
    fn gkone_slice(layers: u32) -> Slice {
        let (w, h) = RESOLUTION;
        let images: Vec<Vec<u8>> = (0..layers)
            .map(|i| {
                let side = 40 + 20 * i;
                let mut px = vec![0u8; (w * h) as usize];
                for y in 1000..1000 + side {
                    for x in 2000..2000 + side {
                        px[(y * w + x) as usize] = 255;
                    }
                }
                px[0] = 128;
                px
            })
            .collect();
        slice_of(w, h, &images)
    }

    fn entries(bytes: &[u8]) -> zip::ZipArchive<io::Cursor<&[u8]>> {
        zip::ZipArchive::new(io::Cursor::new(bytes)).unwrap()
    }

    fn text(zip: &mut zip::ZipArchive<io::Cursor<&[u8]>>, name: &str) -> String {
        let mut s = String::new();
        zip.by_name(name).unwrap().read_to_string(&mut s).unwrap();
        s
    }

    #[test]
    fn archive_holds_numbered_rgb_layers_config_and_actions() {
        let slice = gkone_slice(3);
        let s = PrintSettings {
            bottom_layers: 1,
            ..Default::default()
        };
        let bytes = encode_jxs(&slice, gkone(), &s, "job\nname").unwrap();
        let mut zip = entries(&bytes);
        for want in [
            "00000.png",
            "00001.png",
            "00002.png",
            "config.ini",
            "control.json",
        ] {
            assert!(zip.by_name(want).is_ok(), "{want} missing");
        }
        assert_eq!(zip.len(), 5);
        // Layers are 24-bit color PNGs with the gray in every channel.
        let mut png = Vec::new();
        zip.by_name("00002.png")
            .unwrap()
            .read_to_end(&mut png)
            .unwrap();
        let decoder = png::Decoder::new(io::Cursor::new(&png[..]));
        let mut reader = decoder.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height), RESOLUTION);
        assert_eq!(info.color_type, png::ColorType::Rgb);
        let at = |x: u32, y: u32| &buf[((y * info.width + x) * 3) as usize..][..3];
        assert_eq!(at(2000, 1000), [255, 255, 255]);
        assert_eq!(at(2079, 1079), [255, 255, 255]);
        assert_eq!(at(2080, 1000), [0, 0, 0]);
        assert_eq!(at(0, 0), [136, 136, 136]);

        let config = text(&mut zip, "config.ini");
        assert!(config.ends_with("\r\n"));
        let get = |key: &str| {
            config
                .lines()
                .find_map(|l| l.strip_prefix(&format!("{key}=")))
                .unwrap_or_else(|| panic!("{key} missing"))
                .to_string()
        };
        assert_eq!(get("Action"), "print");
        assert_eq!(get("NumLayers"), "3");
        assert_eq!(get("nJobName"), "job name");
        assert_eq!(get("LayerTime"), ms(s.exposure_s).to_string());
        assert_eq!(get("FirstLayerTime"), ms(s.bottom_exposure_s).to_string());
        assert_eq!(get("GcodeHeader"), "G21|G91|M17|M106 S0");
        assert!(get("GcodeFooter").starts_with("G0 Z"));

        let control: Value = serde_json::from_str(&text(&mut zip, "control.json")).unwrap();
        assert_eq!(control["total_slices"], 3);
        let actions = control["action_list"].as_array().unwrap();
        let slices: Vec<_> = actions
            .iter()
            .filter(|a| a[0] == "slice" && a[1] != "<BLANK>")
            .map(|a| a[1].as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            slices,
            ["{PWD}/00000.png", "{PWD}/00001.png", "{PWD}/00002.png"]
        );
        let numbers: Vec<_> = actions
            .iter()
            .filter(|a| a[0] == "layerno")
            .map(|a| a[1].as_u64().unwrap())
            .collect();
        assert_eq!(numbers, [1, 2, 3]);
    }

    /// Run the action list like the board would and check every exposure
    /// happens at its layer's height, with the light off while moving.
    #[test]
    fn actions_put_each_layer_at_its_height() {
        let mut slice = slice_of(8, 4, &vec![vec![255u8; 32]; 25]);
        let s = PrintSettings {
            bottom_layers: 3,
            transition_layers: 2,
            lift_mm: 6.0,
            bottom_lift_mm: 7.5,
            ..Default::default()
        };
        // Heights that are not whole microns must not drift.
        for (i, layer) in slice.layers.iter_mut().enumerate() {
            layer.z_top_mm = (i as f32 + 1.0) * 0.0333;
        }
        let mut two = s.clone();
        two.set_two_stage(true);
        slice.apply_moves(&two);
        walk_heights(&slice, &plan(&slice, gkone(), &two));
        slice.apply_moves(&s);
        let plan = plan(&slice, gkone(), &s);
        walk_heights(&slice, &plan);
        // The first lift is the bottom lift.
        assert_eq!(plan.actions[4], json!(["gcode", "G0 Z7.5 F120"]));
    }

    /// Follow the moves and check the light only comes on at each layer's
    /// height, the plate ends at the top, and each move waits long enough.
    fn walk_heights(slice: &Slice, plan: &Plan) {
        assert_eq!(&plan.actions[..4], &HEADER.map(|g| json!(["gcode", g]))[..]);
        let mut z_um = 0i64;
        let mut light = false;
        let mut layer = 0usize;
        let mut last_move: Option<f32> = None;
        for a in &plan.actions[4..] {
            match (a[0].as_str().unwrap(), &a[1]) {
                ("gcode", Value::String(g)) if g.starts_with("G0 Z") => {
                    assert!(!light, "moved with the light on");
                    let rest = &g[4..];
                    let (dz, f) = rest.split_once(" F").unwrap();
                    let dz: f64 = dz.parse().unwrap();
                    let f: f32 = f.parse().unwrap();
                    z_um += (dz * 1000.0).round() as i64;
                    last_move = Some((dz.abs() as f32) / (f / 60.0));
                }
                ("delay", Value::Number(n)) => {
                    if let Some(secs) = last_move.take() {
                        // A move's own delay covers the whole move.
                        assert!(n.as_u64().unwrap() as f32 >= secs * 1000.0 - 0.5);
                    }
                }
                ("gcode", Value::String(g)) if g.starts_with("M106 S") && g != LIGHT_OFF => {
                    let want = (slice.layers[layer].z_top_mm as f64 * 1000.0).round() as i64;
                    assert_eq!(z_um, want, "layer {layer}");
                    light = true;
                }
                ("gcode", Value::String(g)) if g == LIGHT_OFF => {
                    light = false;
                    layer += 1;
                }
                ("layerno", n) => assert_eq!(n.as_u64().unwrap(), layer as u64 + 1),
                ("slice", _) => {}
                other => panic!("unexpected action {other:?}"),
            }
        }
        assert_eq!(layer, slice.layers.len());
        assert!(!light);
        // Parked at the top of the axis.
        assert_eq!(z_um, (gkone().size_z as f64 * 1000.0).round() as i64);
    }

    #[test]
    fn light_power_and_the_first_layers_rest_reach_the_actions() {
        let slice = gkone_slice(3);
        let s = PrintSettings {
            bottom_layers: 1,
            light_off_s: 0.5,
            rest_before_s: 1.0,
            bottom_rest_before_s: 20.0,
            bottom_rest_height_mm: 0.0,
            light_pwm_pct: 75,
            bottom_light_pwm_pct: 60,
            ..PrintSettings::default()
        };
        let plan = plan(&slice, gkone(), &s);
        let lights: Vec<&str> = plan
            .actions
            .iter()
            .filter_map(|a| a[1].as_str())
            .filter(|g| g.starts_with("M106 S") && *g != LIGHT_OFF)
            .collect();
        assert_eq!(lights, ["M106 S153", "M106 S191", "M106 S191"]);
        // The wait just before each layer is shown.
        let rests: Vec<u64> = plan
            .actions
            .windows(2)
            .filter(|w| w[1][0] == "layerno")
            .map(|w| w[0][1].as_u64().unwrap())
            .collect();
        assert_eq!(rests, [20_500, 1_500, 1_500]);
        assert!(config(&slice, &s, "x", &plan).contains("OnLightCode=M106 S191\r\n"));
    }

    #[test]
    fn other_screens_are_refused() {
        let slice = slice_of(64, 32, &[vec![0u8; 64 * 32]]);
        let err = encode_jxs(&slice, gkone(), &PrintSettings::default(), "x").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }
}
