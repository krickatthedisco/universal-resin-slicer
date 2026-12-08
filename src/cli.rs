//! Headless slicing, for scripts and for checking a file before opening the
//! window:
//!
//! `amber slice model.stl --printer elegoo-saturn-4-ultra --resin "Elegoo Standard Grey" --supports medium`
//!
//! `amber printers [words]` and `amber resins [words] [--printer id]` list
//! what the names can be.
//!
//! `amber check model.stl` reports what would stop a model printing right;
//! `amber repair model.stl -o fixed.stl` mends it.
//!
//! `amber texture "hexagons with eagles in each one"` draws a texture from
//! a description and saves it as a 16-bit heightmap.
//!
//! `amber remote …` finds printers on the network, watches them, and sends
//! them files; `amber slice … --send PRINTER --print` slices and prints.

pub mod network;

use crate::catalog;
use crate::formats::{self, format_from_extension};
use crate::plate;
use crate::printer::{Machine, PrintFormat, PrintSettings};
use crate::resins;
use crate::scene::{Document, Selection};
use crate::slice::{Request, slice};
use crate::supports;
use anyhow::{Context, Result, anyhow, bail};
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
  --settings NAME          settings you saved in the window under NAME
                           (Save these settings), resin and times included
  --format NAME            the container, by suffix (ctb, goo, sl1, ...) or
                           ctb-encrypted, klipper-zip
  --layer MM               layer height
  --exposure S             normal exposure
  --bottom-exposure S      bottom exposure
  --bottom-layers N        how many bottom layers
  --lift MM                lift distance
  --lift-speed MM/S        lift speed (the fast part, with two stages)
  --retract-speed MM/S     retract speed (the fast part, with two stages)
  --two-stage              peel slowly off the film, move fast, and settle
                           back slowly (TSMC); keeps the speeds given for
                           the first and last 2 mm and doubles them between
  --peel MM                the slow first part of the lift (two stages)
  --peel-speed MM/S        its speed
  --approach MM            the slow last part of the way down (two stages)
  --approach-speed MM/S    its speed
  --dynamic-lift           lift each layer by its area: smaller layers
                           lift less and faster
  --small-lift MM          the smallest layer's lift (dynamic lift)
  --small-lift-speed MM/S  its speed
  --light-off S            wait before each exposure
  --anti-alias N           1, 2, 4 or 8
  --supports PRESET        none, light, medium, heavy or hairpin
  --hollow MM              hollow each model with this wall
  --orient                 turn each model the way the window's auto-orient does
  --copies N               print N of each model
  --keep-place             keep the models where they are instead of laying them out
  --send PRINTER           then send the file to a printer on the network: a
                           saved printer's name (see `amber remote`), or an
                           address Amber can work out on its own; a saved
                           printer's own machine is sliced for unless
                           --printer says otherwise
  --print                  and start printing it

amber printers [words]                     list printer ids, yours first
amber printers add NAME --like ID [options]
                                           add a printer that is not in the
                                           list; it writes the file printer ID
                                           reads
  --pixels WxH             its screen in pixels, as 9024x5120
  --screen WxH             the lit area in millimetres, as 218.88x122.88
  --height MM              how far the plate rises
  --maker NAME             who made it
  --rotate, --mirror-x, --mirror-y, --no-mirror
                           how its image is turned (default: as ID's)
amber printers remove ID                   forget a printer you added
amber resins [words] [--printer ID]        list resins; with a printer, mark
                                           the ones with published times on it";

const REPAIR_HELP: &str = "\
amber check <model>... [options]           report holes, flipped faces, loose
                                           parts and other problems, as Amber
                                           opens the model; exits with status 1
                                           when a model needs fixing
  --deep                   also look for faces passing through others and
                           for walls thinner than --thin; these are notes, as
                           Amber prints them as they are
  --thin MM                thinnest wall to allow (default 0.4)

amber repair <model> [options]             fix what the check finds and save it
  -o, --output FILE        where to write, .stl or .obj (default: the model's
                           name with -fixed added)
  --smooth                 patch holes to follow the curve round them
  --join                   then join parts that pass through each other into
                           one exact solid
  --solid                  instead rebuild the model as one closed solid,
                           whatever is wrong with it (rounds edges a little)
  --detail N               grid steps along the longest side for --solid
                           (default 256)

  Both take --weld MM (join corners this close, default 0.001) and
  --tiny PERCENT (remove loose parts smaller than this share of the
  biggest, default 1).";

const TEXTURE_HELP: &str = "\
amber texture <words>... [options]         draw a texture from a description,
                                           such as \"diamond plate with TK on
                                           every other diamond\", and save it
                                           as a 16-bit heightmap PNG: light
                                           stands up, dark sinks in
  -o, --output FILE        where to write (default: the words, shortened)
  --ai                     draw it with the image model on this computer
                           (stable-diffusion.cpp) instead of Amber's own
                           pattern maker; for anything Amber cannot draw
  --program FILE           sd-cli to run (default: found in Amber's ai
                           folder, beside Amber or on the search path)
  --model FILE             the model (default: the quickest in the ai folder)
  --steps N                steps to take (default: what the model needs)
  --seed N                 the same seed draws the same picture again
  --size PX                picture side for --ai (default 512)";

pub fn help() -> String {
    format!(
        "{HELP}\n\n{REPAIR_HELP}\n\n{TEXTURE_HELP}\n\n{}",
        network::HELP
    )
}

#[derive(Default)]
struct Options {
    inputs: Vec<PathBuf>,
    output: Option<PathBuf>,
    printer: Option<String>,
    resin: Option<String>,
    saved: Option<String>,
    format: Option<PrintFormat>,
    layer: Option<f32>,
    exposure: Option<f32>,
    bottom_exposure: Option<f32>,
    bottom_layers: Option<u32>,
    lift: Option<f32>,
    lift_speed: Option<f32>,
    retract_speed: Option<f32>,
    two_stage: bool,
    peel: Option<f32>,
    peel_speed: Option<f32>,
    approach: Option<f32>,
    approach_speed: Option<f32>,
    dynamic_lift: bool,
    small_lift: Option<f32>,
    small_lift_speed: Option<f32>,
    light_off: Option<f32>,
    anti_alias: Option<u8>,
    supports: Option<usize>,
    hollow: Option<f32>,
    orient: bool,
    copies: u32,
    keep_place: bool,
    send: Option<String>,
    print: bool,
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
                "--settings" => o.saved = Some(value()?.to_string()),
                "--format" => o.format = Some(format_named(value()?)?),
                "--layer" => o.layer = Some(number(arg, value()?)?),
                "--exposure" => o.exposure = Some(number(arg, value()?)?),
                "--bottom-exposure" => o.bottom_exposure = Some(number(arg, value()?)?),
                "--bottom-layers" => o.bottom_layers = Some(number(arg, value()?)?),
                "--lift" => o.lift = Some(number(arg, value()?)?),
                "--lift-speed" => o.lift_speed = Some(number(arg, value()?)?),
                "--retract-speed" => o.retract_speed = Some(number(arg, value()?)?),
                "--two-stage" => o.two_stage = true,
                "--peel" => o.peel = Some(number(arg, value()?)?),
                "--peel-speed" => o.peel_speed = Some(number(arg, value()?)?),
                "--approach" => o.approach = Some(number(arg, value()?)?),
                "--approach-speed" => o.approach_speed = Some(number(arg, value()?)?),
                "--dynamic-lift" => o.dynamic_lift = true,
                "--small-lift" => o.small_lift = Some(number(arg, value()?)?),
                "--small-lift-speed" => o.small_lift_speed = Some(number(arg, value()?)?),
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
                "--send" => o.send = Some(value()?.to_string()),
                "--print" => o.print = true,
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
    if opts.print && opts.send.is_none() {
        bail!("--print goes with --send PRINTER");
    }
    // The printer to send to, found before the slicing so a wrong name
    // fails at once; a saved one slices for its own machine.
    let target = match &opts.send {
        Some(word) => Some(network::reach(word, None, None, None)?),
        None => None,
    };
    let chosen = opts.printer.clone().or_else(|| {
        target
            .as_ref()
            .map(|p| p.machine.clone())
            .filter(|m| !m.is_empty())
    });
    if let Some(id) = &chosen {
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
    if plates.is_empty() || chosen.is_some() {
        settings.follow_printer(profile);
    }
    if let Some(layer) = opts.layer {
        settings.layer_mm = layer;
    }
    let mut note = None;
    if let Some(word) = &opts.saved {
        let list = crate::own::load_settings();
        let hit = |s: &&crate::own::SavedSettings| s.name.eq_ignore_ascii_case(word.trim());
        let saved = list
            .iter()
            .filter(hit)
            .find(|s| s.machine_id == machine.id)
            .or_else(|| list.iter().filter(hit).find(|s| s.machine_id.is_empty()))
            .or_else(|| list.iter().find(hit))
            .with_context(|| {
                let names: Vec<&str> = list.iter().map(|s| s.name.as_str()).collect();
                if names.is_empty() {
                    format!("no saved settings called {word}: none are saved yet. Save some in the window first.")
                } else {
                    format!("no saved settings called {word}. Saved: {}", names.join(", "))
                }
            })?;
        settings = saved.settings.clone();
        note = Some(
            if saved.machine_id.is_empty() || saved.machine_id == machine.id {
                format!(
                    "Your settings {}: {:.2} s, bottom {:.0} s.",
                    saved.name, settings.exposure_s, settings.bottom_exposure_s
                )
            } else {
                format!(
                    "Your settings {} were saved for another printer ({}); check the times.",
                    saved.name, saved.machine_id
                )
            },
        );
        if let Some(layer) = opts.layer {
            settings.layer_mm = layer;
        }
    }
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
    let staged = [
        opts.peel,
        opts.peel_speed,
        opts.approach,
        opts.approach_speed,
    ];
    if opts.two_stage || staged.iter().any(Option::is_some) {
        settings.set_two_stage(true);
    }
    for (value, normal, bottom) in [
        (
            opts.peel,
            &mut settings.peel_mm,
            &mut settings.bottom_peel_mm,
        ),
        (
            opts.peel_speed,
            &mut settings.peel_speed,
            &mut settings.bottom_peel_speed,
        ),
        (
            opts.approach,
            &mut settings.approach_mm,
            &mut settings.bottom_approach_mm,
        ),
        (
            opts.approach_speed,
            &mut settings.approach_speed,
            &mut settings.bottom_approach_speed,
        ),
    ] {
        set(value, normal);
        set(value, bottom);
    }
    if opts.dynamic_lift || opts.small_lift.is_some() || opts.small_lift_speed.is_some() {
        settings.dynamic_lift = true;
    }
    set(opts.small_lift, &mut settings.small_lift_mm);
    set(opts.small_lift_speed, &mut settings.small_lift_speed);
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
    if let Some(target) = &target {
        network::send(target, &output, None, opts.print)?;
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

/// `amber printers [words]`, `amber printers add NAME --like ID …`,
/// `amber printers remove ID`.
pub fn list_printers(args: &[String]) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("add") => return add_own_printer(&args[1..]),
        Some("remove") => return remove_own_printer(&args[1..]),
        _ => {}
    }
    let mut shown = 0;
    for p in catalog::all() {
        let machine = Machine::from_profile(p);
        let mine = if catalog::is_own(p.id) {
            "  (yours)"
        } else {
            ""
        };
        let line = format!(
            "{:<40} {} {}  {}×{}  {:.0}×{:.0}×{:.0} mm  .{}{mine}",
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

/// Reads "6480x3600" or "6480×3600" as two numbers.
fn pair<T: std::str::FromStr>(text: &str, what: &str) -> Result<(T, T)> {
    let (a, b) = text
        .split_once(['x', 'X', '×'])
        .with_context(|| format!("{what} is two numbers, as 6480x3600, not {text}"))?;
    let read = |t: &str| {
        t.trim()
            .parse::<T>()
            .ok()
            .with_context(|| format!("{what} is two numbers, as 6480x3600, not {text}"))
    };
    Ok((read(a)?, read(b)?))
}

/// `amber printers add NAME --like ID [--pixels WxH] [--screen WxH] [--height MM]
/// [--maker NAME] [--rotate] [--mirror-x] [--mirror-y]`
fn add_own_printer(args: &[String]) -> Result<()> {
    let mut name = None;
    let mut like = None;
    let mut pixels: Option<(u32, u32)> = None;
    let mut screen: Option<(f32, f32)> = None;
    let mut height = None;
    let mut maker = None;
    let mut flips = (None, None, None);
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        let mut value = || -> Result<String> {
            i += 1;
            args.get(i)
                .cloned()
                .with_context(|| format!("{arg} needs a value"))
        };
        match arg {
            "--like" => like = Some(value()?),
            "--pixels" => pixels = Some(pair(&value()?, "--pixels")?),
            "--screen" => screen = Some(pair(&value()?, "--screen")?),
            "--height" => {
                let v = value()?;
                height = Some(
                    v.parse::<f32>()
                        .ok()
                        .with_context(|| format!("--height expects millimetres, not {v}"))?,
                );
            }
            "--maker" => maker = Some(value()?),
            "--rotate" => flips.0 = Some(true),
            "--mirror-x" => flips.1 = Some(true),
            "--mirror-y" => flips.2 = Some(true),
            "--no-mirror" => flips = (Some(false), Some(false), Some(false)),
            other if other.starts_with('-') => bail!("unknown option {other}"),
            other => {
                if name.replace(other.to_string()).is_some() {
                    bail!("give the name once, in quotes if it has spaces");
                }
            }
        }
        i += 1;
    }
    let name =
        name.context("give the printer a name: amber printers add \"My printer\" --like ID")?;
    let like = like.context(
        "--like ID names a printer that reads the same file; `amber printers` lists the ids",
    )?;
    let template = catalog::find(&like)
        .with_context(|| format!("unknown printer {like}. `amber printers` lists the ids."))?;
    let mut list = crate::own::load_printers();
    let mut printer = crate::own::OwnPrinter::like(template);
    printer.name = name.trim().to_string();
    printer.id = crate::own::id_for(&printer.name, |id| catalog::find(id).is_some());
    if let Some(maker) = maker {
        printer.vendor = maker;
    }
    if let Some((x, y)) = pixels {
        printer.res_x = x;
        printer.res_y = y;
    }
    if let Some((x, y)) = screen {
        printer.size_x = x;
        printer.size_y = y;
    }
    if let Some(h) = height {
        printer.size_z = h;
    }
    if let (Some(r), Some(x), Some(y)) = flips {
        (printer.rotate_180, printer.mirror_x, printer.mirror_y) = (r, x, y);
    } else {
        printer.rotate_180 |= flips.0.unwrap_or(false);
        printer.mirror_x |= flips.1.unwrap_or(false);
        printer.mirror_y |= flips.2.unwrap_or(false);
    }
    if let Some(problem) = printer.problem(&list) {
        bail!("{problem}");
    }
    let (px, py) = printer.pixel_um();
    list.push(printer.clone());
    crate::own::save_printers(&list).map_err(|err| anyhow!(err))?;
    println!(
        "Added {} as {}: {}×{} pixels of {px:.1}×{py:.1} µm, {:.0} mm high, writing the file the {} reads.",
        printer.name, printer.id, printer.res_x, printer.res_y, printer.size_z, template.name
    );
    Ok(())
}

/// `amber printers remove ID`
fn remove_own_printer(args: &[String]) -> Result<()> {
    let word = args
        .first()
        .context("name the printer to remove, by id or name")?;
    let mut list = crate::own::load_printers();
    let before = list.len();
    list.retain(|p| p.id != *word && !p.name.eq_ignore_ascii_case(word));
    if list.len() == before {
        if catalog::PRINTERS.iter().any(|p| p.id == word) {
            bail!("{word} is from Amber's list; only printers you added can be removed");
        }
        bail!("you have no printer called {word}");
    }
    crate::own::save_printers(&list).map_err(|err| anyhow!(err))?;
    println!("Removed {word}.");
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

/// A count with thousands marks: 225,154.
pub(crate) fn grouped(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The repair settings and the files named, from `check` and `repair`.
struct RepairOptions {
    inputs: Vec<PathBuf>,
    output: Option<PathBuf>,
    settings: crate::repair::Settings,
    deep: bool,
    join: bool,
    solid: bool,
}

impl RepairOptions {
    fn parse(args: &[String], repairing: bool) -> Result<Self> {
        let mut opts = RepairOptions {
            inputs: Vec::new(),
            output: None,
            settings: crate::repair::Settings::default(),
            deep: false,
            join: false,
            solid: false,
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
                "--weld" => {
                    let mm: f32 = number(arg, value()?)?;
                    if !(0.0..=1.0).contains(&mm) {
                        bail!("--weld takes 0 to 1 mm");
                    }
                    opts.settings.join_mm = mm;
                }
                "--tiny" => {
                    let percent: f32 = number(arg, value()?)?;
                    if !(0.0..=50.0).contains(&percent) {
                        bail!("--tiny takes 0 to 50 percent");
                    }
                    opts.settings.tiny_share = percent / 100.0;
                }
                "--thin" if !repairing => {
                    let mm: f32 = number(arg, value()?)?;
                    if !(mm > 0.0 && mm <= 20.0) {
                        bail!("--thin takes a wall up to 20 mm");
                    }
                    opts.settings.thin_mm = mm;
                }
                "--deep" if !repairing => opts.deep = true,
                "-o" | "--output" if repairing => opts.output = Some(PathBuf::from(value()?)),
                "--smooth" if repairing => opts.settings.smooth_fill = true,
                "--join" if repairing => opts.join = true,
                "--solid" if repairing => opts.solid = true,
                "--detail" if repairing => {
                    let steps: u32 = number(arg, value()?)?;
                    if !(16..=768).contains(&steps) {
                        bail!("--detail takes 16 to 768 steps");
                    }
                    opts.settings.detail = steps;
                }
                _ if arg.starts_with('-') => bail!("unknown option {arg}.\n\n{REPAIR_HELP}"),
                _ => opts.inputs.push(PathBuf::from(arg)),
            }
            i += 1;
        }
        if opts.join && opts.solid {
            bail!("pick --join or --solid, not both");
        }
        Ok(opts)
    }
}

fn print_report(name: &str, report: &crate::repair::Report) {
    let parts = if report.parts == 1 { "part" } else { "parts" };
    println!(
        "{name}  {} triangles · {} {parts} · {:.2} ml",
        grouped(report.triangles),
        report.parts,
        report.volume_mm3 / 1000.0
    );
    for row in report.rows() {
        let detail = row.detail.map(|d| format!("  {d}")).unwrap_or_default();
        println!("  {:<28}{:>9}{detail}", row.label, grouped(row.count));
    }
}

/// `amber check model.stl ...`
pub fn check(args: &[String]) -> Result<()> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{REPAIR_HELP}");
        return Ok(());
    }
    let opts = RepairOptions::parse(args, false)?;
    if opts.inputs.is_empty() {
        bail!("name a model to check.\n\n{REPAIR_HELP}");
    }
    let mut needs_fixing = 0;
    for path in &opts.inputs {
        let meshes = crate::mesh::load_meshes(path)
            .with_context(|| format!("could not read {}", path.display()))?;
        let file = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        for (name, mesh) in &meshes {
            let label = if meshes.len() > 1 {
                format!("{file}: {name}")
            } else {
                file.clone()
            };
            let (report, _) = crate::repair::check(mesh, &opts.settings);
            print_report(&label, &report);
            let sound = report.sound();
            let mut thin_only = false;
            if opts.deep {
                let (deep, _) =
                    crate::repair::deep_check(mesh, glam::Vec3::ONE, &opts.settings, None)
                        .context("the deep check stopped")?;
                if deep.crossing > 0 {
                    println!(
                        "  {:<28}{:>9}  prints as it is; `amber repair --join` makes one solid of it",
                        "Faces passing through others",
                        grouped(deep.crossing)
                    );
                }
                if deep.thin > 0 {
                    let thinnest = deep
                        .thinnest_mm
                        .map(|t| format!("  thinnest {t:.2} mm"))
                        .unwrap_or_default();
                    println!(
                        "  {:<28}{:>9}{thinnest}",
                        format!("Faces on walls under {} mm", deep.thin_mm),
                        grouped(deep.thin)
                    );
                }
                thin_only = deep.thin > 0 || deep.crossing > 0;
            }
            if sound {
                println!(
                    "  {}",
                    if thin_only {
                        "nothing needs fixing to print; the notes above are yours to weigh"
                    } else {
                        "nothing needs fixing"
                    }
                );
            } else {
                needs_fixing += 1;
            }
        }
    }
    if needs_fixing > 0 {
        let s = if needs_fixing == 1 {
            " needs"
        } else {
            "s need"
        };
        bail!("{needs_fixing} model{s} fixing. `amber repair` mends them.");
    }
    Ok(())
}

/// `amber repair model.stl [-o fixed.stl]`
pub fn repair(args: &[String]) -> Result<()> {
    use crate::repair::{Fix, fix, join_overlaps, rebuild_solid};
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{REPAIR_HELP}");
        return Ok(());
    }
    let opts = RepairOptions::parse(args, true)?;
    let [input] = opts.inputs.as_slice() else {
        bail!("name one model to repair.\n\n{REPAIR_HELP}");
    };
    let mesh = crate::mesh::load_mesh(input)
        .with_context(|| format!("could not read {}", input.display()))?;
    let output = opts.output.clone().unwrap_or_else(|| {
        let stem = input
            .file_stem()
            .map_or_else(|| "model".into(), |s| s.to_string_lossy().into_owned());
        let ext = match input.extension().and_then(|e| e.to_str()) {
            Some(e) if e.eq_ignore_ascii_case("obj") => "obj",
            _ => "stl",
        };
        input.with_file_name(format!("{stem}-fixed.{ext}"))
    });
    let before = mesh.triangle_count();
    let (out, said) = if opts.solid {
        let out = rebuild_solid(&mesh, opts.settings.detail, None).map_err(anyhow::Error::msg)?;
        (
            out,
            format!(
                "Rebuilt as one solid on a {}-step grid",
                opts.settings.detail
            ),
        )
    } else {
        let (fixed, done) = fix(&mesh, Fix::All, &opts.settings);
        if opts.join {
            let joined = join_overlaps(&fixed, &opts.settings, None).map_err(anyhow::Error::msg)?;
            (
                joined,
                format!("{}, then joined the parts into one solid", done.summary()),
            )
        } else {
            (fixed, done.summary())
        }
    };
    crate::mesh::save_mesh(&out, &output)?;
    let (report, _) = crate::repair::check(&out, &opts.settings);
    println!(
        "{said}. {} triangles in, {} out; wrote {}",
        grouped(before),
        grouped(out.triangle_count()),
        output.display()
    );
    if !report.sound() {
        print_report("Still left:", &report);
    }
    Ok(())
}

/// A file name from a description: its first few words, plainly.
fn file_name_for(words: &str) -> String {
    let mut out = String::new();
    for word in words
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        if out.len() + word.len() + 1 > 40 {
            break;
        }
        if !out.is_empty() {
            out.push('-');
        }
        out.push_str(&word.to_lowercase());
    }
    if out.is_empty() {
        out.push_str("texture");
    }
    format!("{out}.png")
}

/// `amber texture "hexagons with eagles in each one" [-o file.png] [--ai]`
pub fn texture(args: &[String]) -> Result<()> {
    use crate::ai;
    use crate::describe;
    use crate::texture::{self, Texture};
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{TEXTURE_HELP}");
        return Ok(());
    }
    let mut words = Vec::new();
    let mut output = None;
    let mut use_ai = false;
    let mut setup = ai::Setup::default();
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
            "-o" | "--output" => output = Some(PathBuf::from(value()?)),
            "--ai" => use_ai = true,
            "--program" => setup.program = Some(PathBuf::from(value()?)),
            "--model" => setup.model = Some(PathBuf::from(value()?)),
            "--steps" => setup.steps = number(arg, value()?)?,
            "--seed" => setup.seed = Some(number(arg, value()?)?),
            "--size" => setup.side = number(arg, value()?)?,
            flag if flag.starts_with("--") => bail!("unknown option {flag}"),
            word => words.push(word.to_string()),
        }
        i += 1;
    }
    let words = words.join(" ");
    if words.trim().is_empty() {
        bail!("describe the texture.\n\n{TEXTURE_HELP}");
    }
    let output = output.unwrap_or_else(|| PathBuf::from(file_name_for(&words)));
    if use_ai {
        if let Some(path) = &setup.program
            && !path.is_file()
        {
            bail!("there is no program at {}", path.display());
        }
        if let Some(path) = &setup.model
            && !path.is_file()
        {
            bail!("there is no model at {}", path.display());
        }
        let folder = ai::folder();
        let model = ai::find_model(&setup, folder.as_deref());
        if let Some(model) = &model {
            eprintln!(
                "Drawing with {} ({})",
                model.display(),
                ai::tuning(model).kind
            );
        }
        let progress: ai::Shared = std::sync::Arc::default();
        let watch = std::sync::Arc::clone(&progress);
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let finished = std::sync::Arc::clone(&done);
        let reporter = std::thread::spawn(move || {
            let mut last = String::new();
            while !finished.load(std::sync::atomic::Ordering::Relaxed) {
                if let Ok(p) = watch.lock() {
                    let line = if p.of > 0 {
                        format!("{} {}/{}", p.phase, p.done, p.of)
                    } else {
                        p.phase.clone()
                    };
                    if line != last && !line.is_empty() {
                        eprintln!("{line}");
                        last = line;
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        });
        let name = describe::short_name(&words);
        let drawn = ai::draw(
            &setup,
            folder.as_deref(),
            &words,
            &name,
            &progress,
            &crate::csg::CancelToken::new(),
        );
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = reporter.join();
        let map = drawn.map_err(anyhow::Error::msg)?;
        std::fs::write(&output, map.to_png())
            .with_context(|| format!("could not write {}", output.display()))?;
        println!(
            "Saved {} ({} × {}). It repeats without a seam; add it in the Texture tool under Mine.",
            output.display(),
            map.width,
            map.height
        );
        return Ok(());
    }
    let made = describe::make(&words, &Texture::default()).map_err(anyhow::Error::msg)?;
    if !made.read.is_empty() {
        println!("Read: {}", made.read.join(", "));
    }
    if !made.unknown.is_empty() {
        println!("Left out, not understood: {}", made.unknown.join(", "));
    }
    let map = match made.picture {
        Some(map) => map,
        None => {
            println!(
                "That is Amber's own {} texture; saving two repeats of it.",
                made.texture.pattern.name().to_lowercase()
            );
            texture::pattern_picture(&made.texture, 512).map_err(anyhow::Error::msg)?
        }
    };
    std::fs::write(&output, map.to_png())
        .with_context(|| format!("could not write {}", output.display()))?;
    println!(
        "Saved {} ({} × {}): one repeat is {:.1} mm across, {:.2} mm deep{}.",
        output.display(),
        map.width,
        map.height,
        made.texture.size_mm,
        made.texture.depth_mm,
        if made.texture.sunken { ", cut in" } else { "" }
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn check_and_repair_read_their_flags() {
        let o = RepairOptions::parse(
            &args(&[
                "a.stl", "--deep", "--thin", "0.3", "--weld", "0.01", "--tiny", "2",
            ]),
            false,
        )
        .unwrap();
        assert!(o.deep);
        assert_eq!(o.settings.thin_mm, 0.3);
        assert_eq!(o.settings.join_mm, 0.01);
        assert!((o.settings.tiny_share - 0.02).abs() < 1e-6);
        let o = RepairOptions::parse(
            &args(&[
                "a.stl", "-o", "b.obj", "--smooth", "--solid", "--detail", "64",
            ]),
            true,
        )
        .unwrap();
        assert_eq!(o.output.as_deref(), Some(std::path::Path::new("b.obj")));
        assert!(o.settings.smooth_fill && o.solid);
        assert_eq!(o.settings.detail, 64);
        // Each command takes only its own flags.
        assert!(RepairOptions::parse(&args(&["a.stl", "--solid"]), false).is_err());
        assert!(RepairOptions::parse(&args(&["a.stl", "--deep"]), true).is_err());
        assert!(RepairOptions::parse(&args(&["a.stl", "--join", "--solid"]), true).is_err());
        assert!(RepairOptions::parse(&args(&["a.stl", "--weld", "3"]), true).is_err());
    }

    #[test]
    fn repair_writes_a_file_check_passes() {
        let dir = std::env::temp_dir().join(format!("amber-cli-repair-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // A cube with its top missing.
        let mut open = crate::mesh::box_mesh([0.0; 3], [10.0; 3]);
        open.indices = open
            .indices
            .chunks_exact(3)
            .filter(|t| !t.iter().all(|&v| open.vertices[v as usize][2] == 10.0))
            .flat_map(|t| [t[0], t[1], t[2]])
            .collect();
        let broken = dir.join("open.stl");
        crate::mesh::save_mesh(&open, &broken).unwrap();
        let path = broken.to_string_lossy().into_owned();
        assert!(check(&args(&[&path])).is_err(), "a hole needs fixing");
        repair(&args(&[&path])).unwrap();
        let fixed = dir.join("open-fixed.stl");
        let out = crate::mesh::load_mesh(&fixed).unwrap();
        assert!(out.health().closed());
        assert!((out.volume_mm3() - 1000.0).abs() < 1e-2);
        check(&args(&[&fixed.to_string_lossy()])).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn numbers_get_thousands_marks() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1000), "1,000");
        assert_eq!(grouped(225_154), "225,154");
        assert_eq!(grouped(12_345_678), "12,345,678");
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
