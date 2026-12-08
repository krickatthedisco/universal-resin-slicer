//! Prusa `.sl1` archives, laid out as PrusaSlicer writes them: `config.ini`
//! and `prusaslicer.ini`, two thumbnails, then one PNG per layer named
//! after the job (`benchy00000.png`, ...). The SL1 and SL1S read it as is;
//! UVtools and most converters read it too.

use crate::archive::{self, PngKind, num, one_line};
use crate::printer::{Machine, PrintSettings};
use crate::slice::Slice;
use std::io::{self, BufWriter, Seek, Write};
use std::path::Path;
use zip::ZipWriter;

const THUMBNAILS: [(u32, u32); 2] = [(400, 400), (800, 480)];

/// Layers lit over more of the screen than this tilt slowly on an SL1.
const AREA_FILL: f64 = 0.5;

pub fn write_sl1(
    path: &Path,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
) -> io::Result<()> {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("print");
    let file = std::fs::File::create(path)?;
    let mut out = BufWriter::with_capacity(1 << 20, file);
    encode_into(&mut out, slice, machine, settings, stem)?;
    out.flush()
}

pub fn encode_sl1(
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    stem: &str,
) -> io::Result<Vec<u8>> {
    let mut out = io::Cursor::new(Vec::new());
    encode_into(&mut out, slice, machine, settings, stem)?;
    Ok(out.into_inner())
}

/// The printer finds layers by this prefix, so keep it plain.
pub fn job_dir(stem: &str) -> String {
    let job: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(40)
        .collect();
    if job.is_empty() { "print".into() } else { job }
}

fn encode_into<W: Write + Seek>(
    w: &mut W,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    stem: &str,
) -> io::Result<()> {
    if slice.layers.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "nothing to export",
        ));
    }
    let job = job_dir(stem);
    let mut zip = ZipWriter::new(w);
    archive::write_text(
        &mut zip,
        "config.ini",
        config_ini(slice, machine, settings, &job).as_bytes(),
    )?;
    archive::write_text(
        &mut zip,
        "prusaslicer.ini",
        prusaslicer_ini(machine, settings).as_bytes(),
    )?;
    for (tw, th) in THUMBNAILS {
        zip.start_file(
            format!("thumbnail/thumbnail{tw}x{th}.png"),
            archive::png_entry(),
        )?;
        zip.write_all(&archive::preview_png(slice, tw, th)?)?;
    }
    archive::write_layers(&mut zip, slice, PngKind::Gray, |i| {
        format!("{job}{i:05}.png")
    })?;
    zip.finish()?;
    Ok(())
}

/// `SL1S` for the SL1S, else `SL1`: the printer checks this before it prints.
fn printer_model(machine: Machine) -> &'static str {
    if machine.id.contains("sl1s") {
        "SL1S"
    } else {
        "SL1"
    }
}

fn config_ini(slice: &Slice, machine: Machine, settings: &PrintSettings, job: &str) -> String {
    let s = settings.sanitized().one_stage();
    let screen = machine.res_x as f64 * machine.res_y as f64;
    let slow = slice
        .layers
        .iter()
        .filter(|layer| screen > 0.0 && layer.coverage / screen > AREA_FILL)
        .count();
    let fast = slice.layers.len() - slow;
    let model = printer_model(machine);
    let lines = [
        ("action", "print".to_string()),
        ("jobDir", job.to_string()),
        ("expTime", num(s.exposure_s, 3)),
        ("expTimeFirst", num(s.bottom_exposure_s, 3)),
        ("expUserProfile", "0".into()),
        ("fileCreationTimestamp", timestamp()),
        ("hollow", "0".into()),
        ("layerHeight", num(s.layer_mm, 4)),
        ("materialName", one_line(&s.resin)),
        ("numFade", s.transition_layers.to_string()),
        ("numFast", fast.to_string()),
        ("numSlow", slow.to_string()),
        ("printProfile", format!("{} Amber", num(s.layer_mm, 3))),
        ("printTime", num(slice.seconds as f32, 1)),
        ("printerModel", model.into()),
        ("printerProfile", one_line(machine.name)),
        ("printerVariant", "default".into()),
        ("prusaSlicerVersion", format!("Amber-{}", crate::VERSION)),
        ("usedMaterial", num(slice.cured_ml, 3)),
    ];
    let mut out = String::new();
    for (key, value) in lines {
        out.push_str(&format!("{key} = {value}\n"));
    }
    out
}

fn prusaslicer_ini(machine: Machine, settings: &PrintSettings) -> String {
    let s = settings.sanitized().one_stage();
    let portrait = machine.res_y > machine.res_x;
    let lines = [
        ("printer_technology", "SLA".to_string()),
        ("printer_model", printer_model(machine).into()),
        ("printer_variant", "default".into()),
        ("printer_settings_id", one_line(machine.name)),
        ("printer_vendor", one_line(machine.vendor)),
        ("display_width", num(machine.size_x, 3)),
        ("display_height", num(machine.size_y, 3)),
        ("display_pixels_x", machine.res_x.to_string()),
        ("display_pixels_y", machine.res_y.to_string()),
        (
            "display_orientation",
            if portrait { "portrait" } else { "landscape" }.into(),
        ),
        ("display_mirror_x", u8::from(machine.mirror_x).to_string()),
        ("display_mirror_y", u8::from(machine.mirror_y).to_string()),
        ("max_print_height", num(machine.size_z, 3)),
        ("area_fill", num((AREA_FILL * 100.0) as f32, 1)),
        ("layer_height", num(s.layer_mm, 4)),
        ("exposure_time", num(s.exposure_s, 3)),
        ("initial_exposure_time", num(s.bottom_exposure_s, 3)),
        ("faded_layers", s.transition_layers.to_string()),
        ("material_print_speed", "fast".into()),
        ("sla_material_settings_id", one_line(&s.resin)),
        (
            "sla_print_settings_id",
            format!("{} Amber", num(s.layer_mm, 3)),
        ),
        ("material_density", num(s.density_g_ml, 3)),
    ];
    let mut out = String::new();
    for (key, value) in lines {
        out.push_str(&format!("{key} = {value}\n"));
    }
    out
}

/// `2026-12-05 at 04:07:36 UTC`, as PrusaSlicer stamps it.
fn timestamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (y, m, d) = crate::goo::civil_from_days((secs / 86_400) as i64);
    let t = secs % 86_400;
    format!(
        "{y}-{m:02}-{d:02} at {:02}:{:02}:{:02} UTC",
        t / 3600,
        t / 60 % 60,
        t % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctb::tests::sample_slice;
    use std::io::Read;

    fn machine() -> Machine {
        let mut m = Machine::from_profile(crate::catalog::find("prusa-sl1s-speed").unwrap());
        m.res_x = 64;
        m.res_y = 40;
        m
    }

    #[test]
    fn sl1_archive_names_layers_after_the_job() {
        let (slice, images) = sample_slice();
        let bytes = encode_sl1(&slice, machine(), &PrintSettings::default(), "My Boat").unwrap();
        let mut zip = zip::ZipArchive::new(io::Cursor::new(bytes)).unwrap();
        let mut ini = String::new();
        zip.by_name("config.ini")
            .unwrap()
            .read_to_string(&mut ini)
            .unwrap();
        assert!(ini.contains("jobDir = My_Boat\n"));
        assert!(ini.contains("printerModel = SL1S\n"));
        assert!(ini.contains("numFast = 3\n"));
        assert!(zip.by_name("prusaslicer.ini").is_ok());
        assert!(zip.by_name("thumbnail/thumbnail800x480.png").is_ok());
        for (i, img) in images.iter().enumerate() {
            let mut png = Vec::new();
            zip.by_name(&format!("My_Boat{i:05}.png"))
                .unwrap()
                .read_to_end(&mut png)
                .unwrap();
            let decoder = png::Decoder::new(io::Cursor::new(png));
            let mut reader = decoder.read_info().unwrap();
            let mut buf = vec![0; reader.output_buffer_size().unwrap()];
            reader.next_frame(&mut buf).unwrap();
            assert_eq!(&buf, img);
        }
    }

    #[test]
    fn job_names_stay_plain() {
        assert_eq!(job_dir("benchy"), "benchy");
        assert_eq!(job_dir("a b/c"), "a_b_c");
        assert_eq!(job_dir(""), "print");
    }
}
