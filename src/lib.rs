//! Amber is a desktop resin slicer. It knows hundreds of printers and
//! writes each one's native print file.

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub mod ai;
pub mod anet;
pub mod anycubic_zip;
pub mod app;
pub mod archive;
pub mod art;
pub mod bvh;
pub mod catalog;
pub mod cli;
pub mod community;
pub mod csg;
pub mod ctb;
pub mod cws;
pub mod cxdlp;
pub mod describe;
pub mod emboss;
pub mod exposure_test;
pub mod formats;
pub mod gcode_zip;
pub mod goo;
pub mod jxs;
pub mod label;
pub mod layer_edit;
pub mod lgs;
pub mod litho;
pub mod mesh;
pub mod nanodlp;
pub mod open;
pub mod osf;
pub mod own;
pub mod paint;
pub mod photon;
pub mod phz;
pub mod plate;
pub mod printer;
pub mod prusa_sla;
pub mod qdt;
pub mod remote;
pub mod repair;
pub mod resins;
pub mod scene;
pub mod shapes;
pub mod sl1;
pub mod slice;
pub mod solids;
pub mod supports;
pub mod svgx;
pub mod text;
pub mod texture;
pub mod thumbs;
pub mod unwrap;
pub mod viewport;
pub mod zcode;
pub mod zcodex;

pub fn start() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The person's own printers join the catalog before anything looks one up.
    own::startup();
    match args.first().map(String::as_str) {
        Some("slice") => return cli::run(&args[1..]),
        Some("exposure-test") => return cli::exposure_test(&args[1..]),
        Some("printers") => return cli::list_printers(&args[1..]),
        Some("resins") => return cli::list_resins(&args[1..]),
        Some("info") => return cli::info(&args[1..]),
        Some("convert") => return cli::convert(&args[1..]),
        Some("check") => return cli::check(&args[1..]),
        Some("repair") => return cli::repair(&args[1..]),
        Some("texture") => return cli::texture(&args[1..]),
        Some("lithophane") => return cli::lithophane(&args[1..]),
        Some("remote") => return cli::network::run(&args[1..]),
        Some("--version" | "-V") => {
            println!("Amber {VERSION}");
            return Ok(());
        }
        Some("--help" | "-h" | "help") => {
            println!("Amber {VERSION}\n");
            println!("amber [files...]    open the window, with these models or .amber plates\n");
            println!("{}", cli::help());
            return Ok(());
        }
        _ => {}
    }
    let files = args
        .iter()
        .filter(|arg| !arg.starts_with('-'))
        .map(std::path::PathBuf::from)
        .collect();
    app::run(files).map_err(|err| anyhow::anyhow!("{err}"))
}
