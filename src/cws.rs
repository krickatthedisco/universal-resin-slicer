//! `.cws` zips for NovaMaker (Nova3D) printers and Creation Workshop:
//!
//! * NovaMaker: `slice.conf`, layer PNGs named `Amber000.png`, ... and a
//!   G-code script. Nova3D's monochrome panels driven as color ones (Bene4
//!   Mono, Bene5, Elfin2 Mono SE, Whale) take three pixels per PNG pixel,
//!   blue first.
//! * Creation Workshop (Wanhao D7): `manifest.xml` listing the layers, the
//!   `.slicing` build profile, opaque RGBA layer PNGs and the same script.
//!
//! The script uses relative Z moves and Creation Workshop's comment
//! commands: `;<Slice> n` shows a layer, `;<Delay> ms` waits.
//!
//! Layout as documented by UVtools.

use crate::archive::{self, PngKind, num, xml_escape};
use crate::printer::{Leg, LiftSupport, Machine, PrintSettings};
use crate::slice::{Slice, TripAt};
use std::fmt::Write as _;
use std::io::{self, BufWriter, Seek, Write};
use std::path::Path;
use zip::ZipWriter;

/// Name of the script and prefix of the layer images. It must not end in a
/// digit, or the layer number would run into it.
const JOB: &str = "Amber";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flavor {
    /// NovaMaker `slice.conf` and 8-bit gray layers.
    NovaMaker,
    /// NovaMaker with three pixels packed in each PNG pixel.
    NovaMakerRgb,
    /// Creation Workshop manifest and RGBA layers.
    CreationWorkshop,
}

impl Flavor {
    pub fn for_machine(machine: Machine) -> Self {
        match machine.format_name {
            "RGB" => Self::NovaMakerRgb,
            "XML" => Self::CreationWorkshop,
            _ => Self::NovaMaker,
        }
    }

    fn png(self) -> PngKind {
        match self {
            Self::NovaMaker => PngKind::Gray,
            Self::NovaMakerRgb => PngKind::PackedBgr,
            Self::CreationWorkshop => PngKind::Rgba,
        }
    }
}

pub fn write_cws(
    path: &Path,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
) -> io::Result<()> {
    let file = std::fs::File::create(path)?;
    let mut out = BufWriter::with_capacity(1 << 20, file);
    encode_into(
        &mut out,
        slice,
        machine,
        settings,
        Flavor::for_machine(machine),
    )?;
    out.flush()
}

pub fn encode_cws(
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    flavor: Flavor,
) -> io::Result<Vec<u8>> {
    let mut out = io::Cursor::new(Vec::new());
    encode_into(&mut out, slice, machine, settings, flavor)?;
    Ok(out.into_inner())
}

/// `Amber000.png`: zero-padded to the digits of the layer count.
fn layer_name(index: usize, count: usize) -> String {
    let digits = count.to_string().len();
    format!("{JOB}{index:0digits$}.png")
}

fn encode_into<W: Write + Seek>(
    w: &mut W,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    flavor: Flavor,
) -> io::Result<()> {
    let n = slice.layers.len();
    if n == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "nothing to export",
        ));
    }
    if flavor == Flavor::NovaMakerRgb && !slice.width.is_multiple_of(3) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "this printer packs three pixels into one, so its width must be a multiple of 3, not {}",
                slice.width
            ),
        ));
    }
    let s = settings.sanitized();
    let mut zip = ZipWriter::new(w);
    match flavor {
        Flavor::NovaMaker | Flavor::NovaMakerRgb => {
            archive::write_text(
                &mut zip,
                "slice.conf",
                slice_conf(slice, machine, &s).as_bytes(),
            )?;
        }
        Flavor::CreationWorkshop => {
            archive::write_text(&mut zip, "manifest.xml", manifest(n).as_bytes())?;
            archive::write_text(
                &mut zip,
                &format!("{JOB}.slicing"),
                build_config(machine, &s).as_bytes(),
            )?;
        }
    }
    archive::write_layers(&mut zip, slice, flavor.png(), |i| layer_name(i, n))?;
    let mut script = String::new();
    if flavor == Flavor::CreationWorkshop {
        script.push_str(&build_header(slice, machine, &s));
    }
    script.push_str(&gcode(slice, machine, &s));
    archive::write_text(&mut zip, &format!("{JOB}.gcode"), script.as_bytes())?;
    zip.finish()?;
    Ok(())
}

/// NovaMaker's settings: one `name = value` per line, names padded to 24.
fn slice_conf(slice: &Slice, machine: Machine, s: &PrintSettings) -> String {
    let wait = s.light_off_s + s.rest_before_s;
    let lines: [(&str, String); 14] = [
        ("xppm", num(1.0 / machine.pixel_mm(), 4)),
        ("yppm", num(1.0 / machine.pixel_mm_y(), 4)),
        ("xres", machine.res_x.to_string()),
        ("yres", machine.res_y.to_string()),
        ("thickness", num(s.layer_mm, 4)),
        ("layers_num", slice.layers.len().to_string()),
        ("head_layers_num", s.bottom_layers.to_string()),
        ("layers_expo_ms", ms(s.exposure_s)),
        ("head_layers_expo_ms", ms(s.bottom_exposure_s)),
        ("wait_before_expo_ms", ms(wait)),
        ("lift_distance", num(s.lift_mm, 2)),
        ("lift_up_speed", num(s.one_stage().lift_speed * 60.0, 2)),
        (
            "lift_down_speed",
            num(s.one_stage().retract_speed * 60.0, 2),
        ),
        ("lift_when_finished", "80".into()),
    ];
    let mut out = format!(
        "# Amber {} {}\n# conf version 1.0\n\n",
        crate::VERSION,
        std::env::consts::ARCH
    );
    for (key, value) in lines {
        let _ = writeln!(out, "{key:<24}= {value}");
    }
    out
}

fn manifest(count: usize) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<manifest FileVersion=\"1\">\n  <Slices>\n",
    );
    for i in 0..count {
        let _ = writeln!(
            out,
            "    <Slice>\n      <name>{}</name>\n    </Slice>",
            layer_name(i, count)
        );
    }
    let _ = write!(
        out,
        "  </Slices>\n  <SliceProfile>\n    <name>{JOB}.slicing</name>\n  </SliceProfile>\n  <GCode>\n    <name>{JOB}.gcode</name>\n  </GCode>\n</manifest>\n"
    );
    out
}

/// Creation Workshop's build profile. The G-code templates are what
/// Creation Workshop would run if it re-sliced; this zip carries its own
/// script.
fn build_config(machine: Machine, s: &PrintSettings) -> String {
    let wait = s.light_off_s + s.rest_before_s;
    let header = "G21 ; Set units to be mm\nG91 ; Relative positioning\nM17 ; Enable motors";
    let footer = "M106 S0 ; UV off\nG4 P0 ; Wait for the last lift\nG1 Z40.0 F150.0 ; Lift clear of the resin\nG4 P0 ; Sync\nM18 ; Disable motors\n;<Completed>";
    let lift = "G1 Z($ZLiftDist * $ZDir) F{$CURSLICE < $NumFirstLayers?$ZBottomLiftRate:$ZLiftRate}\nG4 P0 ; Wait for the lift\n;<Delay> %d$TopTime\nG1 Z(($LayerThickness-$ZLiftDist) * $ZDir) F$ZRetractRate";
    let layer = ";<Slice> %d$CURSLICE\nM106 S255 ; UV on\n;{$CURSLICE < $NumFirstLayers?<Delay> %d$FirstLayerTime:<Delay> %d$LayerTime}\nM106 S0 ; UV off\n;<Slice> Blank\n;<Delay> %d$BlankTime";
    let fields: Vec<(&str, String)> = vec![
        ("DotsPermmX", num(1.0 / machine.pixel_mm(), 4)),
        ("DotsPermmY", num(1.0 / machine.pixel_mm_y(), 4)),
        ("XResolution", machine.res_x.to_string()),
        ("YResolution", machine.res_y.to_string()),
        ("BlankTime", ms(wait)),
        ("TopTime", ms(s.rest_after_lift_s)),
        ("PlatformTemp", "75".into()),
        ("ExportSVG", "0".into()),
        ("Export", "False".into()),
        ("ExportPNG", "False".into()),
        ("CalcSliceSize", "False".into()),
        ("XOffset", "0".into()),
        ("YOffset", "0".into()),
        ("Direction", "Bottom_Up".into()),
        ("LiftDistance", num(s.lift_mm, 2)),
        ("SlideTiltValue", "0".into()),
        ("SettleTime", ms(wait)),
        (
            "AntiAliasing",
            if s.anti_alias > 1 { "True" } else { "False" }.into(),
        ),
        ("UseMainLiftGCode", "False".into()),
        ("AntiAliasingValue", s.anti_alias.to_string()),
        ("LiftFeedRate", num(s.one_stage().lift_speed * 60.0, 2)),
        (
            "BottomLiftFeedRate",
            num(s.one_stage().bottom_lift_speed * 60.0, 2),
        ),
        (
            "LiftRetractRate",
            num(s.one_stage().retract_speed * 60.0, 2),
        ),
        ("ExportOption", "ZIP".into()),
        ("RenderOutlines", "False".into()),
        ("OutlineWidth_Inset", "2".into()),
        ("OutlineWidth_Outset", "0".into()),
        ("FlipX", "False".into()),
        ("FlipY", "False".into()),
        ("Notes", format!("Exported by Amber {}", crate::VERSION)),
        ("GCodeHeader", header.into()),
        ("GCodeFooter", footer.into()),
        ("GCodeLift", lift.into()),
        ("GCodeLayer", layer.into()),
        ("MinTestExposure", "5000".into()),
        ("TestExposureStep", "100".into()),
        ("ExportPreview", "None".into()),
        ("UseMask", "False".into()),
        ("MaskFilename", "False".into()),
    ];
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<SliceBuildConfig FileVersion=\"2\">\n",
    );
    for (key, value) in fields {
        let _ = writeln!(out, "  <{key}>{}</{key}>", xml_escape(&value));
    }
    out.push_str("</SliceBuildConfig>\n");
    out
}

/// The build parameters Creation Workshop heads its scripts with, which
/// its profile leaves out: layer height, times and bottom layers.
fn build_header(slice: &Slice, machine: Machine, s: &PrintSettings) -> String {
    let one = s.one_stage();
    let lines: [(&str, String); 18] = [
        (
            "Pix per mm X",
            format!("{} px/mm", num(1.0 / machine.pixel_mm(), 4)),
        ),
        (
            "Pix per mm Y",
            format!("{} px/mm", num(1.0 / machine.pixel_mm_y(), 4)),
        ),
        ("X Resolution", format!("{} px", machine.res_x)),
        ("Y Resolution", format!("{} px", machine.res_y)),
        ("Layer Thickness", format!("{} mm", num(s.layer_mm, 4))),
        ("Layer Time", format!("{} ms", ms(s.exposure_s))),
        (
            "Bottom Layers Time",
            format!("{} ms", ms(s.bottom_exposure_s)),
        ),
        ("Number of Bottom Layers", s.bottom_layers.to_string()),
        (
            "Blanking Layer Time",
            format!("{} ms", ms(s.light_off_s + s.rest_before_s)),
        ),
        ("Build Direction", "Bottom_Up".into()),
        ("Lift Distance", format!("{} mm", num(s.lift_mm, 2))),
        (
            "Z Lift Feed Rate",
            format!("{} mm/min", num(one.lift_speed * 60.0, 2)),
        ),
        (
            "Z Bottom Lift Feed Rate",
            format!("{} mm/min", num(one.bottom_lift_speed * 60.0, 2)),
        ),
        (
            "Z Lift Retract Rate",
            format!("{} mm/min", num(one.retract_speed * 60.0, 2)),
        ),
        ("Anti Aliasing Value", s.anti_alias.to_string()),
        ("Platform X Size", format!("{} mm", num(machine.size_x, 2))),
        ("Platform Y Size", format!("{} mm", num(machine.size_y, 2))),
        ("Platform Z Size", format!("{} mm", num(machine.size_z, 2))),
    ];
    let mut out = String::from(";(****Build and Slicing Parameters****)\n");
    for (key, value) in lines {
        let _ = writeln!(out, ";({key:<24}= {value} )");
    }
    let _ = writeln!(out, ";(Number of Slices        = {} )", slice.layers.len());
    out
}

fn ms(seconds: f32) -> String {
    num((seconds.max(0.0) * 1000.0).round(), 0)
}

/// Time for a move plus the 0.75 s settle Creation Workshop scripts allow.
fn move_ms(mm: f32, mm_per_s: f32) -> String {
    let seconds = 0.75
        + if mm > 0.0 && mm_per_s > 0.0 {
            mm / mm_per_s
        } else {
            0.0
        };
    ms((seconds * 100.0).round() / 100.0)
}

/// The whole script: relative moves, `;<Slice>` to show each layer and
/// `;<Delay>` waits. A delay written with a leading zero is the time the
/// move before it takes.
pub fn gcode(slice: &Slice, machine: Machine, s: &PrintSettings) -> String {
    let before_cure = s.light_off_s + s.rest_before_s;
    let mut g = String::with_capacity(420 * slice.layers.len() + 1024);
    let _ = writeln!(g, "; Generated by Amber {}", crate::VERSION);
    g.push_str(";START_GCODE_BEGIN\n");
    g.push_str("G21;Set units to be mm\n");
    g.push_str("G91;Partial positioning\n");
    g.push_str("M106 S0;Turn LED OFF\n");
    g.push_str("M17;Enable motors\n");
    g.push_str("G28 Z0;Home Z\n");
    g.push_str("G4 P0;Sync movements\n");
    g.push_str(";END_GCODE_BEGIN\n\n");

    let mut last_z = 0.0f32;
    let mut last_lift = (0.0f32, 1.0f32);
    // Whole microns, so the relative moves add up to each layer's height
    // exactly and never drift.
    let um = |v: f32| (v as f64 * 1000.0).round() as i64;
    for (i, layer) in slice.layers.iter().enumerate() {
        let exposure = layer.exposure_s;
        let trip = slice.written_move(layer, s, LiftSupport::ALL, TripAt::Before);
        let (lift, up) = (trip.lift_mm, trip.lift_speed);
        let z = layer.z_top_mm;
        let _ = writeln!(g, ";LAYER_START:{i}\n;PositionZ:{}mm", num(z, 3));
        let _ = writeln!(g, ";<Slice> {i}");
        if lift > 0.0 {
            // Relative moves: each leg from where the last one stopped.
            let legs = trip.path(last_z, z + lift, z);
            let two_up = legs
                .iter()
                .filter(|l| matches!(l.2, Leg::Peel | Leg::Lift))
                .count()
                > 1;
            let mut at = um(last_z);
            for (k, &(to, speed, leg)) in legs.iter().enumerate() {
                let note = match leg {
                    Leg::Peel => "Z Lift (1)",
                    Leg::Lift if two_up => "Z Lift (2)",
                    Leg::Lift => "Z Lift (1)",
                    Leg::Retract => "Retract (1)",
                    Leg::Approach => "Retract (2)",
                };
                let step = (um(to) - at) as f32 / 1000.0;
                let _ = writeln!(g, "G1 Z{} F{};{note}", num(step, 3), num(speed * 60.0, 2));
                let _ = writeln!(g, ";<Delay> 0{}", move_ms(step.abs(), speed));
                g.push_str("G4 P0;Sync movements\n");
                at = um(to);
                let top = matches!(leg, Leg::Peel | Leg::Lift)
                    && legs
                        .get(k + 1)
                        .is_some_and(|next| matches!(next.2, Leg::Retract | Leg::Approach));
                if top && s.rest_after_lift_s > 0.0 {
                    let _ = writeln!(g, ";<Delay> {}", ms(s.rest_after_lift_s));
                }
            }
        } else if z != last_z {
            let _ = writeln!(
                g,
                "G1 Z{} F{};Move Z",
                num((um(z) - um(last_z)) as f32 / 1000.0, 3),
                num(up * 60.0, 2)
            );
        }
        let rest = before_cure + s.extra_rest_at(layer.index, layer.z_top_mm);
        let _ = writeln!(g, ";<Delay> {}", ms(rest));
        let power = s.light_pwm(layer.index < s.bottom_layers);
        let _ = writeln!(g, "M106 S{power};Turn LED ON");
        let _ = writeln!(g, ";<Delay> {}", ms(exposure));
        g.push_str("M106 S0;Turn LED OFF\n");
        g.push_str(";LAYER_END\n\n");
        last_z = z;
        last_lift = (lift, trip.single().lift_speed);
    }

    // End: lift clear of the vat, then park at the top.
    g.push_str(";START_GCODE_END\n");
    g.push_str("M106 S0;Turn LED OFF\n");
    if last_z < machine.size_z {
        let top = (last_z + last_lift.0.max(4.0)).min(machine.size_z);
        let lift = top - last_z;
        let _ = writeln!(
            g,
            "G1 Z{} F{};Z Lift (1)",
            num(lift, 3),
            num(last_lift.1 * 60.0, 2)
        );
        let _ = writeln!(g, ";<Delay> 0{}", move_ms(lift, last_lift.1));
        g.push_str("G4 P0;Sync movements\n");
        if top < machine.size_z {
            let fastest = s
                .lift_speed
                .max(s.retract_speed)
                .max(s.bottom_lift_speed)
                .max(s.bottom_retract_speed);
            let rest = machine.size_z - top;
            let _ = writeln!(g, "G1 Z{} F{};Move Z", num(rest, 3), num(fastest * 60.0, 2));
            let _ = writeln!(g, ";<Delay> 0{}", move_ms(rest + lift, fastest));
            g.push_str("G4 P0;Sync movements\n");
        }
    }
    g.push_str("M18;Disable motors\n");
    g.push_str(";END_GCODE_END\n;<Completed>\n");
    g
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctb::tests::sample_slice;
    use std::io::Read;

    fn machine(id: &str, res_x: u32) -> Machine {
        let mut m = Machine::from_profile(crate::catalog::find(id).unwrap());
        m.res_x = res_x;
        m.res_y = 40;
        m
    }

    fn read(zip: &mut zip::ZipArchive<io::Cursor<Vec<u8>>>, name: &str) -> Vec<u8> {
        let mut bytes = Vec::new();
        zip.by_name(name).unwrap().read_to_end(&mut bytes).unwrap();
        bytes
    }

    fn decode(png_bytes: &[u8]) -> (png::OutputInfo, Vec<u8>) {
        let decoder = png::Decoder::new(io::Cursor::new(png_bytes));
        let mut reader = decoder.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        (info, buf)
    }

    #[test]
    fn novamaker_zip_has_conf_layers_and_script() {
        let (slice, images) = sample_slice();
        let m = machine("nova3d-bene4", 64);
        assert_eq!(Flavor::for_machine(m), Flavor::NovaMaker);
        let bytes = encode_cws(&slice, m, &PrintSettings::default(), Flavor::NovaMaker).unwrap();
        let mut zip = zip::ZipArchive::new(io::Cursor::new(bytes)).unwrap();
        let conf = String::from_utf8(read(&mut zip, "slice.conf")).unwrap();
        assert!(conf.contains("\nlayers_num              = 3\n"), "{conf}");
        assert!(conf.contains("\nxres                    = 64\n"));
        for (i, img) in images.iter().enumerate() {
            let (info, px) = decode(&read(&mut zip, &format!("Amber{i}.png")));
            assert_eq!((info.width, info.height), (64, 40));
            assert_eq!(&px, img);
        }
        let script = String::from_utf8(read(&mut zip, "Amber.gcode")).unwrap();
        assert_eq!(script.matches(";<Slice> ").count(), 3);
        assert_eq!(script.matches("M106 S255").count(), 3);
        assert!(script.contains("G91;"));
        assert!(script.trim_end().ends_with(";<Completed>"));
    }

    #[test]
    fn light_power_and_the_first_layers_rest_reach_the_script() {
        let (slice, _) = sample_slice();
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
        let script = gcode(&slice, machine("nova3d-bene4", 64), &s);
        let layers: Vec<&str> = script.split(";LAYER_START:").skip(1).collect();
        assert_eq!(layers.len(), 3);
        for (i, layer) in layers.iter().enumerate() {
            let (rest, power) = if i == 0 { (20_500, 153) } else { (1_500, 191) };
            let want = format!(";<Delay> {rest}\nM106 S{power};Turn LED ON");
            assert!(layer.contains(&want), "layer {i}: {layer}");
        }
    }

    #[test]
    fn relative_moves_add_up_to_each_layer() {
        let (mut slice, _) = sample_slice();
        let m = machine("nova3d-bene4", 64);
        let one = PrintSettings::default().sanitized();
        let mut two = one.clone();
        two.set_two_stage(true);
        for s in [one, two] {
            slice.apply_moves(&s);
            let script = gcode(&slice, m, &s);
            let mut z = 0.0f32;
            let mut layer = 0;
            for line in script.lines() {
                if let Some(rest) = line.strip_prefix("G1 Z") {
                    z += rest.split(' ').next().unwrap().parse::<f32>().unwrap();
                }
                if line == ";LAYER_END" {
                    assert!(
                        (z - slice.layers[layer].z_top_mm).abs() < 1e-4,
                        "layer {layer} at {z}"
                    );
                    layer += 1;
                }
            }
            assert_eq!(layer, 3);
            assert!(z <= m.size_z + 1e-3);
            // Two stages: a slow peel and a slow approach around each lift.
            let peel = format!(
                "G1 Z{} F{};Z Lift (1)",
                num(s.bottom_peel_mm, 3),
                num(s.bottom_peel_speed * 60.0, 2)
            );
            let approach = ";Retract (2)";
            assert_eq!(script.contains(&peel), s.two_stage(), "{script}");
            assert_eq!(script.contains(approach), s.two_stage());
        }
    }

    #[test]
    fn packed_rgb_layers_hold_three_pixels_each() {
        let (slice, images) = sample_slice();
        let m = machine("nova3d-bene4-mono", 64);
        assert_eq!(Flavor::for_machine(m), Flavor::NovaMakerRgb);
        // 64 is not a multiple of 3.
        assert!(encode_cws(&slice, m, &PrintSettings::default(), Flavor::NovaMakerRgb).is_err());
        let mut sliced = slice.clone();
        sliced.width = 63;
        let img: Vec<u8> = images[0]
            .chunks(64)
            .flat_map(|row| row[..63].to_vec())
            .collect();
        sliced.layers[0].rle = crate::ctb::tests::pw0(&img);
        sliced.layers.truncate(1);
        let bytes = encode_cws(
            &sliced,
            machine("nova3d-bene4-mono", 63),
            &PrintSettings::default(),
            Flavor::NovaMakerRgb,
        )
        .unwrap();
        let mut zip = zip::ZipArchive::new(io::Cursor::new(bytes)).unwrap();
        let (info, px) = decode(&read(&mut zip, "Amber0.png"));
        assert_eq!(info.width, 21);
        for (packed, row) in px.chunks(63).zip(img.chunks(63)) {
            for (p, r) in packed.chunks(3).zip(row.chunks(3)) {
                assert_eq!([p[2], p[1], p[0]], [r[0], r[1], r[2]]);
            }
        }
    }

    #[test]
    fn creation_workshop_zip_lists_its_layers() {
        let (slice, _) = sample_slice();
        let m = machine("wanhao-d7", 64);
        assert_eq!(Flavor::for_machine(m), Flavor::CreationWorkshop);
        let bytes = encode_cws(
            &slice,
            m,
            &PrintSettings::default(),
            Flavor::CreationWorkshop,
        )
        .unwrap();
        let mut zip = zip::ZipArchive::new(io::Cursor::new(bytes)).unwrap();
        let manifest = String::from_utf8(read(&mut zip, "manifest.xml")).unwrap();
        assert_eq!(manifest.matches("<Slice>").count(), 3);
        assert!(manifest.contains("<name>Amber2.png</name>"));
        let config = String::from_utf8(read(&mut zip, "Amber.slicing")).unwrap();
        assert!(config.contains("<XResolution>64</XResolution>"));
        assert!(config.contains("&lt;Slice&gt;"));
        let (info, _) = decode(&read(&mut zip, "Amber1.png"));
        assert_eq!(info.color_type, png::ColorType::Rgba);
    }
}
