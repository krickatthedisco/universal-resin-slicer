//! NanoDLP plate archives (`.nanodlp`), for printers running NanoDLP such
//! as the Concepts3D Athena 8K and 12K.
//!
//! The zip holds `meta.json`, `slicer.json`, `plate.json`, `profile.json`,
//! `info.json` (per-layer areas and bounds), a `3d.png` preview and the
//! layers as `1.png`, `2.png`, ... The Athena's monochrome panels are driven
//! as color ones, so three printer pixels share one PNG pixel, red first,
//! and NanoDLP's display controller unpacks them.
//!
//! Field names follow NanoDLP's own JSON, as documented by UVtools. Lengths
//! are millimetres except layer thickness, which NanoDLP keeps in microns.

use crate::archive::{self, PngKind};
use crate::printer::{Machine, PrintSettings};
use crate::slice::{Slice, rle_bounds, rle_parts};
use rayon::prelude::*;
use serde_json::{Map, Value, json};
use std::io::{self, BufWriter, Seek, Write};
use std::path::Path;
use zip::ZipWriter;

const PREVIEW: (u32, u32) = (607, 487);

/// Klipper macros an Athena runs around each layer: move to the layer,
/// cure, then peel with separation detection. NanoDLP fills in the
/// `[[...]]` values.
const SHIELD_BEFORE_LAYER: &str = "G90\r\nSET_PROGRESS_BAR CL=[[LayerNumber]] TL=[[TotalNumberOfLayers]]\r\nMOVE_PLATE Z=[[LayerPosition]] F=600\r\n[[MoveWait 2]]\r\n[[PositionSet [[LayerPosition]]]]\r\n[JS]\r\nif([[_FssEnableDynamicwait]] == 0)output=\"[[DynamicWaitStart]]\";\r\n[/JS]\r\nfss_idle";
const SHIELD_AFTER_LAYER: &str = "[JS]if ([[LayerNumber]]==1||[[LayerNumber]]%3==0) output=\"TRIGGER\";[/JS]\r\n[JS]if ([[LayerNumber]]==1||[[LayerNumber]]%5==0) output=\"M105\";[/JS]\r\n[[MoveCounterSet 0]]\r\nUVLED_ON PWM=[[_UvPwmValue]]\r\nDWELL P={[[CureTime]]*1000}\r\n[[MoveWait 1]]\r\nUVLED_OFF \r\n[[GPIOHigh 10]]\r\n\r\n[JS]\r\nvar nano = nanodlpContext();\r\nvar resinlevel = nano[\"Status\"][\"ResinLevelMm\"];\r\nif( [[_FssEnablePeeldetection]]==0 && [[CurrentPosition]] > resinlevel) output=\"[[SeparationDetectionStart]]\";\r\n[/JS]\r\n\r\n[[MoveCounterSet 0]]\r\nG91\r\nMOVE_PLATE_FSS Z=[[ZLiftDistance]] F={120-([[LayerNumber]]<5)*70}\r\n[[PositionChange [[ZLiftDistance]]]]\r\n[[MoveWait 1]]\r\n[[SeparationDetectionStop]]\r\n[JS]if ([[LayerNumber]]==1||[[LayerNumber]]%100==0) output=\"G4 P2000\";[/JS]\r\n[JS]if ([[LayerNumber]]==1||[[LayerNumber]]%100==0) output=\"[[PressureWrite 1]]\";[/JS]";

pub fn write_nanodlp(
    path: &Path,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
) -> io::Result<()> {
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("plate")
        .to_string();
    let file = std::fs::File::create(path)?;
    let mut out = BufWriter::with_capacity(1 << 20, file);
    encode_into(&mut out, slice, machine, settings, &name)?;
    out.flush()
}

pub fn encode_nanodlp(
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    name: &str,
) -> io::Result<Vec<u8>> {
    let mut out = io::Cursor::new(Vec::new());
    encode_into(&mut out, slice, machine, settings, name)?;
    Ok(out.into_inner())
}

fn obj(fields: Vec<(&str, Value)>) -> Value {
    Value::Object(
        fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect::<Map<_, _>>(),
    )
}

fn round(v: f64, places: i32) -> f64 {
    let f = 10f64.powi(places);
    (v * f).round() / f
}

fn json_bytes(value: &Value) -> io::Result<Vec<u8>> {
    serde_json::to_vec_pretty(value).map_err(io::Error::other)
}

/// The plate's `[min, max]` corners in millimetres, centred on the screen.
fn boundary(slice: &Slice, machine: Machine) -> Value {
    let mut bounds: Option<[u32; 4]> = None;
    for layer in &slice.layers {
        if let Some([x0, y0, x1, y1]) = rle_bounds(&layer.rle, slice.width) {
            bounds = Some(match bounds {
                Some([a, b, c, d]) => [a.min(x0), b.min(y0), c.max(x1), d.max(y1)],
                None => [x0, y0, x1, y1],
            });
        }
    }
    let (px, py) = (machine.pixel_mm() as f64, machine.pixel_mm_y() as f64);
    let (hw, hh) = (
        slice.width as f64 * px / 2.0,
        slice.height as f64 * py / 2.0,
    );
    let [x0, y0, x1, y1] = bounds
        .map(|[x0, y0, x1, y1]| {
            [
                x0 as f64 * px - hw,
                y0 as f64 * py - hh,
                (x1 + 1) as f64 * px - hw,
                (y1 + 1) as f64 * py - hh,
            ]
        })
        .unwrap_or([0.0; 4]);
    let top = slice.layers.last().map(|l| l.z_top_mm).unwrap_or(0.0) as f64;
    obj(vec![
        ("XMin", json!(round(x0, 4))),
        ("XMax", json!(round(x1, 4))),
        ("YMin", json!(round(y0, 4))),
        ("YMax", json!(round(y1, 4))),
        ("ZMin", json!(0.0)),
        ("ZMax", json!(round(top, 4))),
    ])
}

fn multi_cure() -> Value {
    obj(vec![
        ("StartX", json!(0.0)),
        ("StartY", json!(0.0)),
        ("Width", json!(0.0)),
        ("Height", json!(0.0)),
        ("X", Value::Null),
        ("Y", Value::Null),
        ("MultiCureGap", json!(0.0)),
        ("Count", json!(0)),
    ])
}

fn color(r: u8, g: u8, b: u8) -> Value {
    obj(vec![
        ("R", json!(r)),
        ("G", json!(g)),
        ("B", json!(b)),
        ("A", json!(255)),
    ])
}

/// Settings NanoDLP keeps in both the slicer record and the profile.
fn shared_fields(aa: u8) -> Vec<(&'static str, Value)> {
    vec![
        ("AdaptSlicing", json!(0)),
        ("AdaptSlicingMin", json!(0.0)),
        ("AdaptSlicingMax", json!(0.0)),
        ("SupportOffset", json!(0.0)),
        ("Offset", json!(0.0)),
        ("FillColor", json!("#ffffff")),
        ("BlankColor", json!("#000000")),
        ("DimAmount", json!(0.0)),
        ("DimWall", json!(0)),
        ("DimSkip", json!(0)),
        ("PixelDiming", json!(0)),
        ("HatchingType", json!(0)),
        ("ElephantMidExposure", json!(1)),
        ("ElephantType", json!(0)),
        ("ElephantAmount", json!(0.0)),
        ("ElephantWall", json!(0)),
        ("ElephantLayers", json!(0)),
        ("HatchingWall", json!(20)),
        ("HatchingGap", json!(20)),
        ("HatchingOuterWall", json!(20)),
        ("HatchingTopCap", json!(10)),
        ("HatchingBottomCap", json!(10)),
        ("MultiCureGap", json!(0.0)),
        ("AntiAlias", json!(aa)),
        ("AntiAlias3D", json!(0)),
        ("AntiAlias3DDistance", json!(0.0)),
        ("AntiAlias3DMin", json!(0)),
        ("AntiAliasThreshold", json!(0.0)),
        ("ImageRotate", json!(0)),
        ("IgnoreMask", json!(1)),
        ("XYRes", json!(0.0)),
    ]
}

fn os_tags() -> (String, &'static str) {
    let os = match std::env::consts::OS {
        "windows" => "win",
        "macos" => "osx",
        other => other,
    };
    let (rid, arch) = match std::env::consts::ARCH {
        "x86_64" => ("x64", "X64"),
        "aarch64" => ("arm64", "Arm64"),
        "x86" => ("x86", "X86"),
        other => (other, other),
    };
    (format!("{os}-{rid}"), arch)
}

fn encode_into<W: Write + Seek>(
    w: &mut W,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    name: &str,
) -> io::Result<()> {
    let n = slice.layers.len();
    if n == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "nothing to export",
        ));
    }
    if !slice.width.is_multiple_of(3) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "NanoDLP packs three pixels into one, so the width must be a multiple of 3, not {}",
                slice.width
            ),
        ));
    }
    let s = settings.sanitized().one_stage();
    let aa = s.anti_alias.clamp(1, 16);
    let microns = (s.layer_mm as f64 * 1000.0 * 100.0).round() / 100.0;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (px, py) = (machine.pixel_mm() as f64, machine.pixel_mm_y() as f64);
    let mirror = u8::from(machine.mirror_x || machine.mirror_y);
    let boundary = boundary(slice, machine);
    let before_cure = round((s.light_off_s + s.rest_before_s) as f64, 2);
    let after_lift = round(s.rest_after_lift_s as f64, 2);

    let (rid, arch) = os_tags();
    let meta = obj(vec![
        ("FormatVersion", json!(2)),
        ("Distro", json!("generic")),
        ("Program", json!("Amber")),
        ("Version", json!(crate::VERSION)),
        ("OS", json!(rid)),
        ("Arch", json!(arch)),
        ("Profile", json!(false)),
    ]);

    let mut slicer = vec![
        ("Type", json!("stl")),
        ("URL", json!("")),
        ("PWidth", json!(machine.res_x)),
        ("PHeight", json!(machine.res_y)),
        ("ScaleFactor", json!(0.0)),
        ("StartLayer", json!(0)),
        ("SupportDepth", json!(microns)),
        ("SupportLayerNumber", json!(s.bottom_layers)),
        ("Thickness", json!(microns)),
        ("XOffset", json!(machine.res_x as f64 / 2.0)),
        ("YOffset", json!(machine.res_y as f64 / 2.0)),
        ("ZOffset", json!(0.0)),
        ("XPixelSize", json!(round(px, 4))),
        ("YPixelSize", json!(round(py, 4))),
        ("Mask", Value::Null),
        ("SliceFromZero", json!(false)),
        ("DisableValidator", json!(false)),
        ("AutoCenter", json!(0)),
        ("PreviewGenerate", json!(false)),
        ("Running", json!(false)),
        ("Debug", json!(false)),
        ("IsFaulty", json!(false)),
        ("Corrupted", json!(false)),
        ("MultiMaterial", json!(false)),
        ("AdaptExport", json!("")),
        ("PreviewColor", json!("")),
        ("FaultyLayers", json!([])),
        ("OverhangLayers", json!([])),
        ("LayerStatus", json!([])),
        ("Boundary", boundary.clone()),
        ("MC", multi_cure()),
        ("MultiThickness", json!("")),
        ("ExportPath", json!("")),
        ("NetworkSave", json!("")),
        ("File", json!("/plate.stl")),
        ("FileSize", json!(0)),
    ];
    slicer.extend(shared_fields(aa));
    slicer.extend([
        ("XRes", json!(0.0)),
        ("YRes", json!(0.0)),
        ("ZResPerc", json!(0.0)),
        ("PreviewWidth", json!(PREVIEW.0)),
        ("PreviewHeight", json!(PREVIEW.1)),
        ("BarrelFactor", json!(0.0)),
        ("BarrelX", json!(0.0)),
        ("BarrelY", json!(0.0)),
        ("ImageMirror", json!(mirror)),
        ("DisplayController", json!(1)),
        ("LightOutputFormula", json!("")),
        ("PlateID", json!(0)),
        ("LayerID", json!(0)),
        ("LayerCount", json!(n)),
        ("UUID", json!("")),
        ("DynamicThickness", json!([])),
        ("FillColorRGB", color(255, 255, 255)),
        ("BlankColorRGB", color(0, 0, 0)),
        ("ExportType", json!(1)),
        ("OutputPath", json!("")),
        ("Suffix", json!("")),
        ("SkipEmpty", json!(0)),
    ]);

    let mut plate = vec![
        ("PlateID", json!(0)),
        ("ProfileID", json!(0)),
        ("Profile", Value::Null),
        ("CreatedDate", json!(0)),
        ("StopLayers", json!("")),
        ("Path", json!(name)),
        ("LowQualityLayerNumber", json!(0)),
        ("AutoCenter", json!(0)),
        ("Updated", json!(now)),
        ("LastPrint", json!(0)),
        ("PrintTime", json!(slice.seconds)),
        ("PrintEst", json!(slice.seconds)),
        ("ImageRotate", json!(0)),
        ("MaskEffect", json!(0.0)),
        ("XRes", json!(0.0)),
        ("YRes", json!(0.0)),
        ("ZRes", json!(0.0)),
        ("MultiCure", json!("")),
        ("MultiThickness", json!("")),
        ("CureTimes", json!([])),
        ("DynamicThickness", json!([])),
        ("Offset", json!(0.0)),
        ("OverHangs", json!([])),
        ("Risky", json!(false)),
        ("IsFaulty", json!(false)),
        ("Repaired", json!(false)),
        ("FaultyLayers", json!([])),
        ("Corrupted", json!(false)),
        ("TotalSolidArea", json!(round(slice.cured_ml as f64, 3))),
        ("BlackoutData", Value::Null),
        ("LayersCount", json!(n)),
        ("Feedback", json!(false)),
        ("ReSliceNeeded", json!(false)),
        ("MultiMaterial", json!(false)),
        ("PrintID", json!(0)),
        ("MC", multi_cure()),
    ];
    if let Value::Object(b) = &boundary {
        for key in ["XMin", "XMax", "YMin", "YMax", "ZMin", "ZMax"] {
            plate.push((key, b[key].clone()));
        }
    }

    let mut custom: Map<String, Value> = [
        ("CdThreshold", "2000"),
        ("DwFlowEndSlope", "10"),
        ("FssEnableCrashdetection", "0"),
        ("FssEnableDynamicwait", "0"),
        ("FssEnablePeeldetection", "0"),
        ("FssEnableResinleveldetection", "0"),
        ("PdPeelEndSlope", "0"),
        ("PdPeelStartSlope", "0"),
        ("ResinPreheatTemperature", "25"),
        ("RlThreshold", "-5"),
        ("UvPwmValue", "1.0"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), json!(v)))
    .collect();
    // The light's power as a share of full.
    if s.light_pwm_pct < 100 {
        custom.insert(
            "UvPwmValue".into(),
            json!(format!(
                "{:.2}",
                s.light_pwm_pct.clamp(20, 100) as f32 / 100.0
            )),
        );
    }
    let mut profile = vec![
        ("ResinID", json!(0)),
        ("ProfileID", json!(0)),
        ("Title", json!(machine.name)),
        ("Desc", json!(format!("{} on {}", s.resin, machine.name))),
        ("Color", json!("")),
        ("ResinPrice", json!(round(s.price_per_liter as f64, 2))),
        ("OptimumTemperature", json!(0.0)),
        ("Depth", json!(microns)),
        ("SupportTopWait", json!(after_lift)),
        (
            "SupportWaitHeight",
            json!(round(s.bottom_lift_mm as f64, 2)),
        ),
        ("SupportDepth", json!(microns)),
        ("SupportWaitBeforePrint", json!(before_cure)),
        ("SupportWaitAfterPrint", json!(0.0)),
        ("TransitionalLayer", json!(s.transition_layers)),
        ("Updated", json!(now)),
        ("CustomValues", Value::Object(custom)),
        ("Type", json!(0)),
        ("ZStepWait", json!(5000)),
        ("TopWait", json!(after_lift)),
        ("WaitHeight", json!(round(s.lift_mm as f64, 2))),
        ("CureTime", json!(round(s.exposure_s as f64, 2))),
        ("WaitBeforePrint", json!(before_cure)),
        ("WaitAfterPrint", json!(0.0)),
        (
            "SupportCureTime",
            json!(round(s.bottom_exposure_s as f64, 2)),
        ),
        ("SupportLayerNumber", json!(s.bottom_layers)),
    ];
    profile.extend(shared_fields(aa));
    profile.extend([
        ("YRes", json!(0.0)),
        ("ZResPerc", json!(0.0)),
        ("DynamicCureTime", json!("")),
        ("DynamicSpeed", json!("")),
        ("ShieldBeforeLayer", json!(SHIELD_BEFORE_LAYER)),
        ("ShieldAfterLayer", json!(SHIELD_AFTER_LAYER)),
        ("ShieldDuringCure", json!("")),
        ("ShieldStart", json!("")),
        ("ShieldResume", json!("")),
        ("ShieldFinish", json!("")),
        ("LaserCode", json!("")),
        ("ShutterOpenGcode", json!("")),
        ("ShutterCloseGcode", json!("")),
        ("SeparationDetection", json!("")),
        ("ResinLevelDetection", json!("")),
        ("CrashDetection", json!("")),
        ("DynamicWait", json!("")),
        ("SlowSectionHeight", json!(7.0)),
        ("SlowSectionStepWait", json!(40)),
        ("JumpPerLayer", json!(0)),
        ("DynamicWaitAfterLift", json!("")),
        ("DynamicLift", json!("")),
        ("JumpHeight", json!(0.0)),
        ("LowQualityCureTime", json!(0.0)),
        ("LowQualitySkipPerLayer", json!(0.0)),
        ("XYResPerc", json!(0.0)),
    ]);

    // Per-layer areas (mm²) and pixel bounds.
    let px_area = px * py;
    let info: Vec<Value> = slice
        .layers
        .par_iter()
        .map(|layer| {
            let parts = rle_parts(&layer.rle, slice.width);
            let [x0, y0, x1, y1] = rle_bounds(&layer.rle, slice.width)
                .map(|[x0, y0, x1, y1]| [x0, y0, x1 + 1, y1 + 1])
                .unwrap_or([0; 4]);
            obj(vec![
                ("TotalSolidArea", json!(round(parts.lit_px * px_area, 4))),
                ("LargestArea", json!(round(parts.largest_px * px_area, 4))),
                ("SmallestArea", json!(round(parts.smallest_px * px_area, 4))),
                ("MinX", json!(x0)),
                ("MinY", json!(y0)),
                ("MaxX", json!(x1)),
                ("MaxY", json!(y1)),
                ("AreaCount", json!(parts.count)),
            ])
        })
        .collect();

    let mut zip = ZipWriter::new(w);
    archive::write_text(&mut zip, "meta.json", &json_bytes(&meta)?)?;
    archive::write_text(&mut zip, "slicer.json", &json_bytes(&obj(slicer))?)?;
    archive::write_text(&mut zip, "plate.json", &json_bytes(&obj(plate))?)?;
    archive::write_text(&mut zip, "profile.json", &json_bytes(&obj(profile))?)?;
    archive::write_text(&mut zip, "info.json", &json_bytes(&Value::Array(info))?)?;
    zip.start_file("3d.png", archive::png_entry())?;
    zip.write_all(&archive::preview_png(slice, PREVIEW.0, PREVIEW.1)?)?;
    archive::write_layers(&mut zip, slice, PngKind::PackedRgb, |i| {
        format!("{}.png", i + 1)
    })?;
    zip.finish()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctb::tests::{pw0, sample_slice};
    use std::io::Read;

    #[test]
    fn plate_holds_manifests_and_packed_layers() {
        let (mut slice, images) = sample_slice();
        // 63 columns: a multiple of three.
        slice.width = 63;
        let cropped: Vec<Vec<u8>> = images
            .iter()
            .map(|img| img.chunks(64).flat_map(|row| row[..63].to_vec()).collect())
            .collect();
        for (layer, img) in slice.layers.iter_mut().zip(&cropped) {
            layer.rle = pw0(img);
        }
        let mut m = Machine::from_profile(crate::catalog::find("concepts3d-athena-8k").unwrap());
        m.res_x = 63;
        m.res_y = 40;
        let bytes = encode_nanodlp(&slice, m, &PrintSettings::default(), "benchy").unwrap();
        let mut zip = zip::ZipArchive::new(io::Cursor::new(bytes)).unwrap();
        let mut read = |name: &str| {
            let mut v = Vec::new();
            zip.by_name(name).unwrap().read_to_end(&mut v).unwrap();
            v
        };
        let slicer: Value = serde_json::from_slice(&read("slicer.json")).unwrap();
        assert_eq!(slicer["PWidth"], 63);
        assert_eq!(slicer["LayerCount"], 3);
        assert_eq!(slicer["DisplayController"], 1);
        assert_eq!(slicer["Thickness"], 50.0);
        let plate: Value = serde_json::from_slice(&read("plate.json")).unwrap();
        assert_eq!(plate["Path"], "benchy");
        assert_eq!(plate["LayersCount"], 3);
        let profile: Value = serde_json::from_slice(&read("profile.json")).unwrap();
        assert!(
            profile["ShieldAfterLayer"]
                .as_str()
                .unwrap()
                .contains("UVLED_ON")
        );
        assert_eq!(profile["CustomValues"]["UvPwmValue"], "1.0");
        let info: Value = serde_json::from_slice(&read("info.json")).unwrap();
        assert_eq!(info.as_array().unwrap().len(), 3);
        assert_eq!(info[0]["AreaCount"], 1);
        assert_eq!(info[0]["MinX"], 10);
        assert_eq!(info[0]["MaxX"], 50);
        let meta: Value = serde_json::from_slice(&read("meta.json")).unwrap();
        assert_eq!(meta["FormatVersion"], 2);
        for (i, img) in cropped.iter().enumerate() {
            let png_bytes = read(&format!("{}.png", i + 1));
            let decoder = png::Decoder::new(io::Cursor::new(png_bytes));
            let mut reader = decoder.read_info().unwrap();
            let mut buf = vec![0; reader.output_buffer_size().unwrap()];
            let info = reader.next_frame(&mut buf).unwrap();
            assert_eq!((info.width, info.height), (21, 40));
            assert_eq!(
                &buf[..info.buffer_size()],
                &img[..],
                "red, green, blue in order"
            );
        }
        assert!(read("3d.png").starts_with(b"\x89PNG"));
    }
}
