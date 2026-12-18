//! Headless slicing, for scripts and for checking a file before opening the
//! window:
//!
//! `amber slice model.stl --printer elegoo-saturn-4-ultra --resin "Elegoo Standard Grey" --supports medium`
//!
//! `amber printers [words]` and `amber resins [words] [--printer id]` list
//! what the names can be.
//!
//! `amber info print.ctb` describes a print file from any slicer;
//! `amber convert print.ctb -o print.goo --exposure 2.2` saves it again in
//! another container, for another printer or with other times.
//!
//! `amber check model.stl` reports what would stop a model printing right;
//! `amber repair model.stl -o fixed.stl` mends it.
//!
//! `amber texture "hexagons with eagles in each one"` draws a texture from
//! a description and saves it as a 16-bit heightmap.
//!
//! `amber lithophane photo.jpg --preset moon` makes a lithophane to print.
//!
//! `amber remote …` finds printers on the network, watches them, and sends
//! them files; `amber slice … --send PRINTER --print` slices and prints.

pub mod network;

use crate::catalog;
use crate::exposure_test;
use crate::formats::{self, format_from_extension};
use crate::plate;
use crate::printer::{Machine, Move, PrintFormat, PrintSettings};
use crate::resins;
use crate::scene::{Document, Selection};
use crate::slice::stack;
use crate::supports;
use anyhow::{Context, Result, anyhow, bail};
use std::path::PathBuf;
use std::str::FromStr;

const HELP: &str = "\
amber slice <model.stl|obj|3mf|ply|plate.amber>... [options]

  -o, --output FILE        where to write; the suffix picks the container
                           (default: the first model's name, in the file the
                           printer reads). A .3mf, .stl or .obj name writes
                           the plate with its supports as a mesh to share
                           instead: a 3MF keeps each model and the supports
                           apart
  --printer ID             a printer from `amber printers`
                           (default: the plate's printer, else anycubic-photon-m3-max)
  --resin NAME             a resin from `amber resins`, by id or name; fills
                           the times from the printer's published table
  --settings NAME          settings you saved in the window under NAME
                           (Save settings…), resin and times included
  --format NAME            the container, by suffix (ctb, goo, sl1, ...) or
                           ctb-encrypted, klipper-zip
  --layer MM               layer height
  --variable-layers        thin layers where the surface is shallow and
                           thick ones on upright walls; the bottom and
                           transition layers keep --layer, and each layer's
                           exposure follows its thickness
  --min-layer MM           the thinnest variable layer (default 0.02)
  --max-layer MM           the thickest variable layer (default 0.1)
  --layer-detail N         0 for speed to 1 for detail (default 0.5)
  --cure-depth MM          how far a layer's extra thickness asks for more
                           light: e^(extra / depth) (default: fitted to the
                           resin's table, else 0.15)
  --exposure S             normal exposure
  --bottom-exposure S      bottom exposure
  --bottom-layers N        how many bottom layers
  --transition N           layers that step from the bottom time to the
                           normal one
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
  --raft KIND              a raft under each model's supports: skate (a pad
                           under each foot, nearby pads joined), solid (one
                           plate) or grid (crossed bars round open squares);
                           none takes a plate's rafts away
  --raft-thickness MM      how thick the raft is (default 1)
  --raft-oversize MM       how far each pad reaches past its foot (default 2)
  --raft-angle DEG         how far the raft's edge leans out from upright, so
                           a scraper gets under it (default 30; 0 is straight)
  --hollow MM              hollow each model with this wall, drained through
                           a hole at the lowest point of each space inside.
                           Not recommended: the inside of a hollow part is
                           very hard to cure, so print solid where you can;
                           at your own risk
  --infill KIND            leave rods in the hollow: pillars, or lattice
                           (pillars tied by level rods); the hollow stays
                           one open space that drains
  --infill-spacing MM      the rods' grid step (default 8)
  --orient                 turn each model the way the window's auto-orient does
  --vent-cups              drill a vent at the floor of each suction cup the
                           slice finds, then slice again: up through the
                           floor, or in through the side on the plate
  --copies N               print N of each model
  --keep-place             keep the models where they are instead of laying them out
  --plate N                slice plate N of an .amber project of several
                           (default 1)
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

const EXPOSURE_TEST_HELP: &str = "\
amber exposure-test [options]              cards of pins, fins, slits and
                                           holes that show the time a resin
                                           wants, sliced into a print file
  --from S, --to S         the shortest and longest time (default: half the
                           exposure to half again)
  --cards N                how many cards, up to 16 (default 8, or as many
                           as fit the plate)
  --model FILE             copy this model onto the 4 × 2 RERF grid with
                           stepped times instead of Amber's built-in cards
  --rerf                   eight cards numbered by zone, in a file named
                           R_E_R_F that an Anycubic printer cures a little
                           longer zone by zone (the default on Anycubic)
  --one                    one card at the plate's --exposure

  And the slice options: --printer, --resin, --settings, --exposure,
  --layer, --format, -o and the rest. Each card's base is thicker than the
  bottom and transition layers, so its pins and fins print at its own
  time. Cards cured for their own times need a file that cures a layer in
  steps; Amber names the ones the printer reads when its usual file
  cannot.";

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
  --fill                   also fill the hollows sealed inside the model, so
                           it prints solid (they are kept otherwise)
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
                           instead of Amber's own pattern maker; for
                           anything Amber cannot draw
  --get-model              fetch Amber's drawing model first, FLUX.2 [klein]
                           4B by Black Forest Labs (Apache 2.0), about 5 GB
                           from Hugging Face and GitHub
  --program FILE           sd-cli (stable-diffusion.cpp) to run instead of
                           the one Amber fetched
  --model FILE             another model to draw with
  --steps N                steps to take (default: what the model needs)
  --seed N                 the same seed draws the same picture again
  --size PX                picture side for --ai (default: what the model
                           draws best)";

const CASE_HELP: &str = "\
amber case <model>... [options]            make a carrying case for miniatures:
                                           a block to print in soft TPU on a
                                           filament printer, open at the top,
                                           with a pocket shaped to each mini
  -o, --output FILE        where to write, .3mf or .stl (default: case.3mf)
  --preset NAME            start from everyday, display, travel or simple
  --lay                    lay each mini down with its best side up
  --keep-place             leave the minis where their files put them, instead
                           of packing them side by side
  --fit PERCENT            how closely the pockets follow the minis, from 0, a
                           plain rounded pocket, to 100, a tight shrink-wrap
                           (default 70)
  --clearance MM           gap all round each mini (default 0.5)
  --bumps off|light|normal|firm   bumps the minis click past, to hold them
                           in (default normal)
  --base loose|snug|tight  how closely round bases are gripped (default snug)
  --scoops N               finger scoops beside each mini, 0 to 4 (default 1)
  --walls MM               TPU round the outside (default 4)
  --between MM             least TPU between two pockets (default 2)
  --floor MM               TPU under the deepest pocket (default 2)
  --size LxWxH             an exact size for the block, in mm
  --box LxWxH              the inside of a box or drawer the case slides into
  --label TEXT             letters sunk into the front
  --magnets                holes in the top corners for 6 x 3 mm magnets
  --plan FILE.png          a picture of the case from above, pockets numbered
amber case <project.json> [-o FOLDER]      make the cases of a saved project";

const PRINT_FILE_HELP: &str = "\
amber info <print file>... [--layers]      describe print files that Amber or
                                           other slicers wrote: the printer,
                                           screen, layers, times, lifts, resin
  --layers                 also list each layer's height, time, lift and area

amber convert <print file> [options]       save a print file again: in another
                                           container, for another printer, or
                                           with other times and lifts
  -o, --output FILE        where to write; the suffix picks the container
                           (default: the file's own name and container, with
                           -amber added; with --printer, the container that
                           printer reads)
  --printer ID             save for this printer; layers drawn for another
                           screen are redrawn at the same size (default: the
                           printer the file names, or one with its screen)
  --format NAME            the container, as for `amber slice`
  --resin NAME             the times the printer's table gives this resin
  --exposure S, --bottom-exposure S, --bottom-layers N, --transition N,
  --light-off S, --lift MM, --lift-speed MM/S, --retract-speed MM/S,
  --two-stage, --peel MM, --peel-speed MM/S, --approach MM,
  --approach-speed MM/S, --dynamic-lift, --small-lift MM,
  --small-lift-speed MM/S, --cure-depth MM, --send PRINTER, --print
                           as for `amber slice`. Layers the file gives times
                           or lifts of their own keep them unless times or
                           lifts are changed here";

pub fn help() -> String {
    format!(
        "{HELP}\n\n{EXPOSURE_TEST_HELP}\n\n{PRINT_FILE_HELP}\n\n{REPAIR_HELP}\n\n{TEXTURE_HELP}\n\n{}\n\n{CASE_HELP}\n\n{}",
        lithophane_help(),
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
    transition: Option<u32>,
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
    variable_layers: bool,
    min_layer: Option<f32>,
    max_layer: Option<f32>,
    layer_detail: Option<f32>,
    cure_depth: Option<f32>,
    light_off: Option<f32>,
    anti_alias: Option<u8>,
    supports: Option<usize>,
    edge_fins: bool,
    verify: bool,
    aa_on_supports: bool,
    raft: Option<supports::RaftKind>,
    no_raft: bool,
    raft_mm: Option<f32>,
    raft_oversize: Option<f32>,
    raft_angle: Option<f32>,
    hollow: Option<f32>,
    infill: Option<crate::scene::InfillPattern>,
    infill_spacing: Option<f32>,
    orient: bool,
    vent_cups: bool,
    copies: u32,
    keep_place: bool,
    /// Which plate of an .amber project to slice, counting from 1.
    plate: Option<usize>,
    send: Option<String>,
    print: bool,
    /// What `amber exposure-test` asks for; `None` for `amber slice`.
    test: Option<TestOptions>,
}

/// The cards `amber exposure-test` makes.
#[derive(Default)]
struct TestOptions {
    from: Option<f32>,
    to: Option<f32>,
    cards: Option<usize>,
    model: Option<PathBuf>,
    plan: Option<exposure_test::Plan>,
}

/// A name given without a suffix gets the container's, so the printer's
/// file list shows it and the next program knows what it holds.
fn with_suffix(path: PathBuf, ext: &str) -> PathBuf {
    if path.extension().is_some() || ext.is_empty() {
        return path;
    }
    let mut name = path.into_os_string();
    name.push(".");
    name.push(ext);
    PathBuf::from(name)
}

fn number<T: FromStr>(flag: &str, value: &str) -> Result<T> {
    // Rust reads "nan" and "inf" as numbers; no setting wants either.
    let word = value.trim().to_ascii_lowercase();
    let finite = !word.contains("nan") && !word.contains("inf");
    finite
        .then(|| value.parse().ok())
        .flatten()
        .with_context(|| format!("{flag} expects a number, got {value}"))
}

/// The raft flags, on every model: a kind or a size turns rafts on, `none`
/// takes them away.
fn apply_raft(opts: &Options, doc: &mut Document) -> Result<()> {
    let sized = opts.raft_mm.is_some() || opts.raft_oversize.is_some() || opts.raft_angle.is_some();
    if opts.no_raft && sized {
        bail!(
            "--raft none leaves no raft to size; leave out --raft-thickness, --raft-oversize and --raft-angle"
        );
    }
    if !opts.no_raft && opts.raft.is_none() && !sized {
        return Ok(());
    }
    for (value, flag, lo, hi) in [
        (opts.raft_mm, "--raft-thickness", 0.2, 5.0),
        (opts.raft_oversize, "--raft-oversize", 0.0, 20.0),
        (opts.raft_angle, "--raft-angle", 0.0, 70.0),
    ] {
        if let Some(v) = value
            && !(lo..=hi).contains(&v)
        {
            bail!("{flag} expects {lo} to {hi}, got {v}");
        }
    }
    for obj in &mut doc.objects {
        let s = &mut obj.support;
        s.raft = !opts.no_raft;
        if let Some(kind) = opts.raft {
            s.raft_kind = kind;
        }
        if let Some(mm) = opts.raft_mm {
            s.raft_mm = mm;
        }
        if let Some(mm) = opts.raft_oversize {
            s.raft_margin = mm;
        }
        if let Some(deg) = opts.raft_angle {
            s.raft_angle = deg;
        }
    }
    doc.touch();
    if !opts.no_raft
        && doc.supports.is_empty()
        && !doc.objects.iter().any(|o| o.support.edge_fin.enabled)
    {
        eprintln!("A raft goes under supports, and this plate has none: add --supports for one.");
    }
    Ok(())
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
        Self::parse_with(args, None)
    }

    /// The options, and the exposure test's own when `test` is given.
    fn parse_with(args: &[String], test: Option<TestOptions>) -> Result<Self> {
        let mut o = Options {
            copies: 1,
            test,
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
                "--transition" => o.transition = Some(number(arg, value()?)?),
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
                "--variable-layers" => o.variable_layers = true,
                "--min-layer" => o.min_layer = Some(number(arg, value()?)?),
                "--max-layer" => o.max_layer = Some(number(arg, value()?)?),
                "--layer-detail" => {
                    let detail: f32 = number(arg, value()?)?;
                    if !(0.0..=1.0).contains(&detail) {
                        bail!("--layer-detail expects 0 to 1, got {detail}");
                    }
                    o.layer_detail = Some(detail);
                }
                "--cure-depth" => o.cure_depth = Some(number(arg, value()?)?),
                "--anti-alias" | "--aa" => {
                    let aa: u8 = number(arg, value()?)?;
                    if ![1, 2, 4, 8].contains(&aa) {
                        bail!("--anti-alias expects 1, 2, 4 or 8, got {aa}");
                    }
                    o.anti_alias = Some(aa);
                }
                "--supports" => o.supports = support_preset(value()?)?,
                "--edge-fins" => o.edge_fins = true,
                "--verify" => o.verify = true,
                "--aa-on-supports" => o.aa_on_supports = true,
                "--raft" => {
                    let word = value()?;
                    if ["none", "off", "no"].contains(&word.trim().to_ascii_lowercase().as_str()) {
                        o.no_raft = true;
                        o.raft = None;
                    } else {
                        let kind = supports::RaftKind::from_name(word).with_context(|| {
                            format!("--raft expects skate, solid, grid or none, got {word}")
                        })?;
                        o.raft = Some(kind);
                        o.no_raft = false;
                    }
                }
                "--raft-thickness" => o.raft_mm = Some(number(arg, value()?)?),
                "--raft-oversize" => o.raft_oversize = Some(number(arg, value()?)?),
                "--raft-angle" => o.raft_angle = Some(number(arg, value()?)?),
                "--hollow" => o.hollow = Some(number(arg, value()?)?),
                "--infill" => {
                    let word = value()?;
                    o.infill = Some(
                        crate::scene::InfillPattern::ALL
                            .into_iter()
                            .find(|p| {
                                p.label().eq_ignore_ascii_case(word)
                                    || (word.eq_ignore_ascii_case("none")
                                        && *p == crate::scene::InfillPattern::None)
                            })
                            .with_context(|| {
                                format!("--infill expects none, pillars or lattice, got {word}")
                            })?,
                    );
                }
                "--infill-spacing" => o.infill_spacing = Some(number(arg, value()?)?),
                "--orient" => o.orient = true,
                "--vent-cups" => o.vent_cups = true,
                "--copies" => {
                    o.copies = number(arg, value()?)?;
                    if !(1..=100).contains(&o.copies) {
                        bail!("--copies expects 1 to 100, got {}", o.copies);
                    }
                }
                "--keep-place" => o.keep_place = true,
                "--plate" => {
                    let n: usize = number(arg, value()?)?;
                    if n == 0 {
                        bail!("--plate counts from 1");
                    }
                    o.plate = Some(n);
                }
                "--send" => o.send = Some(value()?.to_string()),
                "--print" => o.print = true,
                "--from" | "--to" | "--cards" | "--model" | "--rerf" | "--one"
                    if o.test.is_some() =>
                {
                    let test = o.test.get_or_insert_default();
                    match arg {
                        "--from" => test.from = Some(number(arg, value()?)?),
                        "--to" => test.to = Some(number(arg, value()?)?),
                        "--cards" => {
                            let cards: usize = number(arg, value()?)?;
                            if !(1..=exposure_test::MOST).contains(&cards) {
                                bail!("--cards expects 1 to {}, got {cards}", exposure_test::MOST);
                            }
                            test.cards = Some(cards);
                        }
                        "--model" => test.model = Some(PathBuf::from(value()?)),
                        "--rerf" => test.plan = Some(exposure_test::Plan::Rerf),
                        _ => test.plan = Some(exposure_test::Plan::One),
                    }
                }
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
    slice_with(opts)
}

/// `amber exposure-test`: cards that show the time a resin wants, sliced
/// into a print file.
pub fn exposure_test(args: &[String]) -> Result<()> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{EXPOSURE_TEST_HELP}");
        return Ok(());
    }
    let opts = Options::parse_with(args, Some(TestOptions::default()))?;
    if let Some(path) = opts.inputs.first() {
        bail!(
            "an exposure test makes its own cards; leave out {}",
            path.display()
        );
    }
    for (given, flag) in [
        (opts.supports.is_some(), "--supports"),
        (opts.raft.is_some() || opts.raft_mm.is_some(), "--raft"),
        (opts.hollow.is_some(), "--hollow"),
        (opts.copies > 1, "--copies"),
        (opts.orient, "--orient"),
        (opts.variable_layers, "--variable-layers"),
    ] {
        if given {
            bail!("the cards print flat on the plate on even layers; leave out {flag}");
        }
    }
    slice_with(opts)
}

/// Slices the models or plate `opts` names, or makes the exposure test it
/// asks for, and writes the print file.
fn slice_with(opts: Options) -> Result<()> {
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
        let count = 1 + data.more.len();
        let pick = opts.plate.unwrap_or(1);
        if pick > count {
            bail!(
                "{} has {}, so there is no plate {pick}",
                path.display(),
                plural(count, "plate", "plates")
            );
        }
        let name = data
            .names
            .get(pick - 1)
            .cloned()
            .unwrap_or_else(|| format!("Plate {pick}"));
        if count > 1 {
            let other = if opts.plate.is_none() {
                " Pass --plate N for another."
            } else {
                ""
            };
            println!("Slicing {name}, plate {pick} of {count}.{other}");
        }
        match data.more.into_iter().nth(pick.wrapping_sub(2)) {
            Some(body) if pick > 1 => doc.load_plate(body.objects, body.supports, body.drains),
            _ => doc.load_plate(data.objects, data.supports, data.drains),
        }
    } else if opts.plate.is_some() {
        bail!("--plate picks a plate of an .amber project");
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
                    "Saved settings {}: {:.2} s, bottom {:.0} s.",
                    saved.name, settings.exposure_s, settings.bottom_exposure_s
                )
            } else {
                format!(
                    "Saved settings {} are for another printer ({}); check the times.",
                    saved.name, saved.machine_id
                )
            },
        );
        if let Some(layer) = opts.layer {
            settings.layer_mm = layer;
        }
    }
    if let Some(name) = &opts.resin {
        let resin = find_resin(name)?;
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
    apply_options(&opts, &mut settings);

    // The exposure test's cards, in place of models.
    let mut test_note = None;
    if let Some(test) = &opts.test {
        let early = opts
            .format
            .or_else(|| {
                opts.output
                    .as_ref()
                    .map(|path| formats::format_for_path(path, machine.default_format()))
            })
            .unwrap_or_else(|| machine.default_format());
        test_note = Some(place_test(test, &mut doc, machine, &settings, early)?);
    }

    let mut added = Vec::new();
    // Each file's models, which keep their places around each other.
    let mut groups = Vec::new();
    let mut all_fit = true;
    for path in &meshes {
        let ids = doc
            .import(path)
            .with_context(|| format!("could not open {}", path.display()))?;
        all_fit &= doc.center_group_on_plate(&ids, machine.size_x, machine.size_y);
        added.extend(ids.iter().copied());
        groups.push(ids);
    }
    for &id in &added {
        if opts.orient {
            // Turned for the supports it will get.
            if let Some(preset) = opts.supports {
                doc.selection = Selection::Object(id);
                doc.set_preset(preset);
            }
            let name = doc
                .object(id)
                .map(|obj| obj.name.clone())
                .unwrap_or_default();
            match doc.auto_orient(id) {
                Some(found) if found.turned => println!(
                    "Turned {name} for fewer supports: overhang {} → {} mm², low points {} → {}.",
                    grouped(found.before.overhang_mm2.round() as usize),
                    grouped(found.after.overhang_mm2.round() as usize),
                    found.before.low_points,
                    found.after.low_points
                ),
                Some(_) => println!("{name} is already the way up with the fewest supports."),
                None => {}
            }
            // Turned on its own, so it is set down on its own.
            doc.drop_object(id);
        }
        if let Some(wall) = opts.hollow.filter(|w| *w > 0.0)
            && let Some(obj) = doc.object_mut(id)
        {
            obj.hollow = true;
            obj.wall_mm = wall;
            if let Some(pattern) = opts.infill {
                obj.infill = pattern;
            }
            if let Some(step) = opts.infill_spacing {
                obj.infill_spacing_mm = step;
            }
        }
    }
    if !opts.orient {
        // Models of a file that touch are set down as one stack, so a
        // model the file stands on its own supports stays on them.
        for ids in &groups {
            doc.drop_stacks(ids);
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
    // A file's models keep their places around each other when they fit:
    // the parts of a 3MF, or a model and the supports it stands on.
    // Models from several files, copies, turned models and models joining
    // a plate are spread out instead.
    let spread = groups.len() > 1
        || opts.copies > 1
        || opts.orient
        || !all_fit
        || doc.objects.len() > added.len();
    if !opts.keep_place && spread && doc.objects.len() > 1 && !added.is_empty() {
        doc.auto_layout(machine.size_x, machine.size_y);
    }
    doc.layer_mm = settings.finest_layer_mm();
    doc.print = Some((machine, settings.clone()));
    if let Some(preset) = opts.supports {
        for &id in &added {
            doc.selection = Selection::Object(id);
            doc.set_preset(preset);
            doc.add_auto_supports();
        }
    }
    if opts.edge_fins {
        for &id in &added {
            let mut fin = doc
                .object(id)
                .map(|o| o.support.edge_fin)
                .unwrap_or_default();
            fin.enabled = true;
            doc.set_edge_fin(id, fin);
        }
    }
    apply_raft(&opts, &mut doc)?;
    // Drilled after the supports, so a hole goes up through a floor they
    // lift off the plate and steps aside from their tips.
    doc.plate_mm = Some(machine_plate(machine));
    if opts.hollow.is_some_and(|wall| wall > 0.0) {
        for id in doc.undrained_hollows() {
            let name = doc
                .object(id)
                .map(|obj| obj.name.clone())
                .unwrap_or_default();
            let Some(done) = doc.drain_lowest(id) else {
                continue;
            };
            match (done.spaces, done.holes) {
                (0, _) => {}
                (1, 1) => {
                    println!("Drained {name} through a hole at the lowest point of its hollow.")
                }
                (spaces, holes) if holes == spaces => println!(
                    "Drained {name} through {holes} holes, one at the lowest point of each space inside."
                ),
                (spaces, 0) => eprintln!(
                    "Could not drain {name}: {} no way in from outside.",
                    if spaces == 1 {
                        "its hollow has".to_string()
                    } else {
                        format!("none of its {spaces} spaces inside has")
                    }
                ),
                (spaces, holes) => eprintln!(
                    "Drained {holes} of the {spaces} spaces inside {name}; the rest have no way in from outside."
                ),
            }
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
    match doc.aside_groups().len() {
        0 => {}
        1 => eprintln!("1 model is set aside beside the plate and is not printed."),
        n => eprintln!("{n} models are set aside beside the plate and are not printed."),
    }
    if doc.objects.iter().any(|obj| obj.hollow) {
        eprintln!("{HOLLOW_RISK}");
    }

    // A mesh name writes the supported plate to share instead of slicing.
    if let Some(path) = &opts.output
        && let Some(ext) = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .filter(|e| ["stl", "obj", "3mf"].contains(&e.as_str()))
    {
        if target.is_some() {
            bail!("a printer prints a sliced file, not a .{ext}; leave out --send");
        }
        let (parts, notes) = doc.plate_parts();
        crate::mesh::save_parts(&parts, path)
            .with_context(|| format!("could not write {}", path.display()))?;
        for note in notes {
            println!("{note}");
        }
        let triangles: usize = parts.iter().map(|(_, m)| m.triangle_count()).sum();
        println!(
            "wrote {}  {}  {} triangles  {}",
            path.display(),
            plural(parts.len(), "part", "parts"),
            triangles,
            plural(doc.supports.len(), "support", "supports")
        );
        return Ok(());
    }
    let format = opts.format.unwrap_or_else(|| machine.default_format());
    let output = opts.output.clone().unwrap_or_else(|| {
        let first = meshes.first().or(plates.first()).copied();
        let stem = match &test_note {
            Some((plan, _)) => PathBuf::from(test_stem(*plan)),
            None => first.cloned().unwrap_or_else(|| PathBuf::from("print")),
        };
        stem.with_extension(machine.format_extension(format))
    });
    let format = match opts.format {
        Some(format) => format,
        None => formats::format_for_path(&output, machine.default_format()),
    };
    let output = with_suffix(output, machine.format_extension(format));
    if settings.variable_layers && !format.keeps_layer_heights() {
        let own = machine.default_format();
        if own.keeps_layer_heights() {
            bail!(
                "{} keeps one layer height for the whole print, so it cannot hold variable layers. Save as .{} for {}, or leave out --variable-layers.",
                format.label(),
                machine.format_extension(own),
                machine.name
            );
        }
        bail!(
            "{} reads {} files, which keep one layer height for the whole print, so it cannot print variable layers. Leave out --variable-layers.",
            machine.name,
            own.label()
        );
    }
    // Models with their own exposure need a file that cures a layer in
    // steps, even when they all share one time.
    if !doc.own_exposures(settings.exposure_s).is_empty() && !machine.stacks_exposures(format) {
        bail!("{}", formats::no_steps(machine, format));
    }
    let drains = doc.drain_inputs();
    let mut sliced =
        stack::slice_groups(doc.solid_groups(), &drains, machine, &settings, None, None)
            .map_err(|e| anyhow::anyhow!(e))?;
    // Vent the suction cups the slice found, then slice the vented plate.
    let mut vented = None;
    if opts.vent_cups && !sliced.cups.is_empty() {
        let floors: Vec<(glam::Vec3, f32)> = sliced
            .cups
            .iter()
            .map(|cup| (glam::Vec3::new(cup.x_mm, cup.y_mm, cup.z_mm), cup.top_mm))
            .collect();
        let made = doc.vent_floors(&floors);
        if made > 0 {
            let drains = doc.drain_inputs();
            sliced =
                stack::slice_groups(doc.solid_groups(), &drains, machine, &settings, None, None)
                    .map_err(|e| anyhow::anyhow!(e))?;
        }
        vented = Some((made, floors.len()));
    }
    formats::save_print(&output, &sliced, machine, &settings, format)
        .with_context(|| format!("could not write {}", output.display()))?;
    if let Some(note) = note {
        println!("{note}");
    }
    if let Some((plan, note)) = &test_note {
        println!("{note}");
        let stem = output.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        if *plan == exposure_test::Plan::Rerf && stem != test_stem(*plan) {
            println!(
                "The printer runs a RERF only from a file named {}.{}.",
                test_stem(*plan),
                machine.format_extension(format)
            );
        }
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
    if sliced.heights_vary() {
        let (thin, thick) = sliced.thickness_range();
        let top = sliced.layers.last().map_or(0.0, |l| l.z_top_mm);
        let even = (top / settings.layer_mm).ceil() as usize;
        println!(
            "Variable layers from {thin:.3} to {thick:.3} mm: {} layers, where {:.3} mm layers would take {even}.",
            sliced.layers.len(),
            settings.layer_mm
        );
    }
    println!(
        "wrote {}  {} layers  {:.2} ml  {} min  {}  {}",
        output.display(),
        sliced.layers.len(),
        sliced.cured_ml,
        sliced.seconds / 60,
        plural(doc.objects.len(), "model", "models"),
        plural(doc.supports.len(), "support", "supports")
    );
    if opts.verify && crate::open::can_open(&output) {
        let report = crate::verify::verify_file(&output, Some(machine));
        println!("{}", report.summary_line());
        for w in &report.warnings {
            eprintln!("verify warning: {w}");
        }
        if !report.ok {
            bail!(
                "hardware safety verification failed: {}",
                report.errors.join("; ")
            );
        }
    }
    let islands: Vec<(usize, &crate::slice::Island)> = sliced
        .layers
        .iter()
        .enumerate()
        .flat_map(|(i, layer)| layer.islands.iter().map(move |island| (i + 1, island)))
        .collect();
    if !islands.is_empty() {
        println!("{}", island_note(&islands, opts.supports.is_some()));
    }
    match vented {
        Some((0, all)) => println!(
            "Could not vent {}: there is no way in from outside.",
            if all == 1 {
                "the suction cup"
            } else {
                "the suction cups"
            }
        ),
        Some((made, all)) if made == all => println!(
            "Vented {} at {}.",
            plural(made, "suction cup", "suction cups"),
            if made == 1 {
                "its floor"
            } else {
                "their floors"
            }
        ),
        Some((made, all)) => println!(
            "Vented {made} of {all} suction cups at their floors; the rest have no way in from outside."
        ),
        None => {}
    }
    if !sliced.cups.is_empty() {
        let places: Vec<String> = sliced
            .cups
            .iter()
            .map(|cup| {
                format!(
                    "X {:.1}, Y {:.1} mm, {:.2} mm up",
                    cup.x_mm, cup.y_mm, cup.z_mm
                )
            })
            .collect();
        if vented.is_some() {
            println!("Left unvented: {}.", places.join("; "));
        } else {
            let which = if places.len() == 1 {
                "the suction cup"
            } else {
                "each suction cup"
            };
            println!(
                "Vent {which} through its floor at {}, or pass --vent-cups.",
                places.join("; ")
            );
        }
    }
    if let Some(target) = &target {
        network::send(target, &output, None, opts.print)?;
    }
    Ok(())
}

/// What the exposure test's file is called when no name is given.
fn test_stem(plan: exposure_test::Plan) -> &'static str {
    match plan {
        exposure_test::Plan::Rerf => "R_E_R_F",
        _ => "exposure-test",
    }
}

/// Puts the exposure test `test` asks for on the plate, for `format`
/// files. Returns how it prints and what to tell about it.
fn place_test(
    test: &TestOptions,
    doc: &mut Document,
    machine: Machine,
    settings: &PrintSettings,
    format: PrintFormat,
) -> Result<(exposure_test::Plan, String)> {
    use exposure_test::Plan;
    let anycubic = exposure_test::runs_rerf(machine);
    let wants_times = test.from.is_some() || test.to.is_some() || test.cards.is_some();
    let plan = test.plan.unwrap_or(if wants_times {
        Plan::Steps
    } else {
        exposure_test::plan_for(machine, format)
    });
    if plan == Plan::Steps
        && !machine.stacks_exposures(format)
        && formats::stacking_formats(machine).is_empty()
    {
        bail!(
            "{} reads no file that cures a layer in steps, so cards with their own times cannot print together. {}",
            machine.name,
            if anycubic {
                "Leave out --from, --to and --cards for its own RERF, or pass --one for one card at --exposure."
            } else {
                "Pass --one for one card at --exposure, and print one for each time."
            }
        );
    }
    if plan == Plan::Rerf && !anycubic {
        bail!(
            "a RERF is Anycubic's own test; {} cures every zone for the same time. Leave out --rerf.",
            machine.name
        );
    }
    if plan != Plan::Steps && (test.from.is_some() || test.to.is_some() || test.cards.is_some()) {
        bail!(
            "--from, --to and --cards are for cards cured for their own times; leave out --rerf and --one"
        );
    }
    let plate = [machine.size_x, machine.size_y];
    let (lo, hi) = exposure_test::range_round(settings.exposure_s);
    let from = test.from.unwrap_or(lo);
    let to = test.to.unwrap_or(hi);
    let range = crate::slice::stack::OWN_EXPOSURE_S;
    for time in [from, to] {
        if !range.contains(&time) {
            bail!(
                "a card's time goes from {} to {} s, got {time}",
                range.start(),
                range.end()
            );
        }
    }
    let cards = if test.model.is_some() {
        test.cards.unwrap_or(8).clamp(1, 8)
    } else {
        test.cards
            .unwrap_or_else(|| exposure_test::room_for(plate).clamp(1, 8))
    };
    let times = exposure_test::times(from, to, cards);
    let count = if let Some(path) = &test.model {
        let ids = doc
            .import(path)
            .with_context(|| format!("could not open {}", path.display()))?;
        let id = *ids
            .first()
            .with_context(|| format!("{} held no model", path.display()))?;
        match plan {
            Plan::Steps => {
                let spread = doc
                    .spread_on_rerf_with_times(
                        id,
                        machine.size_x,
                        machine.size_y,
                        machine.size_z,
                        &times,
                    )
                    .map_err(|e| anyhow!(e))?;
                spread.count as usize
            }
            Plan::Rerf => {
                let spread = doc
                    .spread_on_rerf(id, machine.size_x, machine.size_y, machine.size_z)
                    .map_err(|e| anyhow!(e))?;
                spread.count as usize
            }
            Plan::One => {
                doc.center_on_plate(id, machine.size_x, machine.size_y);
                doc.drop_object(id);
                1
            }
        }
    } else {
        let models =
            exposure_test::models(plan, &times, settings, plate).map_err(|e| anyhow!(e))?;
        let n = models.len();
        doc.add_models(models, true);
        n
    };
    let shown: Vec<String> = times
        .iter()
        .map(|&t| exposure_test::label(t, &times))
        .collect();
    let note = match plan {
        Plan::Steps => format!(
            "{count} cards, each cured for its own time: {}. The card that keeps the thin pins and fins and the narrow slits and holes has the time to use.",
            shown.join(", ")
        ),
        Plan::Rerf => format!(
            "{count} cards numbered by zone. The printer cures each zone a little longer than the last, from {:.2} s in zone 1, the front-left box; its screen or manual says the times.",
            settings.exposure_s
        ),
        Plan::One => format!(
            "One card at {:.2} s. Print it, then make another with a different --exposure.",
            settings.exposure_s
        ),
    };
    Ok((plan, note))
}

/// The resin a name or part of a name picks out.
fn find_resin(name: &str) -> Result<&'static resins::Resin> {
    resins::find_name(name)
        .or_else(|| {
            let lower = name.to_ascii_lowercase();
            let mut hits = resins::all_resins()
                .filter(|r| resins::label(r).to_ascii_lowercase().contains(&lower));
            let first = hits.next();
            first.filter(|_| hits.next().is_none())
        })
        .with_context(|| {
            format!("no single resin matches {name}. `amber resins {name}` lists the candidates.")
        })
}

/// Puts the times, trips and waits the options give into `s`.
fn apply_options(o: &Options, s: &mut PrintSettings) {
    let set = |value: Option<f32>, field: &mut f32| {
        if let Some(v) = value {
            *field = v;
        }
    };
    set(o.exposure, &mut s.exposure_s);
    set(o.bottom_exposure, &mut s.bottom_exposure_s);
    set(o.lift, &mut s.lift_mm);
    set(o.lift, &mut s.bottom_lift_mm);
    set(o.lift_speed, &mut s.lift_speed);
    set(o.lift_speed, &mut s.bottom_lift_speed);
    set(o.retract_speed, &mut s.retract_speed);
    set(o.retract_speed, &mut s.bottom_retract_speed);
    let staged = [o.peel, o.peel_speed, o.approach, o.approach_speed];
    if o.two_stage || staged.iter().any(Option::is_some) {
        s.set_two_stage(true);
    }
    for (value, normal, bottom) in [
        (o.peel, &mut s.peel_mm, &mut s.bottom_peel_mm),
        (o.peel_speed, &mut s.peel_speed, &mut s.bottom_peel_speed),
        (o.approach, &mut s.approach_mm, &mut s.bottom_approach_mm),
        (
            o.approach_speed,
            &mut s.approach_speed,
            &mut s.bottom_approach_speed,
        ),
    ] {
        set(value, normal);
        set(value, bottom);
    }
    if o.dynamic_lift || o.small_lift.is_some() || o.small_lift_speed.is_some() {
        s.dynamic_lift = true;
    }
    set(o.small_lift, &mut s.small_lift_mm);
    set(o.small_lift_speed, &mut s.small_lift_speed);
    let shaped = [o.min_layer, o.max_layer, o.layer_detail];
    if o.variable_layers || shaped.iter().any(Option::is_some) {
        s.variable_layers = true;
    }
    set(o.min_layer, &mut s.min_layer_mm);
    set(o.max_layer, &mut s.max_layer_mm);
    set(o.layer_detail, &mut s.layer_detail);
    set(o.cure_depth, &mut s.cure_depth_mm);
    set(o.light_off, &mut s.light_off_s);
    if let Some(n) = o.bottom_layers {
        s.bottom_layers = n;
    }
    if let Some(aa) = o.anti_alias {
        s.anti_alias = aa;
    }
    if o.aa_on_supports {
        s.aa_exclude_supports = false;
    }
    if let Some(n) = o.transition {
        s.transition_layers = n;
    }
}

/// `seconds` as "2 h 05 min" or "7 min".
fn hours(seconds: u32) -> String {
    let (h, m) = (seconds / 3600, (seconds / 60) % 60);
    if h > 0 {
        format!("{h} h {m:02} min")
    } else {
        format!("{m} min")
    }
}

/// A trip as people set it: how high, how fast up and how fast down, with
/// the slow parts of a two-stage trip.
fn trip_words(m: Move) -> String {
    let [(up1, v1), (up2, v2)] = m.lift_stages();
    let [(down1, d1), (down2, d2)] = m.retract_stages();
    if m.two_stage() {
        format!(
            "{:.2} mm: up {up1:.2} mm at {v1:.2} then {up2:.2} mm at {v2:.2} mm/s, down {down1:.2} mm at {d1:.2} then {down2:.2} mm at {d2:.2} mm/s",
            m.lift_mm
        )
    } else {
        format!(
            "{:.2} mm at {:.2} mm/s, down at {:.2} mm/s",
            m.lift_mm, m.lift_speed, m.retract_speed
        )
    }
}

pub fn info(args: &[String]) -> Result<()> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{PRINT_FILE_HELP}");
        return Ok(());
    }
    let every_layer = args.iter().any(|a| a == "--layers");
    let paths: Vec<&String> = args.iter().filter(|a| *a != "--layers").collect();
    if let Some(flag) = paths.iter().find(|a| a.starts_with('-') && a.len() > 1) {
        bail!("unknown option {flag}");
    }
    if paths.is_empty() {
        bail!("name a print file.\n\n{PRINT_FILE_HELP}");
    }
    for (n, path) in paths.iter().enumerate() {
        if n > 0 && !emit("") {
            break;
        }
        let file = crate::open::open(std::path::Path::new(path))?;
        if !describe_print(path, &file, every_layer) {
            break;
        }
    }
    Ok(())
}

/// Writes what `amber info` tells about a file; false once stdout is gone.
fn describe_print(path: &str, file: &crate::open::PrintFile, every_layer: bool) -> bool {
    let s = &file.settings;
    let slice = &file.slice;
    let machine = crate::open::machine_for(file);
    let [sx, sy, sz] = file.size_mm;
    let (w, h) = (slice.width, slice.height);
    let (px, py) = (sx / w as f32, sy / h as f32);
    let pixel_mm2 = px as f64 * py as f64;
    let count = slice.layers.len();
    let top = slice.layers.last().map_or(0.0, |l| l.z_top_mm);
    let own_times = slice
        .layers
        .iter()
        .filter(|l| (l.exposure_s - s.exposure_at(l.index, l.thickness_mm)).abs() > 1e-3)
        .count();
    let own_trips = slice
        .layers
        .iter()
        .filter(|l| l.motion != s.layer_move(l.index).canonical())
        .count();
    let named = if file.printer.is_empty() {
        "not named".to_string()
    } else {
        file.printer.clone()
    };
    let printer = if machine.id == "opened-print-file" {
        format!("{named} (no printer in Amber's list has this screen)")
    } else {
        format!(
            "{named} (Amber saves it for {}, {})",
            machine.name, machine.id
        )
    };
    let mut lines = vec![
        format!("{path}: {}", file.kind),
        format!("  printer     {printer}"),
        format!(
            "  screen      {w} × {h} px, {sx:.2} × {sy:.2} mm, {:.1} × {:.1} µm pixels, {sz:.0} mm high",
            px * 1000.0,
            py * 1000.0
        ),
        if slice.stacks_exposures() {
            let heights = 1 + slice
                .layers
                .windows(2)
                .filter(|w| (w[1].z_top_mm - w[0].z_top_mm).abs() >= 1e-5)
                .count();
            format!(
                "  layers      {heights} of {:.3} mm, {top:.2} mm high, cured in {count} steps for models with their own exposure",
                s.layer_mm
            )
        } else if slice.heights_vary() {
            let (thin, thick) = slice.thickness_range();
            format!(
                "  layers      {count} of {thin:.3} to {thick:.3} mm (variable; {:.3} mm at the bottom), {top:.2} mm high",
                s.layer_mm
            )
        } else {
            format!(
                "  layers      {count} of {:.3} mm, {top:.2} mm high",
                s.layer_mm
            )
        },
        format!(
            "  exposure    {:.2} s; bottom {:.1} s for {}{}",
            s.exposure_s,
            s.bottom_exposure_s,
            plural(s.bottom_layers as usize, "layer", "layers"),
            if s.transition_layers > 0 {
                format!(
                    ", then {}",
                    plural(
                        s.transition_layers as usize,
                        "transition layer",
                        "transition layers"
                    )
                )
            } else {
                String::new()
            }
        ),
        format!(
            "  waits       light off {:.1} s, rest before cure {:.1} s, after lift {:.1} s",
            s.light_off_s, s.rest_before_s, s.rest_after_lift_s
        ),
        format!("  bottom lift {}", trip_words(s.layer_move(0))),
        format!(
            "  lift        {}",
            trip_words(s.layer_move(s.bottom_layers.max(1)))
        ),
    ];
    if own_times > 0 {
        lines.push(format!(
            "  own times   {own_times} layers keep an exposure of their own"
        ));
    }
    if own_trips > 0 {
        lines.push(format!(
            "  own lifts   {own_trips} layers keep a lift of their own"
        ));
    }
    lines.push(format!(
        "  anti-alias  {}",
        match s.anti_alias {
            0 | 1 => "off".to_string(),
            n => format!("{n}×"),
        }
    ));
    let resin = if s.resin.is_empty() {
        String::new()
    } else {
        format!("{}; ", s.resin)
    };
    lines.push(format!(
        "  resin       {resin}{:.2} ml, about {:.1} g",
        slice.cured_ml, slice.weight_g
    ));
    lines.push(format!("  print time  about {}", hours(slice.seconds)));
    for warning in &slice.warnings {
        lines.push(format!("  note        {warning}"));
    }
    for line in &lines {
        if !emit(line) {
            return false;
        }
    }
    if every_layer {
        // A thickness column when the layers are not all one.
        let varies = slice.heights_vary();
        let header = if varies {
            "  layer    top mm  thick mm  exposure s  area mm²  lift"
        } else {
            "  layer    top mm  exposure s  area mm²  lift"
        };
        if !emit(header) {
            return false;
        }
        for layer in &slice.layers {
            let thick = if varies {
                format!("  {:>8.3}", layer.thickness_mm)
            } else {
                String::new()
            };
            let line = format!(
                "  {:>5}  {:>8.3}{thick}  {:>10.2}  {:>8.1}  {}",
                layer.index + 1,
                layer.z_top_mm,
                layer.exposure_s,
                layer.coverage * pixel_mm2,
                trip_words(layer.motion)
            );
            if !emit(&line) {
                return false;
            }
        }
    }
    true
}

pub fn convert(args: &[String]) -> Result<()> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{PRINT_FILE_HELP}");
        return Ok(());
    }
    let opts = Options::parse(args)?;
    let slicing_only = [
        (opts.layer.is_some(), "--layer"),
        (opts.variable_layers, "--variable-layers"),
        (opts.min_layer.is_some(), "--min-layer"),
        (opts.max_layer.is_some(), "--max-layer"),
        (opts.layer_detail.is_some(), "--layer-detail"),
        (opts.infill.is_some(), "--infill"),
        (opts.anti_alias.is_some(), "--anti-alias"),
        (opts.supports.is_some(), "--supports"),
        (opts.raft.is_some() || opts.no_raft, "--raft"),
        (opts.raft_mm.is_some(), "--raft-thickness"),
        (opts.raft_oversize.is_some(), "--raft-oversize"),
        (opts.raft_angle.is_some(), "--raft-angle"),
        (opts.hollow.is_some(), "--hollow"),
        (opts.orient, "--orient"),
        (opts.vent_cups, "--vent-cups"),
        (opts.copies > 1, "--copies"),
        (opts.keep_place, "--keep-place"),
        (opts.plate.is_some(), "--plate"),
        (opts.saved.is_some(), "--settings"),
    ];
    if let Some((_, flag)) = slicing_only.iter().find(|(on, _)| *on) {
        bail!(
            "{flag} changes how a model is sliced, and a print file's layers are already drawn. Slice the model again with `amber slice` for that."
        );
    }
    let [input] = opts.inputs.as_slice() else {
        bail!("name one print file to convert.\n\n{PRINT_FILE_HELP}");
    };
    if opts.print && opts.send.is_none() {
        bail!("--print goes with --send PRINTER");
    }
    let target = match &opts.send {
        Some(word) => Some(network::reach(word, None, None, None)?),
        None => None,
    };
    let mut file = crate::open::open(input)?;
    let source = crate::open::machine_for(&file);
    let chosen = opts.printer.clone().or_else(|| {
        target
            .as_ref()
            .map(|p| p.machine.clone())
            .filter(|m| !m.is_empty())
    });
    let machine =
        match &chosen {
            Some(id) => Machine::from_profile(catalog::find(id).with_context(|| {
                format!("unknown printer {id}. `amber printers` lists the ids.")
            })?),
            None => source,
        };
    let count = file.slice.layers.len();
    let before = file.settings.clone();
    let mut settings = before.clone();
    let mut note = None;
    if let Some(name) = &opts.resin {
        let resin = find_resin(name)?;
        let layer_mm = settings.layer_mm;
        note = Some(match settings.follow_resin(resin, machine.id) {
            Some(row) => format!(
                "{} on {}: {:.2} s, bottom {:.0} s × {} layers ({})",
                resins::label(resin),
                machine.name,
                row.exposure_s,
                row.bottom_exposure_s,
                row.bottom_layers,
                row.source
            ),
            None => format!(
                "No published times for {} on {}; the file's times stay.",
                resins::label(resin),
                machine.name
            ),
        });
        // The layers are drawn: their height stays whatever the table says.
        settings.layer_mm = layer_mm;
    }
    apply_options(&opts, &mut settings);
    if crate::open::times_differ(&before, &settings, count) {
        file.slice.apply_exposures(&settings);
    }
    if crate::open::trips_differ(&before, &settings, count) {
        file.slice.apply_moves(&settings);
    }
    if !crate::open::same_screen(source, machine)
        || file.slice.width != machine.res_x
        || file.slice.height != machine.res_y
    {
        file.slice = crate::open::refit(&file.slice, source, machine);
        println!(
            "Redrew the layers for {}'s {} × {} screen, keeping their size.",
            machine.name, machine.res_x, machine.res_y
        );
    }
    file.slice.weight_g = file.slice.cured_ml * settings.density_g_ml;
    file.slice.seconds = crate::open::estimate_seconds(&file.slice, &settings);

    let keep = (chosen.is_none() && machine.reads_format(file.format)).then_some(file.format);
    let format = opts
        .format
        .or(keep)
        .unwrap_or_else(|| machine.default_format());
    let output = opts.output.clone().unwrap_or_else(|| {
        let ext = if keep == Some(format) && !file.extension.is_empty() {
            file.extension.clone()
        } else {
            machine.format_extension(format).to_string()
        };
        let plain = input.with_extension(&ext);
        if plain == *input {
            let stem = input
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("print");
            input.with_file_name(format!("{stem}-amber.{ext}"))
        } else {
            plain
        }
    });
    let format = match opts.format {
        Some(format) => format,
        None => formats::format_for_path(&output, format),
    };
    let output = with_suffix(output, machine.format_extension(format));
    formats::save_print(&output, &file.slice, machine, &settings, format)
        .with_context(|| format!("could not write {}", output.display()))?;
    if let Some(note) = note {
        println!("{note}");
    }
    if !machine.reads_format(format) {
        println!("{}", formats::describe(machine, format));
    }
    for warning in &file.slice.warnings {
        println!("{warning}");
    }
    println!(
        "wrote {}  {} layers  {:.2} ml  {}  for {}",
        output.display(),
        count,
        file.slice.cured_ml,
        hours(file.slice.seconds),
        machine.name
    );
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
            "  (custom)"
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
                        .filter(|mm| mm.is_finite())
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

/// Printed when a hollow model is sliced: hollowing and infill leave an
/// inside that is very hard to cure, so solid is the safer print.
pub(crate) const HOLLOW_RISK: &str = "Hollowing and infill are not recommended: the inside of a hollow part is very hard to cure. Print solid where you can; hollow at your own risk.";

/// A count and its noun: "1 tip", "3 tips".
/// What to say about islands left after slicing: how many, where the first
/// few start (layer numbers count from 1), and what to do about them.
fn island_note(islands: &[(usize, &crate::slice::Island)], supported: bool) -> String {
    let start = if islands.len() == 1 {
        "1 island starts in mid-air".to_string()
    } else {
        format!("{} islands start in mid-air", islands.len())
    };
    let places: Vec<String> = islands
        .iter()
        .take(3)
        .map(|(layer, island)| {
            format!(
                "layer {layer} at X {:.1}, Y {:.1} mm, {:.2} mm up",
                island.x_mm, island.y_mm, island.z_mm
            )
        })
        .collect();
    let more = match islands.len() {
        n if n > 3 => format!(" and {} more", n - 3),
        _ => String::new(),
    };
    let advice = if supported {
        "Open the model in the window, slice it and press Support sliced islands to add tips there."
    } else {
        "Pass --supports medium, or press Support sliced islands in the window."
    };
    format!("{start}: {}{more}. {advice}", places.join("; "))
}

pub(crate) fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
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
    fill: bool,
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
            fill: false,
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
                "--fill" if repairing => opts.fill = true,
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
    let output = with_suffix(output, "stl");
    let before = mesh.triangle_count();
    let (out, said) = if opts.solid {
        let mut out =
            rebuild_solid(&mesh, opts.settings.detail, None).map_err(anyhow::Error::msg)?;
        let mut said = format!(
            "Rebuilt as one solid on a {}-step grid",
            opts.settings.detail
        );
        if opts.fill {
            let (solid, filled) = fix(&out, Fix::Cavities, &opts.settings);
            if filled.filled_hollows > 0 {
                out = solid;
                said = format!("{said}, then {}", filled.summary().to_lowercase());
            }
        }
        (out, said)
    } else {
        let (mut fixed, mut done) = fix(&mesh, Fix::All, &opts.settings);
        if opts.fill {
            let (solid, filled) = fix(&fixed, Fix::Cavities, &opts.settings);
            if filled.filled_hollows > 0 {
                fixed = solid;
                done.filled_hollows = filled.filled_hollows;
                done.removed_hidden += filled.removed_hidden;
            }
        }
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
/// Fetches Amber's drawing model into its `ai` folder, a line at a time.
fn fetch_drawing_model() -> Result<()> {
    use crate::ai::{self, kit};
    let folder = ai::folder().context("there is no folder for Amber's files on this system")?;
    let progress = kit::Shared::default();
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (watch, finished) = (
        std::sync::Arc::clone(&progress),
        std::sync::Arc::clone(&done),
    );
    let reporter = std::thread::spawn(move || {
        let mut last = (String::new(), u64::MAX);
        while !finished.load(std::sync::atomic::Ordering::Relaxed) {
            if let Ok(p) = watch.lock().map(|p| p.clone()) {
                // A line for each new file and each tenth of the way.
                let tenth = p.done * 10 / p.of.max(1);
                if !p.what.is_empty() && (p.what.clone(), tenth) != last {
                    eprintln!(
                        "{:5.1} of {:.1} GB  {}",
                        p.done as f64 / 1e9,
                        p.of as f64 / 1e9,
                        p.what
                    );
                    last = (p.what, tenth);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    });
    let answer = kit::fetch(&folder, &progress, &crate::csg::CancelToken::new());
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = reporter.join();
    let model = answer.map_err(|err| anyhow::anyhow!(err))?;
    println!(
        "Drawing model ready in {}",
        model.parent().unwrap_or(&model).display()
    );
    Ok(())
}

/// `amber case`: a soft TPU block with a pocket for each mini.
pub fn case(args: &[String]) -> Result<()> {
    use crate::case::{
        self, BaseFit, BlockSizeMode, GlobalParams, LabelStyle, NamedPreset, RetentionLevel,
    };
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{CASE_HELP}");
        return Ok(());
    }
    let size = |flag: &str, text: &str| -> Result<[f32; 3]> {
        let parts: Vec<f32> = text
            .split(['x', 'X', '×'])
            .map(|part| number(flag, part))
            .collect::<Result<_>>()?;
        <[f32; 3]>::try_from(parts)
            .ok()
            .filter(|p| p.iter().all(|v| *v > 0.0))
            .with_context(|| {
                format!("{flag} takes length x width x height in mm, such as 120x80x40")
            })
    };
    // The preset first, so the other options change it wherever it stands.
    let mut params = GlobalParams::default();
    if let Some(at) = args.iter().position(|a| a == "--preset") {
        let name = args.get(at + 1).context("--preset needs a value")?;
        let wanted = name.to_ascii_lowercase();
        params = NamedPreset::built_ins()
            .into_iter()
            .find(|p| p.name.to_ascii_lowercase().starts_with(&wanted))
            .with_context(|| {
                format!("no preset called {name} · try everyday, display, travel or simple")
            })?
            .params;
    }
    let (mut inputs, mut output, mut plan) = (Vec::new(), None, None);
    let (mut lay, mut keep_place) = (false, false);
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
            "--plan" => plan = Some(with_suffix(PathBuf::from(value()?), "png")),
            "--preset" => {
                value()?;
            }
            "--lay" => lay = true,
            "--keep-place" => keep_place = true,
            "--fit" => params.conformity_pct = number(arg, value()?)?,
            "--clearance" => params.clearance_mm = number(arg, value()?)?,
            "--bumps" => {
                params.retention_level = match value()? {
                    "off" => RetentionLevel::Off,
                    "light" => RetentionLevel::Light,
                    "normal" => RetentionLevel::Normal,
                    "firm" => RetentionLevel::Firm,
                    other => bail!("--bumps takes off, light, normal or firm, not {other}"),
                }
            }
            "--base" => {
                params.base_fit = match value()? {
                    "loose" => BaseFit::Loose,
                    "snug" => BaseFit::Snug,
                    "tight" => BaseFit::Friction,
                    other => bail!("--base takes loose, snug or tight, not {other}"),
                }
            }
            "--scoops" => params.finger_notches = number(arg, value()?)?,
            "--walls" => params.side_margin_mm = number(arg, value()?)?,
            "--between" => params.wall_between_voids_mm = number(arg, value()?)?,
            "--floor" => params.floor_thickness_mm = number(arg, value()?)?,
            "--size" => {
                let [length_mm, width_mm, height_mm] = size(arg, value()?)?;
                params.block_size_mode = BlockSizeMode::Fixed {
                    length_mm,
                    width_mm,
                    height_mm,
                };
            }
            "--box" => {
                let [inside_length_mm, inside_width_mm, inside_height_mm] = size(arg, value()?)?;
                params.block_size_mode = BlockSizeMode::MatchContainer {
                    inside_length_mm,
                    inside_width_mm,
                    inside_height_mm,
                    fit_tolerance_mm: -0.5,
                };
            }
            "--label" => {
                params.addons.labels.side_label = Some(value()?.to_string());
                params.addons.labels.style = LabelStyle::Debossed;
            }
            "--magnets" => params.addons.magnet_pockets = Some(Default::default()),
            flag if flag.starts_with('-') && flag.len() > 1 => bail!("unknown option {flag}"),
            file => inputs.push(PathBuf::from(file)),
        }
        i += 1;
    }
    let is_project = |p: &PathBuf| {
        p.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("json"))
    };
    if inputs.iter().any(is_project) {
        let [project] = inputs.as_slice() else {
            bail!("a saved project goes on its own: amber case project.json -o folder");
        };
        let folder = output.unwrap_or_else(|| project.with_extension(""));
        let cases = case::run_headless(project, Some(&folder), plan.is_some(), None)?;
        for made in &cases {
            print_case(made, &[]);
        }
        println!("Saved in {}", folder.display());
        return Ok(());
    }
    if inputs.is_empty() {
        bail!("name the models to case.\n\n{CASE_HELP}");
    }
    let output = with_suffix(output.unwrap_or_else(|| PathBuf::from("case")), "3mf");
    let (mut layer, mut meshes) = (
        case::CaseLayer {
            name: "Carrying case".into(),
            params,
            miniatures: Vec::new(),
        },
        std::collections::BTreeMap::new(),
    );
    let mut names = Vec::new();
    for (k, path) in inputs.iter().enumerate() {
        let loaded = case::import_miniature(path)?;
        let name = path.file_stem().map_or_else(
            || format!("Mini {}", k + 1),
            |s| s.to_string_lossy().into_owned(),
        );
        if let Some(warning) = &loaded.unit_warning {
            eprintln!("{name}: {}", warning.message);
        }
        let mut transform = case::Transform3D::default();
        if lay {
            transform.rotation_deg = case::lay_flat_face_up(&loaded.mesh);
        }
        let id = k as u64 + 1;
        layer.miniatures.push(case::MiniatureEntry {
            id,
            name: name.clone(),
            source_path: Some(path.clone()),
            transform,
            overrides: case::MiniOverrides::default(),
            paint_zones: Vec::new(),
            custom_notches: Vec::new(),
            detected_base: None,
        });
        meshes.insert(id, loaded.mesh);
        names.push(name);
    }
    if !keep_place && layer.miniatures.len() > 1 {
        case::auto_arrange(&mut layer, &meshes, case::ArrangeOptions::default())?;
    }
    let made = case::generate_layer(&layer, &meshes, None, None, None, None)?;
    print_case(&made, &names);
    case::export_case_mesh(&made, "Carrying case", &output)?;
    println!("Saved {}", output.display());
    if let Some(plan) = plan {
        case::export_layout_sheet_png(&made, &plan)?;
        println!("Saved {}", plan.display());
    }
    Ok(())
}

/// What a case came out as: its size, its pockets, and anything to mind.
fn print_case(made: &crate::case::CaseOutput, names: &[String]) {
    let [x, y, z] = made.block_dims_mm;
    println!(
        "{x:.1} x {y:.1} x {z:.1} mm, {:.0} g of TPU if printed solid",
        made.material.mass_g
    );
    for (i, pocket) in made.pockets.iter().enumerate() {
        println!(
            "  {} {}: {:.0} mm deep, {}, {}",
            i + 1,
            names
                .get(i)
                .map_or(pocket.mini_name.as_str(), String::as_str),
            pocket.pocket_depth_mm,
            plural(pocket.retention_features.len(), "bump", "bumps"),
            plural(pocket.notches.len(), "finger scoop", "finger scoops"),
        );
    }
    for issue in &made.report.issues {
        println!("  {}", issue.message);
    }
}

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
    let mut get_model = false;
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
            "--get-model" => get_model = true,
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
    if get_model {
        fetch_drawing_model()?;
    }
    let words = words.join(" ");
    if words.trim().is_empty() {
        if get_model {
            return Ok(());
        }
        bail!("describe the texture.\n\n{TEXTURE_HELP}");
    }
    let output = with_suffix(
        output.unwrap_or_else(|| PathBuf::from(file_name_for(&words))),
        "png",
    );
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

const LITHOPHANE_HELP: &str = "\
amber lithophane <picture>... [options]    make a lithophane: a picture that
                                           shows when lit from behind, as a
                                           plate, a curved photo, a lamp, a
                                           box or a globe, saved as an STL
                                           standing the way it prints best.
                                           A prism or cube takes a picture a
                                           side, in the order given
  -o, --output FILE        where to write, .stl or .obj (default: the first
                           picture's name with -lithophane added); a cube's
                           lid goes beside it with -lid added
  --preset NAME            start from a ready-made design: {PRESETS}
  --shape NAME             {SHAPES}
                           (default flat); each starts from its own design:
                           a cube is a light box with a floor, a lid and a
                           lamp socket in its back
  --preview FILE           also save how it looks lit from behind, as a PNG

  Size, in millimetres; frames and rims included
  --width MM               a flat or curved plate's width; curved, round
                           the outside (default 100)
  --height MM              its height (default: follows the picture)
  --outline NAME           a plate's outline: {OUTLINES}
  --corner MM              rounds a rectangle's corners
  --points N, --inner N    a star's points, and how far out its inner
                           corners are, from 0.1 to 0.95 (default 5, 0.45)
  --curve DEG              how far a curved plate bends round (default 120)
  --diameter MM            a cylinder's or a globe's outside diameter
  --bottom MM, --top MM    a lampshade's outside diameter at each end, as
                           it stands in use
  --sides N, --side MM     a prism's sides, 3 to 12, and the width of each
  --cube WxD               a cube's width and depth (default 100x100)
  --panorama               one picture all the way round a prism or cube
  --lid, --no-lid          a lid for the cube, printed beside it (a cube
                           has one unless --no-lid)
  --lid-picture FILE       a picture of its own on the lid (otherwise the
                           lid takes the first picture); a light box takes
                           pictures for its front, right and left side,
                           and a fourth for the lid
  --lid-turn N, --lid-crop X,Y   turn or crop the lid's picture
  --lid-fit MM             room above and below the lid in its groove
                           (default 0.4)
  --opening MM             a globe's opening underneath (default 60)
  --globe-top NAME         {TOPS} (default vent)
  --vent MM                the vent hole at a globe's top (default 8)
  --band                   a globe's picture as a band round the middle,
                           not over the whole ball

  Relief and picture
  --thinnest MM            where the picture is white (default 0.8)
  --thickest MM            where it is black (default 3)
  --detail MM              distance between samples (default 0.15)
  --negative               thick where the picture is light
  --relief-outside         the relief outside, the smooth side to the light
                           (every shape's own design but the cube's)
  --relief-inside          the relief toward the light, smooth outside (a
                           cube's own design)
  --brightness N, --contrast N   from -1 to 1
  --gamma N                above 1 lightens the middle grays
  --auto-levels            stretch the picture to black and white
  --mirror                 flip left for right
  --turn N                 quarter turns clockwise
  --turns N,N,...          more quarter turns for each side's picture, in
                           order round the prism or cube
  --crop X,Y               which part shows when filling cuts some off:
                           -1 to 1 left to right, and bottom to top
  --fit NAME               fill, fit or stretch, when the picture is another
                           shape than its space (default fill)
  --repeat N               times the picture goes round a lamp or globe

  Frame
  --frame MM               a plate's border, or a lamp's rims (default 5;
                           8 round a cube's sides)
  --frame-thickness MM     (default 3)
  --frame-style NAME       {FRAMES}
  --raise MM               how far a raised frame stands out (default 1)
  --no-bevel               a square step from the frame to the picture
                           instead of a 45° bevel

  Plates
  --stand foot|none        a foot to stand on
  --foot DxH               its depth and height (default 30x6)
  --hanger NAME            {HANGERS}
  --hanger-size MM         across the hole or the loop's inside; also a
                           globe's loop (default 5)
  --light-box              a box behind a flat plate that holds a light,
                           printed beside it; the plate presses into it
  --box-depth MM           room for the light behind the plate (default 25)
  --box-wall MM            the box's walls and back (default 2)
  --box-fit MM             room round the plate in the box (default 0.3)
  --cord MM                a hole for the cord in the right side, by the
                           back, 0 for none
                           (default 6)
  --keyhole                a keyhole high in the back to hang it on a screw
  --no-foot                no flat foot under a box with a round bottom

  Lamps
  --fitting NAME           open, light (a base holding a light) or socket
                           (a ring for a lamp holder) (default open)
  --light NAME             tealight, puck, or WxH for your own light
  --clearance MM           room round the light (default 1)
  --base MM                the light base's height (default: the light's)
  --rim MM                 how far the base reaches past the lamp (default 2)
  --socket NAME            {SOCKETS}, or the hole's diameter
  --hanging                the lamp hangs from its socket: it prints upside
                           down with its pictures turned to match
  --ring MM, --ring-thickness MM   the socket ring (default 6 and 3)
  --spokes N, --spoke MM   spokes from the ring to the wall; 0 makes a
                           solid plate (default 3 of 6 mm)
  --notch WxH              a notch at the back for a cord
  --no-vents               leaves out the small vents where lamps, globes
                           and boxes meet the bed (they keep the inside
                           from pulling like a suction cup as it prints)
  --light-back             a cube's light comes in through its back wall:
                           a hole for the socket, a doorway for a light, or
                           the whole back open; the floor is closed (a
                           cube's own design)
  --light-under            a cube open underneath, over its light, like a
                           lamp, with a picture on the back too
  --bulb DxL               the bulb's width and how far it reaches in, to
                           check it fits a cube lit from the back";

/// Two sizes written as `20x30`.
fn two_sizes(flag: &str, value: &str) -> Result<[f32; 2]> {
    let parts: Vec<&str> = value.split(['x', 'X', '×', ',']).collect();
    match parts.as_slice() {
        [a, b] => Ok([number(flag, a)?, number(flag, b)?]),
        _ => bail!("{flag} expects two sizes such as 20x30, got {value}"),
    }
}

/// What `amber lithophane` was asked for.
#[derive(Debug, Default)]
struct LithoJob {
    pictures: Vec<PathBuf>,
    lid: Option<PathBuf>,
    output: Option<PathBuf>,
    preview: Option<PathBuf>,
    settings: crate::litho::Litho,
}

impl LithoJob {
    fn parse(args: &[String]) -> Result<LithoJob> {
        use crate::litho::{
            Fit, Fitting, FrameStyle, Hanger, Light, Litho, Outline, Shape, Socket, Stand, Top,
        };
        fn named<T>(flag: &str, value: &str, found: Option<T>, names: &str) -> Result<T> {
            found.with_context(|| format!("{flag} takes one of {names}, not {value}"))
        }
        let mut job = LithoJob::default();
        // A design first, whatever the order: the other flags change it.
        // A shape alone starts from its own design, as picking it in the
        // window does: a cube is a light box.
        if let Some(at) = args.iter().position(|a| a == "--preset") {
            let name = args.get(at + 1).context("--preset needs a value")?;
            let names = Litho::PRESETS.map(|(n, _)| n).join(", ");
            job.settings = named("--preset", name, Litho::preset(name), &names)?;
        } else {
            let shape = match args.iter().position(|a| a == "--shape") {
                Some(at) => {
                    let name = args.get(at + 1).context("--shape needs a value")?;
                    named("--shape", name, Shape::from_name(name), &Shape::names())?
                }
                None => Shape::Flat,
            };
            job.settings = Litho::for_shape(shape, &job.settings);
        }
        let s = &mut job.settings;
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
                "-o" | "--output" => job.output = Some(PathBuf::from(value()?)),
                "--preview" => job.preview = Some(PathBuf::from(value()?)),
                "--preset" => {
                    value()?;
                }
                "--shape" => {
                    let v = value()?;
                    s.shape = named(arg, v, Shape::from_name(v), &Shape::names())?;
                }
                "--width" => s.width_mm = number(arg, value()?)?,
                "--height" => s.height_mm = number(arg, value()?)?,
                "--outline" => {
                    let v = value()?;
                    let names = Outline::ALL.map(|o| o.name()).join(", ");
                    s.outline = named(arg, v, Outline::from_name(v), &names)?;
                }
                "--corner" => s.corner_mm = number(arg, value()?)?,
                "--points" => s.star_points = number(arg, value()?)?,
                "--inner" => s.star_inner = number(arg, value()?)?,
                "--curve" => s.curve_deg = number(arg, value()?)?,
                "--diameter" => {
                    let d = number(arg, value()?)?;
                    s.diameter_mm = d;
                    s.globe_mm = d;
                }
                "--bottom" => s.bottom_mm = number(arg, value()?)?,
                "--top" => s.top_mm = number(arg, value()?)?,
                "--sides" => s.sides = number(arg, value()?)?,
                "--side" => s.side_mm = number(arg, value()?)?,
                "--cube" => s.cube_mm = two_sizes(arg, value()?)?,
                "--panorama" => s.panorama = true,
                "--lid" => s.lid = true,
                "--no-lid" => s.lid = false,
                "--lid-picture" => {
                    job.lid = Some(PathBuf::from(value()?));
                    s.lid = true;
                }
                "--opening" => s.opening_mm = number(arg, value()?)?,
                "--globe-top" => {
                    let v = value()?;
                    s.top = named(arg, v, Top::from_name(v), &Top::names())?;
                }
                "--vent" => s.vent_mm = number(arg, value()?)?,
                "--band" => s.whole_sphere = false,
                "--thinnest" => s.thinnest_mm = number(arg, value()?)?,
                "--thickest" => s.thickest_mm = number(arg, value()?)?,
                "--detail" => s.step_mm = number(arg, value()?)?,
                "--negative" => s.negative = true,
                "--relief-outside" => s.relief_outside = true,
                "--relief-inside" => s.relief_outside = false,
                "--brightness" => s.tone.brightness = number(arg, value()?)?,
                "--contrast" => s.tone.contrast = number(arg, value()?)?,
                "--gamma" => s.tone.gamma = number(arg, value()?)?,
                "--auto-levels" => s.tone.auto_levels = true,
                "--mirror" => s.tone.mirror = true,
                "--turn" => s.tone.turn = (number::<u32>(arg, value()?)? % 4) as u8,
                "--turns" => {
                    let v = value()?;
                    s.turns = v
                        .split(',')
                        .map(|t| number::<u32>(arg, t.trim()).map(|t| (t % 4) as u8))
                        .collect::<Result<_>>()?;
                }
                "--crop" => s.crops = vec![two_sizes(arg, value()?)?; 12],
                "--lid-turn" => s.lid_turn = (number::<u32>(arg, value()?)? % 4) as u8,
                "--lid-crop" => s.lid_crop = two_sizes(arg, value()?)?,
                "--lid-fit" => s.lid_fit_mm = number(arg, value()?)?,
                "--light-back" => s.light_back = true,
                "--light-under" => s.light_back = false,
                "--bulb" => s.bulb_mm = two_sizes(arg, value()?)?,
                "--light-box" => s.light_box = true,
                "--box-depth" => {
                    s.box_depth_mm = number(arg, value()?)?;
                    s.light_box = true;
                }
                "--box-wall" => s.box_wall_mm = number(arg, value()?)?,
                "--box-fit" => s.box_fit_mm = number(arg, value()?)?,
                "--cord" => s.cord_mm = number(arg, value()?)?,
                "--keyhole" => s.keyhole = true,
                "--no-foot" => s.box_foot = false,
                "--fit" => {
                    let v = value()?;
                    s.fit = named(arg, v, Fit::from_name(v), &Fit::names())?;
                }
                "--repeat" => s.repeat = number(arg, value()?)?,
                "--frame" => s.frame_mm = number(arg, value()?)?,
                "--frame-thickness" => s.frame_thick_mm = number(arg, value()?)?,
                "--frame-style" => {
                    let v = value()?;
                    s.frame_style = named(arg, v, FrameStyle::from_name(v), &FrameStyle::names())?;
                }
                "--raise" => s.raise_mm = number(arg, value()?)?,
                "--no-bevel" => s.bevel = false,
                "--stand" => {
                    let v = value()?;
                    s.stand = named(arg, v, Stand::from_name(v), &Stand::names())?;
                }
                "--foot" => {
                    s.stand_mm = two_sizes(arg, value()?)?;
                    s.stand = Stand::Foot;
                }
                "--hanger" => {
                    let v = value()?;
                    s.hanger = named(arg, v, Hanger::from_name(v), &Hanger::names())?;
                }
                "--hanger-size" => s.hanger_mm = number(arg, value()?)?,
                "--fitting" => {
                    let v = value()?;
                    s.fitting = named(arg, v, Fitting::from_name(v), &Fitting::names())?;
                }
                "--light" => {
                    let v = value()?;
                    match Light::from_name(v) {
                        Some(light) => s.light = light,
                        None => {
                            s.light_mm = two_sizes(arg, v).with_context(|| {
                                format!("{arg} takes tealight, puck, or a size such as 40x20")
                            })?;
                            s.light = Light::Custom;
                        }
                    }
                    if s.fitting == Fitting::Open {
                        s.fitting = Fitting::Light;
                    }
                }
                "--clearance" => s.clearance_mm = number(arg, value()?)?,
                "--base" => s.base_mm = number(arg, value()?)?,
                "--rim" => s.rim_mm = number(arg, value()?)?,
                "--socket" => {
                    let v = value()?;
                    match Socket::from_name(v) {
                        Some(socket) => s.socket = socket,
                        None => {
                            s.hole_mm = number(arg, v).with_context(|| {
                                format!("{arg} takes one of {}, or a hole size", Socket::names())
                            })?;
                            s.socket = Socket::Custom;
                        }
                    }
                    s.fitting = Fitting::Socket;
                }
                "--hanging" => {
                    s.at_top = true;
                    s.fitting = Fitting::Socket;
                }
                "--ring" => s.ring_mm = number(arg, value()?)?,
                "--ring-thickness" => s.ring_thick_mm = number(arg, value()?)?,
                "--spokes" => s.spokes = number(arg, value()?)?,
                "--spoke" => s.spoke_mm = number(arg, value()?)?,
                "--notch" => {
                    s.notch_mm = two_sizes(arg, value()?)?;
                    s.notch = true;
                }
                "--no-vents" => s.vents = false,
                flag if flag.starts_with('-') && flag.len() > 1 => bail!("unknown option {flag}"),
                picture => job.pictures.push(PathBuf::from(picture)),
            }
            i += 1;
        }
        if job.pictures.is_empty() {
            bail!("name a picture.\n\n{}", lithophane_help());
        }
        Ok(job)
    }
}

/// The help for `amber lithophane`, with the names each choice takes.
fn lithophane_help() -> String {
    use crate::litho::{FrameStyle, Hanger, Litho, Outline, Shape, Socket, Top};
    LITHOPHANE_HELP
        .replace("{PRESETS}", &Litho::PRESETS.map(|(n, _)| n).join(", "))
        .replace("{SHAPES}", &Shape::names())
        .replace("{OUTLINES}", &Outline::ALL.map(|o| o.name()).join(", "))
        .replace("{TOPS}", &Top::names())
        .replace("{FRAMES}", &FrameStyle::names())
        .replace("{HANGERS}", &Hanger::names())
        .replace(
            "{SOCKETS}",
            &Socket::ALL
                .iter()
                .filter(|s| s.hole_mm().is_some())
                .map(|s| s.name())
                .collect::<Vec<_>>()
                .join(", "),
        )
}

/// `amber lithophane photo.jpg --shape cylinder --diameter 80 --light tealight`
pub fn lithophane(args: &[String]) -> Result<()> {
    use crate::litho::{self, Picture};
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{}", lithophane_help());
        return Ok(());
    }
    let job = LithoJob::parse(args)?;
    let mut pictures = job
        .pictures
        .iter()
        .map(|path| Picture::open(path))
        .collect::<Result<Vec<_>>>()?;
    let mut lid = job.lid.as_deref().map(Picture::open).transpose()?;
    let s = job.settings.sanitized();
    // A light box's pictures go round the sides that show one, front,
    // right and left, and a fourth on the lid; the back lets the light in.
    if s.lit_from_back() && !s.panorama {
        if pictures.len() >= 4 && lid.is_none() && s.has_lid() {
            lid = Some(pictures.remove(3));
        }
        if pictures.len() >= 3 {
            pictures.insert(2, pictures[0].clone());
        }
    }
    // A lid without a picture of its own takes the first, as a side does.
    if s.has_lid() && lid.is_none() {
        lid = pictures.first().cloned();
    }
    let made = litho::make(&pictures, lid.as_ref(), &job.settings)?;
    let output = job.output.clone().unwrap_or_else(|| {
        let first = &job.pictures[0];
        let stem = first
            .file_stem()
            .map_or_else(|| "picture".into(), |s| s.to_string_lossy().into_owned());
        first.with_file_name(format!("{stem}-lithophane.stl"))
    });
    let output = with_suffix(output, "stl");
    for (i, piece) in made.pieces.iter().enumerate() {
        let path = if i == 0 {
            output.clone()
        } else {
            let stem = output
                .file_stem()
                .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
            let ext = output
                .extension()
                .map_or_else(|| "stl".into(), |e| e.to_string_lossy().into_owned());
            let name = piece.name.to_lowercase().replace(' ', "-");
            output.with_file_name(format!("{stem}-{name}.{ext}"))
        };
        crate::mesh::save_mesh(&piece.mesh, &path)
            .with_context(|| format!("could not write {}", path.display()))?;
        let (lo, hi) = piece.mesh.bounds().unwrap_or(([0.0; 3], [0.0; 3]));
        let what = if i == 0 {
            format!("{} lithophane", piece.name.to_lowercase())
        } else {
            piece.name.to_lowercase()
        };
        println!(
            "Saved {}: {what}, {:.0} × {:.0} × {:.0} mm, {} triangles.",
            path.display(),
            hi[0] - lo[0],
            hi[1] - lo[1],
            hi[2] - lo[2],
            grouped(piece.mesh.triangle_count())
        );
    }
    for note in &made.notes {
        println!("Note: {note}");
    }
    if let Some(path) = &job.preview {
        let look = litho::preview_with_lid(&pictures, lid.as_ref(), &job.settings, 800)?;
        let [w, h] = look.size;
        let image = image::RgbaImage::from_raw(w as u32, h as u32, look.rgba)
            .context("the preview came out the wrong size")?;
        let path = with_suffix(path.clone(), "png");
        image
            .save(&path)
            .with_context(|| format!("could not write {}", path.display()))?;
        println!("Saved the preview, lit from behind, as {}.", path.display());
    }
    println!(
        "It stands the way it prints best and needs no supports: `amber slice {}` makes the print file.",
        output.display()
    );
    Ok(())
}

/// `amber verify <file> [--printer ID] [--json]`: hardware-safety and format-integrity verifier.
pub fn verify_cmd(args: &[String]) -> Result<()> {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        println!("amber verify <print-file> [--printer ID] [--json]");
        return Ok(());
    }
    let mut path: Option<PathBuf> = None;
    let mut printer_id: Option<String> = None;
    let mut as_json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--printer" => {
                i += 1;
                printer_id = Some(
                    args.get(i)
                        .ok_or_else(|| anyhow!("--printer needs a printer id"))?
                        .clone(),
                );
            }
            "--json" => as_json = true,
            other if other.starts_with('-') => bail!("unknown flag for verify: {other}"),
            other => path = Some(PathBuf::from(other)),
        }
        i += 1;
    }
    let path = path.ok_or_else(|| anyhow!("name a print file to verify"))?;
    let expected = match printer_id.as_deref() {
        Some(id) => Some(Machine::from_profile(
            catalog::find(id).ok_or_else(|| anyhow!("unknown printer id: {id}"))?,
        )),
        None => None,
    };
    let report = crate::verify::verify_file(&path, expected);
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("{}", report.summary_line());
        for w in &report.warnings {
            println!("  warning: {w}");
        }
        for e in &report.errors {
            eprintln!("  error: {e}");
        }
    }
    if !report.ok {
        bail!("verification failed with {} error(s)", report.errors.len());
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
    fn raft_flags_set_every_model() {
        let mut doc = Document::new();
        for name in ["a", "b"] {
            doc.add_mesh(name.into(), crate::shapes::cube(10.0));
        }
        let o = Options::parse(&args(&[
            "--raft",
            "Grid",
            "--raft-thickness",
            "1.5",
            "--raft-angle",
            "0",
        ]))
        .unwrap();
        assert_eq!(o.raft, Some(supports::RaftKind::Grid));
        apply_raft(&o, &mut doc).unwrap();
        for obj in &doc.objects {
            let s = obj.support;
            assert!(s.raft);
            assert_eq!(s.raft_kind, supports::RaftKind::Grid);
            assert_eq!((s.raft_mm, s.raft_angle), (1.5, 0.0));
        }
        // A size alone turns rafts on and keeps their kind.
        let o = Options::parse(&args(&["--raft-oversize", "3"])).unwrap();
        apply_raft(&o, &mut doc).unwrap();
        assert!(doc.objects.iter().all(|obj| obj.support.raft
            && obj.support.raft_kind == supports::RaftKind::Grid
            && obj.support.raft_margin == 3.0));
        let off = Options::parse(&args(&["--raft", "none"])).unwrap();
        apply_raft(&off, &mut doc).unwrap();
        assert!(doc.objects.iter().all(|obj| !obj.support.raft));
        // Nothing said, nothing changed.
        apply_raft(&Options::parse(&[]).unwrap(), &mut doc).unwrap();
        assert!(doc.objects.iter().all(|obj| !obj.support.raft));
        assert!(Options::parse(&args(&["--raft", "wedge"])).is_err());
        let both = Options::parse(&args(&["--raft", "none", "--raft-angle", "10"])).unwrap();
        assert!(apply_raft(&both, &mut doc).is_err());
        let steep = Options::parse(&args(&["--raft-angle", "80"])).unwrap();
        assert!(apply_raft(&steep, &mut doc).is_err());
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
    fn names_without_a_suffix_get_the_containers() {
        assert_eq!(
            with_suffix(PathBuf::from("out/cube"), "ctb"),
            PathBuf::from("out/cube.ctb")
        );
        assert_eq!(
            with_suffix(PathBuf::from("cube.goo"), "ctb"),
            PathBuf::from("cube.goo")
        );
        assert_eq!(
            with_suffix(PathBuf::from("v1.2/cube"), "pm3m"),
            PathBuf::from("v1.2/cube.pm3m")
        );
    }

    #[test]
    fn lithophane_flags_set_the_design() {
        use crate::litho::{Fitting, FrameStyle, Light, Shape, Socket};
        let job = LithoJob::parse(&args(&[
            "a.png",
            "b.png",
            "--shape",
            "prism",
            "--sides",
            "5",
            "--side",
            "40",
            "--light",
            "50x18",
            "--notch",
            "10x6",
            "--frame-style",
            "rounded",
            "--turn",
            "5",
            "-o",
            "out/lamp",
        ]))
        .unwrap();
        assert_eq!(job.pictures.len(), 2);
        assert_eq!(
            job.output.as_deref(),
            Some(std::path::Path::new("out/lamp"))
        );
        let s = &job.settings;
        assert_eq!((s.shape, s.sides, s.side_mm), (Shape::Prism, 5, 40.0));
        assert_eq!(
            (s.fitting, s.light, s.light_mm),
            (Fitting::Light, Light::Custom, [50.0, 18.0])
        );
        assert!(s.notch && s.notch_mm == [10.0, 6.0]);
        assert_eq!(s.frame_style, FrameStyle::Rounded);
        assert_eq!(s.tone.turn, 1);
        // The design comes first, wherever it is named; the flags change it.
        let moon =
            LithoJob::parse(&args(&["--diameter", "150", "m.png", "--preset", "moon"])).unwrap();
        assert_eq!(moon.settings.shape, Shape::Globe);
        assert_eq!(moon.settings.globe_mm, 150.0);
        let shade = LithoJob::parse(&args(&["a.png", "--socket", "33", "--hanging"])).unwrap();
        assert_eq!(shade.settings.socket, Socket::Custom);
        assert_eq!(shade.settings.hole_mm, 33.0);
        assert!(shade.settings.at_top && shade.settings.fitting == Fitting::Socket);
        let cube = LithoJob::parse(&args(&[
            "a.png",
            "--shape",
            "cube",
            "--turns",
            "0,1,2,7",
            "--crop",
            "-0.5,1",
            "--lid-turn",
            "3",
            "--lid-fit",
            "0.5",
            "--socket",
            "e26",
            "--light-back",
            "--bulb",
            "60x90",
        ]))
        .unwrap()
        .settings;
        assert_eq!(cube.turns, vec![0, 1, 2, 3]);
        assert_eq!(
            (cube.crop_of(3), cube.crop_of(11)),
            ([-0.5, 1.0], [-0.5, 1.0])
        );
        assert_eq!((cube.lid_turn, cube.lid_fit_mm), (3, 0.5));
        assert!(cube.lit_from_back() && cube.bulb_mm == [60.0, 90.0]);
        let boxed = LithoJob::parse(&args(&[
            "a.png",
            "--box-depth",
            "30",
            "--cord",
            "0",
            "--keyhole",
            "--no-foot",
        ]))
        .unwrap()
        .settings;
        assert!(boxed.boxed() && boxed.keyhole && !boxed.box_foot);
        assert_eq!((boxed.box_depth_mm, boxed.cord_mm), (30.0, 0.0));
        for bad in [
            &["a.png", "--shape", "teapot"][..],
            &["a.png", "--light", "lava"],
            &["a.png", "--cube", "80"],
            &["a.png", "--wobble"],
            &["--shape", "cube"],
            &["a.png", "--preset", "spaceship"],
            &["a.png", "--turns", "1,x"],
            &["a.png", "--crop", "0.5"],
        ] {
            assert!(LithoJob::parse(&args(bad)).is_err(), "{bad:?}");
        }
        let help = lithophane_help();
        assert!(help.contains("night-light") && help.contains("e27") && !help.contains('{'));
    }

    #[test]
    fn lithophane_writes_its_pieces_and_a_preview() {
        let dir = std::env::temp_dir().join(format!("amber-cli-litho-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let picture = dir.join("sunset.png");
        image::GrayImage::from_fn(60, 40, |x, _| image::Luma([(x * 4) as u8]))
            .save(&picture)
            .unwrap();
        let look = dir.join("look.png");
        lithophane(&args(&[
            &picture.to_string_lossy(),
            "--preset",
            "box",
            "--detail",
            "0.8",
            "--preview",
            &look.to_string_lossy(),
        ]))
        .unwrap();
        for name in ["sunset-lithophane.stl", "sunset-lithophane-lid.stl"] {
            let mesh = crate::mesh::load_mesh(&dir.join(name)).unwrap();
            assert!(mesh.health().closed(), "{name}");
        }
        assert!(image::open(&look).unwrap().width() > 100);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn flags_refuse_numbers_that_are_not() {
        for word in ["nan", "NaN", "inf", "-inf", "infinity"] {
            assert!(number::<f32>("--lift", word).is_err(), "{word}");
        }
        assert_eq!(number::<f32>("--lift", "6.5").unwrap(), 6.5);
        assert_eq!(number::<u32>("--bottom-layers", "4").unwrap(), 4);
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
            "--vent-cups",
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
        assert!(o.orient && o.keep_place && o.vent_cups);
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

    #[test]
    fn exposure_test_flags_belong_to_the_test() {
        let test = || Some(TestOptions::default());
        assert!(Options::parse(&args(&["--from", "1"])).is_err());
        let o = Options::parse_with(&args(&["--from", "1", "--to", "3", "--cards", "4"]), test())
            .unwrap();
        let t = o.test.unwrap();
        assert_eq!((t.from, t.to, t.cards), (Some(1.0), Some(3.0), Some(4)));
        assert!(Options::parse_with(&args(&["--cards", "0"]), test()).is_err());
        assert!(Options::parse_with(&args(&["--cards", "17"]), test()).is_err());
        let rerf = Options::parse_with(&args(&["--rerf"]), test()).unwrap();
        assert_eq!(rerf.test.unwrap().plan, Some(exposure_test::Plan::Rerf));
        let custom = Options::parse_with(&args(&["--model", "cones.stl"]), test()).unwrap();
        assert_eq!(custom.test.unwrap().model, Some(PathBuf::from("cones.stl")));
        assert!(exposure_test(&args(&["cube.stl"])).is_err());
        assert!(exposure_test(&args(&["--supports", "light"])).is_err());
    }

    #[test]
    fn an_exposure_test_prints_each_card_for_its_time() {
        let dir = std::env::temp_dir().join(format!("amber-cli-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("cards.goo");
        exposure_test(&args(&[
            "--printer",
            "elegoo-saturn-3-ultra",
            "--from",
            "2",
            "--to",
            "3",
            "--cards",
            "3",
            "-o",
            out.to_str().unwrap(),
        ]))
        .unwrap();
        let file = crate::open::open(&out).unwrap();
        assert!(file.slice.stacks_exposures());
        // The tallest layers cure in three steps: 2 s, then 0.5 s and 0.5 s
        // more for the cards that need longer.
        let top = file.slice.layers.last().unwrap().z_top_mm;
        let last: Vec<f32> = file
            .slice
            .layers
            .iter()
            .filter(|l| (l.z_top_mm - top).abs() < 1e-5)
            .map(|l| (l.exposure_s * 100.0).round() / 100.0)
            .collect();
        assert_eq!(last, vec![2.0, 0.5, 0.5]);
        // A RERF is Anycubic's; other printers say so.
        let rerf = dir.join("R_E_R_F.goo");
        let err = exposure_test(&args(&[
            "--printer",
            "elegoo-saturn-3-ultra",
            "--rerf",
            "-o",
            rerf.to_str().unwrap(),
        ]))
        .unwrap_err();
        assert!(err.to_string().contains("Anycubic"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn islands_left_after_slicing_are_counted_and_placed() {
        let island = |x: f32| crate::slice::Island {
            x_mm: x,
            y_mm: 20.0,
            z_mm: 1.25,
            area_px: 30,
            bbox: [0, 0, 5, 5],
        };
        let one = [(25, &island(10.0))];
        let note = island_note(&one, true);
        assert!(
            note.starts_with(
                "1 island starts in mid-air: layer 25 at X 10.0, Y 20.0 mm, 1.25 mm up."
            ),
            "{note}"
        );
        assert!(note.contains("Support sliced islands") && !note.contains("--supports"));
        let (a, b, c, d) = (island(1.0), island(2.0), island(3.0), island(4.0));
        let four = [(2, &a), (3, &b), (4, &c), (5, &d)];
        let note = island_note(&four, false);
        assert!(
            note.starts_with("4 islands start in mid-air: layer 2"),
            "{note}"
        );
        assert!(
            note.contains(" and 1 more. ") && note.contains("--supports medium"),
            "{note}"
        );
        assert!(
            !note.contains("layer 5"),
            "only the first three are placed: {note}"
        );
    }

    #[test]
    fn a_project_of_plates_slices_the_plate_asked_for() {
        let dir = std::env::temp_dir().join(format!("amber-cli-plates-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut tall = Document::new();
        tall.add_mesh(
            "tall".into(),
            crate::mesh::box_mesh([10.0, 10.0, 0.0], [20.0, 20.0, 10.0]),
        );
        let mut short = Document::new();
        short.add_mesh(
            "short".into(),
            crate::mesh::box_mesh([10.0, 10.0, 0.0], [20.0, 20.0, 2.0]),
        );
        let project = dir.join("two.amber");
        plate::write_plate(
            &project,
            &plate::PlateData {
                machine_id: "elegoo-saturn-3-ultra".into(),
                objects: tall.objects.clone(),
                more: vec![plate::PlateBody {
                    objects: short.objects.clone(),
                    ..Default::default()
                }],
                names: vec!["Tall".into(), "Short".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let layers = |plate: Option<&str>| {
            let out = dir.join("plate.goo");
            let mut list = vec![project.to_str().unwrap(), "-o", out.to_str().unwrap()];
            if let Some(plate) = plate {
                list.extend(["--plate", plate]);
            }
            run(&args(&list)).map(|()| crate::open::open(&out).unwrap().slice.layers.len())
        };
        let layer_mm = PrintSettings::default().layer_mm;
        let expect = |mm: f32| (mm / layer_mm).round() as usize;
        assert_eq!(layers(None).unwrap(), expect(10.0));
        assert_eq!(layers(Some("2")).unwrap(), expect(2.0));
        let err = layers(Some("3")).unwrap_err();
        assert!(err.to_string().contains("has 2 plates"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
