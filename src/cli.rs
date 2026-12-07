//! Headless slicing, for scripts and for checking a file before opening the
//! window:
//!
//! `amber slice model.stl --printer elegoo-saturn-4-ultra --resin "Elegoo Standard Grey" --supports medium`
//!
//! `amber printers [words]` and `amber resins [words] [--printer id]` list
//! what the names can be.

use crate::catalog;
use crate::formats::{self, format_from_extension};
use crate::plate;
use crate::printer::{Machine, PrintFormat, PrintSettings};
use crate::resins;
use crate::scene::{Document, Selection};
use crate::slice::{Request, slice};
use crate::supports;
use anyhow::{Context, Result, bail};
use std::path::PathBuf;
use std::str::FromStr;

const HELP: &str = "\
amber slice <model.stl|obj|3mf|plate.amber>... [options]

  -o, --output FILE        where to write; the suffix picks the container
                           (default: the first model's name, in the file the
                           printer reads)
  --printer ID             a printer from `amber printers`
                           (default: the plate's printer, else anycubic-photon-m3-max)
  --resin NAME             a resin from `amber resins`, by id or name; fills
                           the times from the printer's published table
  --format NAME            the container, by suffix (ctb, goo, sl1, ...) or
                           ctb-encrypted, klipper-zip
  --layer MM               layer height
  --exposure S             normal exposure
  --bottom-exposure S      bottom exposure
  --bottom-layers N        how many bottom layers
  --lift MM                lift distance
  --lift-speed MM/S        lift speed
  --retract-speed MM/S     retract speed
  --light-off S            wait before each exposure
  --anti-alias N           1, 2, 4 or 8
  --supports PRESET        none, light, medium, heavy or hairpin
  --hollow MM              hollow each model with this wall
  --orient                 turn each model the way the window's auto-orient does
  --copies N               print N of each model
  --keep-place             keep the models where they are instead of laying them out

amber printers [words]                     list printer ids
amber resins [words] [--printer ID]        list resins; with a printer, mark
                                           the ones with published times on it";

pub fn help() -> &'static str {
    HELP
}

#[derive(Default)]
struct Options {
    inputs: Vec<PathBuf>,
    output: Option<PathBuf>,
    printer: Option<String>,
    resin: Option<String>,
    format: Option<PrintFormat>,
    layer: Option<f32>,
    exposure: Option<f32>,
    bottom_exposure: Option<f32>,
    bottom_layers: Option<u32>,
    lift: Option<f32>,
    lift_speed: Option<f32>,
    retract_speed: Option<f32>,
    light_off: Option<f32>,
    anti_alias: Option<u8>,
    supports: Option<usize>,
    hollow: Option<f32>,
    orient: bool,
    copies: u32,
    keep_place: bool,
}

fn number<T: FromStr>(flag: &str, value: &str) -> Result<T> {
    value
        .parse()
        .ok()
        .with_context(|| format!("{flag} expects a number, got {value}"))
}

/// `none` is no supports; the rest index the presets.
fn support_preset(name: &str) -> Result<Option<usize>> {
    if name.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    supports::PRESETS
        .iter()
        .position(|p| p.name.eq_ignore_ascii_case(name))
        .map(Some)
        .with_context(|| {
            let names: Vec<String> = supports::PRESETS
                .iter()
                .map(|p| p.name.to_ascii_lowercase())
                .collect();
            format!(
                "--supports expects none or {}, got {name}",
                names.join(", ")
            )
        })
}

/// A container by suffix, or by the names of the ones that share a suffix.
fn format_named(name: &str) -> Result<PrintFormat> {
    let lower = name.trim_start_matches('.').to_ascii_lowercase();
    match lower.as_str() {
        "ctb-encrypted" | "encrypted-ctb" | "ctb-e" => Ok(PrintFormat::CtbEncrypted),
        "klipper-zip" | "klipper" => Ok(PrintFormat::KlipperZip),
        "chitu-zip" | "chitubox-zip" => Ok(PrintFormat::ChituZip),
        other => format_from_extension(other).with_context(|| {
            format!(
                "--format does not know {name}. Try a suffix such as ctb, goo, sl1, pwma or zip."
            )
        }),
    }
}

impl Options {
    fn parse(args: &[String]) -> Result<Self> {
        let mut o = Options {
            copies: 1,
            ..Options::default()
        };
        let mut i = 0;
        while i < args.len() {
            let arg = args[i].as_str();
            let mut value = || -> Result<&str> {
                i += 1;
                args.get(i)
                    .map(String::as_str)
                    .with_context(|| format!("{arg} needs a value"))
            };
            match arg {
                "-o" | "--output" => o.output = Some(PathBuf::from(value()?)),
                "--printer" => o.printer = Some(value()?.to_string()),
                "--resin" => o.resin = Some(value()?.to_string()),
                "--format" => o.format = Some(format_named(value()?)?),
                "--layer" => o.layer = Some(number(arg, value()?)?),
                "--exposure" => o.exposure = Some(number(arg, value()?)?),
                "--bottom-exposure" => o.bottom_exposure = Some(number(arg, value()?)?),
                "--bottom-layers" => o.bottom_layers = Some(number(arg, value()?)?),
                "--lift" => o.lift = Some(number(arg, value()?)?),
                "--lift-speed" => o.lift_speed = Some(number(arg, value()?)?),
                "--retract-speed" => o.retract_speed = Some(number(arg, value()?)?),
                "--light-off" => o.light_off = Some(number(arg, value()?)?),
                "--anti-alias" | "--aa" => {
                    let aa: u8 = number(arg, value()?)?;
                    if ![1, 2, 4, 8].contains(&aa) {
                        bail!("--anti-alias expects 1, 2, 4 or 8, got {aa}");
                    }
                    o.anti_alias = Some(aa);
                }
                "--supports" => o.supports = support_preset(value()?)?,
                "--hollow" => o.hollow = Some(number(arg, value()?)?),
                "--orient" => o.orient = true,
                "--copies" => {
                    o.copies = number(arg, value()?)?;
                    if !(1..=100).contains(&o.copies) {
                        bail!("--copies expects 1 to 100, got {}", o.copies);
                    }
                }
                "--keep-place" => o.keep_place = true,
                flag if flag.starts_with('-') && flag.len() > 1 => bail!("unknown option {flag}"),
                path => o.inputs.push(PathBuf::from(path)),
            }
            i += 1;
        }
        Ok(o)
    }
}

pub fn run(args: &[String]) -> Result<()> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{HELP}");
        return Ok(());
    }
    let opts = Options::parse(args)?;
    if opts.inputs.is_empty() {
        bail!("name a model to slice.\n\n{HELP}");
    }
    let (plates, meshes): (Vec<&PathBuf>, Vec<&PathBuf>) = opts.inputs.iter().partition(|p| {
        p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("amber"))
    });
    if plates.len() > 1 {
        bail!("open one .amber plate at a time");
    }
    let mut doc = Document::new();
    let mut settings = PrintSettings::default();
    let mut printer_id = "anycubic-photon-m3-max".to_string();
    let mut flips = None;
    if let Some(path) = plates.first() {
        let data = plate::read_plate(path)
            .with_context(|| format!("could not read {}", path.display()))?;
        printer_id = data.machine_id.clone();
        flips = Some((data.rotate_180, data.mirror_x, data.mirror_y));
        settings = data.settings;
        doc.load_plate(data.objects, data.supports, data.drains);
    }
    if let Some(id) = &opts.printer {
        printer_id = id.clone();
        flips = None;
    }
    let profile = catalog::find(&printer_id).with_context(|| {
        format!("unknown printer {printer_id}. `amber printers` lists the ids.")
    })?;
    let mut machine = Machine::from_profile(profile);
    if let Some((rotate, mirror_x, mirror_y)) = flips {
        machine.rotate_180 = rotate;
        machine.mirror_x = mirror_x;
        machine.mirror_y = mirror_y;
    }
    if plates.is_empty() || opts.printer.is_some() {
        settings.follow_printer(profile);
    }
    if let Some(layer) = opts.layer {
        settings.layer_mm = layer;
    }
    let mut note = None;
    if let Some(name) = &opts.resin {
        let resin = resins::find_name(name)
            .or_else(|| {
                let lower = name.to_ascii_lowercase();
                let mut hits = resins::all_resins()
                    .filter(|r| resins::label(r).to_ascii_lowercase().contains(&lower));
                let first = hits.next();
                first.filter(|_| hits.next().is_none())
            })
            .with_context(|| {
                format!(
                    "no single resin matches {name}. `amber resins {name}` lists the candidates."
                )
            })?;
        note = Some(match settings.follow_resin(resin, machine.id) {
            Some(row) => format!(
                "{} on {}: {:.2} s, bottom {:.0} s × {} layers, {:.3} mm layers ({})",
                resins::label(resin),
                machine.name,
                row.exposure_s,
                row.bottom_exposure_s,
                row.bottom_layers,
                row.layer_mm,
                row.source
            ),
            None => format!(
                "No published times for {} on {}; the times stay as given. Run a RERF before a long print.",
                resins::label(resin),
                machine.name
            ),
        });
        // An explicit layer height wins over the table's nearest row.
        if let Some(layer) = opts.layer {
            settings.layer_mm = layer;
        }
    }
    let set = |value: Option<f32>, field: &mut f32| {
        if let Some(v) = value {
            *field = v;
        }
    };
    set(opts.exposure, &mut settings.exposure_s);
    set(opts.bottom_exposure, &mut settings.bottom_exposure_s);
    set(opts.lift, &mut settings.lift_mm);
    set(opts.lift, &mut settings.bottom_lift_mm);
    set(opts.lift_speed, &mut settings.lift_speed);
    set(opts.lift_speed, &mut settings.bottom_lift_speed);
    set(opts.retract_speed, &mut settings.retract_speed);
    set(opts.retract_speed, &mut settings.bottom_retract_speed);
    set(opts.light_off, &mut settings.light_off_s);
    if let Some(n) = opts.bottom_layers {
        settings.bottom_layers = n;
    }
    if let Some(aa) = opts.anti_alias {
        settings.anti_alias = aa;
    }

    let mut added = Vec::new();
    for path in &meshes {
        let id = doc
            .import(path)
            .with_context(|| format!("could not open {}", path.display()))?;
        doc.center_on_plate(id, machine.size_x, machine.size_y);
        added.push(id);
    }
    for &id in &added {
        if opts.orient {
            doc.auto_orient(id);
        }
        doc.drop_object(id);
        if let Some(wall) = opts.hollow.filter(|w| *w > 0.0)
            && let Some(obj) = doc.object_mut(id)
        {
            obj.hollow = true;
            obj.wall_mm = wall;
        }
    }
    let mut copies = Vec::new();
    if opts.copies > 1 {
        for &id in &added {
            let before: Vec<u64> = doc.objects.iter().map(|o| o.id).collect();
            doc.duplicate_copies(id, opts.copies - 1, 3.0, machine.size_x, machine.size_y)
                .map_err(|e| anyhow::anyhow!(e))?;
            copies.extend(
                doc.objects
                    .iter()
                    .map(|o| o.id)
                    .filter(|id| !before.contains(id)),
            );
        }
    }
    added.extend(copies);
    if !opts.keep_place && doc.objects.len() > 1 && !added.is_empty() {
        doc.auto_layout(machine.size_x, machine.size_y);
    }
    if let Some(preset) = opts.supports {
        for &id in &added {
            doc.selection = Selection::Object(id);
            doc.set_preset(preset);
            doc.add_auto_supports();
        }
    }
    if doc.objects.is_empty() {
        bail!("nothing to slice");
    }
    if doc.outside_plate(machine_plate(machine)) {
        eprintln!(
            "Some of the plate is outside {}'s build area and is cut off.",
            machine.name
        );
    }

    let format = opts.format.unwrap_or_else(|| machine.default_format());
    let output = opts.output.clone().unwrap_or_else(|| {
        let first = meshes.first().or(plates.first()).copied();
        let stem = first.cloned().unwrap_or_else(|| PathBuf::from("print"));
        stem.with_extension(machine.format_extension(format))
    });
    let format = match opts.format {
        Some(format) => format,
        None => formats::format_for_path(&output, machine.default_format()),
    };
    let solids = doc.solids();
    let drains = doc.drain_inputs();
    let sliced = slice(Request {
        solids: &solids,
        drains: &drains,
        machine,
        settings: &settings,
        cancel: None,
        progress: None,
    })
    .map_err(|e| anyhow::anyhow!(e))?;
    formats::save_print(&output, &sliced, machine, &settings, format)
        .with_context(|| format!("could not write {}", output.display()))?;
    if let Some(note) = note {
        println!("{note}");
    }
    let native_ext = machine.format_extension(format);
    if !machine.reads_format(format) {
        println!("{}", formats::describe(machine, format));
    } else if output
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| !ext.eq_ignore_ascii_case(native_ext))
    {
        println!(
            "{} reads .{native_ext}. The bytes are that format, under the name you passed.",
            machine.name
        );
    }
    for warning in &sliced.warnings {
        println!("{warning}");
    }
    println!(
        "wrote {}  {} layers  {:.2} ml  {} min  {} models  {} supports",
        output.display(),
        sliced.layers.len(),
        sliced.cured_ml,
        sliced.seconds / 60,
        doc.objects.len(),
        doc.supports.len()
    );
    let islands: usize = sliced.layers.iter().map(|l| l.islands.len()).sum();
    if islands > 0 {
        println!(
            "{islands} island regions start in mid-air. Pass --supports medium, or use Support islands in the window."
        );
    }
    Ok(())
}

fn machine_plate(machine: Machine) -> glam::Vec3 {
    glam::Vec3::new(machine.size_x, machine.size_y, machine.size_z)
}

/// Print one line of a list. False once stdout is gone, as when the list is
/// piped into `head`.
fn emit(line: &str) -> bool {
    use std::io::Write;
    writeln!(std::io::stdout().lock(), "{line}").is_ok()
}

fn matches(words: &[String], text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    words.iter().all(|w| text.contains(&w.to_ascii_lowercase()))
}

/// `amber printers [words]`
pub fn list_printers(args: &[String]) -> Result<()> {
    let mut shown = 0;
    for p in catalog::PRINTERS {
        let machine = Machine::from_profile(p);
        let line = format!(
            "{:<40} {} {}  {}×{}  {:.0}×{:.0}×{:.0} mm  .{}",
            p.id,
            p.vendor,
            p.name
                .strip_prefix(p.vendor)
                .map(str::trim)
                .unwrap_or(p.name),
            p.res_x,
            p.res_y,
            p.size_x,
            p.size_y,
            p.size_z,
            machine.format_extension(machine.default_format())
        );
        if matches(args, &line) {
            if !emit(&line) {
                return Ok(());
            }
            shown += 1;
        }
    }
    if shown == 0 {
        bail!("no printer matches {}", args.join(" "));
    }
    Ok(())
}

/// `amber resins [words] [--printer id]`
pub fn list_resins(args: &[String]) -> Result<()> {
    let mut words = Vec::new();
    let mut printer = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--printer" {
            i += 1;
            let id = args.get(i).context("--printer needs a value")?;
            let p = catalog::find(id).with_context(|| {
                format!("unknown printer {id}. `amber printers` lists the ids.")
            })?;
            printer = Some(p.id);
        } else {
            words.push(args[i].clone());
        }
        i += 1;
    }
    let mut shown = 0;
    for resin in resins::all_resins() {
        let label = resins::label(resin);
        let mut line = format!("{:<52} {label}", resin.id);
        if let Some(machine_id) = printer {
            let heights = resins::layer_heights(resin.id, machine_id);
            if !heights.is_empty() {
                let list: Vec<String> = heights.iter().map(|h| format!("{h:.3}")).collect();
                line = format!("{line}  [times at {} mm]", list.join(", "));
            } else if words.is_empty() {
                continue;
            }
        }
        if matches(&words, &line) {
            if !emit(&line) {
                return Ok(());
            }
            shown += 1;
        }
    }
    if shown == 0 {
        match (printer, words.is_empty()) {
            (Some(id), true) => bail!(
                "no resin has published times on {id} yet. `amber resins` lists every bottle; times stay as you set them."
            ),
            _ => bail!("no resin matches {}", words.join(" ")),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn options_read_every_flag() {
        let o = Options::parse(&args(&[
            "a.stl",
            "b.obj",
            "-o",
            "out.ctb",
            "--printer",
            "elegoo-saturn-4-ultra",
            "--resin",
            "Elegoo Standard Grey",
            "--format",
            "ctb-encrypted",
            "--layer",
            "0.03",
            "--exposure",
            "2.2",
            "--bottom-exposure",
            "25",
            "--bottom-layers",
            "5",
            "--lift",
            "6",
            "--lift-speed",
            "1.5",
            "--retract-speed",
            "3",
            "--light-off",
            "0.5",
            "--aa",
            "8",
            "--supports",
            "Heavy",
            "--hollow",
            "2",
            "--orient",
            "--copies",
            "3",
            "--keep-place",
        ]))
        .unwrap();
        assert_eq!(o.inputs.len(), 2);
        assert_eq!(o.format, Some(PrintFormat::CtbEncrypted));
        assert_eq!(o.supports, Some(2));
        assert_eq!(o.anti_alias, Some(8));
        assert_eq!(o.bottom_layers, Some(5));
        assert_eq!(o.copies, 3);
        assert!(o.orient && o.keep_place);
        assert_eq!(o.layer, Some(0.03));
        assert!(Options::parse(&args(&["--aa", "3"])).is_err());
        assert!(Options::parse(&args(&["--supports", "huge"])).is_err());
        assert!(Options::parse(&args(&["--exposure", "fast"])).is_err());
        assert!(Options::parse(&args(&["--layer"])).is_err());
        assert!(Options::parse(&args(&["--nope"])).is_err());
        assert_eq!(
            Options::parse(&args(&["--supports", "none"]))
                .unwrap()
                .supports,
            None
        );
        assert_eq!(format_named("GOO").unwrap(), PrintFormat::Goo);
        assert_eq!(
            format_named(".klipper-zip").unwrap(),
            PrintFormat::KlipperZip
        );
        assert!(format_named("docx").is_err());
    }

    #[test]
    fn a_cube_slices_with_a_resin_and_copies() {
        let dir = std::env::temp_dir().join(format!("amber-cli-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let stl = dir.join("cube.stl");
        let cube = crate::shapes::cube(10.0);
        let mut bytes = vec![0u8; 80];
        bytes.extend((cube.triangle_count() as u32).to_le_bytes());
        for tri in cube.indices.chunks_exact(3) {
            bytes.extend([0u8; 12]);
            for &i in tri {
                for c in cube.vertices[i as usize] {
                    bytes.extend(c.to_le_bytes());
                }
            }
            bytes.extend([0u8; 2]);
        }
        std::fs::write(&stl, bytes).unwrap();
        let out = dir.join("cube.goo");
        run(&args(&[
            stl.to_str().unwrap(),
            "--printer",
            "elegoo-saturn-3-ultra",
            "--resin",
            "Elegoo 8K Space Grey",
            "--copies",
            "2",
            "-o",
            out.to_str().unwrap(),
        ]))
        .unwrap();
        let bytes = std::fs::read(&out).unwrap();
        assert!(bytes.len() > 1000);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
