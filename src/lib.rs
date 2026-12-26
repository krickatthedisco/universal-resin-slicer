//! Amber is a desktop resin slicer. It knows hundreds of printers and
//! writes each one's native print file.

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The licenses of Amber and of every library and font built into it.
/// `packaging/licenses.py` writes the file from Cargo.lock.
pub const LICENSES: &str = include_str!("../assets/licenses.txt");

/// Where Amber keeps its settings, printers, textures, models and unsaved
/// work: the folder named by `AMBER_DATA`, for a copy that travels on a USB
/// stick or is being tried out, or else this computer's usual place for
/// them.
pub fn data_dir() -> Option<std::path::PathBuf> {
    match std::env::var_os("AMBER_DATA") {
        Some(dir) if !dir.is_empty() => Some(dir.into()),
        #[cfg(target_os = "android")]
        _ => android::data_dir(),
        #[cfg(not(target_os = "android"))]
        _ => eframe::storage_dir("Amber"),
    }
}

/// Where files go that are only needed for a moment. Android has no such
/// folder for every app to share, so there it is one of Amber's own.
pub fn temp_dir() -> std::path::PathBuf {
    if cfg!(target_os = "android")
        && let Some(dir) = data_dir().map(|dir| dir.join("tmp"))
        && std::fs::create_dir_all(&dir).is_ok()
    {
        return dir;
    }
    std::env::temp_dir()
}

/// Runs heavy work, from a thread of its own, on threads kept for work done
/// away from the window. The parallel parts of the window's own drawing then
/// never wait in line behind it.
pub fn in_work_pool<R: Send>(work: impl FnOnce() -> R + Send) -> R {
    static POOL: std::sync::LazyLock<Option<rayon::ThreadPool>> = std::sync::LazyLock::new(|| {
        rayon::ThreadPoolBuilder::new()
            .thread_name(|i| format!("amber-work-{i}"))
            .build()
            .ok()
    });
    match &*POOL {
        Some(pool) => pool.install(work),
        None => work(),
    }
}

#[cfg(target_os = "android")]
mod android;
pub mod anet;
pub mod anycubic_zip;
pub mod app;
pub mod archive;
pub mod art;
pub mod bvh;
pub mod case;
pub mod catalog;
pub mod cli;
pub mod community;
pub mod csg;
pub mod ctb;
pub mod cutting;
pub mod cws;
pub mod cxdlp;
#[cfg(test)]
mod damage;
pub mod emboss;
pub mod exposure_test;
pub mod files;
pub mod formats;
pub mod gcode_zip;
pub mod goo;
pub mod jxs;
pub mod label;
pub mod layer_edit;
pub mod lgs;
pub mod litho;
pub mod mcp;
pub mod mesh;
pub mod nanodlp;
pub mod open;
pub mod orient;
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
pub mod update;
pub mod verify;
pub mod viewport;
pub mod voxl;
pub mod zcode;
pub mod zcodex;

/// The first arguments that run a command instead of opening the window.
const COMMANDS: &[&str] = &[
    "slice",
    "exposure-test",
    "printers",
    "resins",
    "info",
    "convert",
    "check",
    "repair",
    "texture",
    "lithophane",
    "case",
    "remote",
    "verify",
    "update",
    "mcp",
    "--version",
    "-V",
    "--licenses",
    "--help",
    "-h",
    "help",
];

#[cfg(unix)]
fn quiet_pipes() {
    // SAFETY: puts SIGPIPE back to its default action. No handler of ours
    // runs, and sockets are unaffected: std sends with MSG_NOSIGNAL or sets
    // SO_NOSIGPIPE.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

#[cfg(not(unix))]
fn quiet_pipes() {}

/// Whether a first argument is a plain word that names no file.
fn no_command(word: &str) -> bool {
    !word.is_empty()
        && !word.starts_with('-')
        && !word.contains(['.', '/', '\\'])
        && !std::path::Path::new(word).exists()
}

#[test]
fn a_misspelt_command_is_not_taken_for_a_file() {
    assert!(no_command("slic"));
    for fine in ["model.stl", "--drive", "src", "C:\\models\\cube", "a/b"] {
        assert!(!no_command(fine), "{fine}");
    }
}

pub fn start() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Commands end quietly when the pipe they print into closes
    // (`amber printers | head`), as command-line tools do. The window keeps
    // Rust's default, which reports that as an error to whatever wrote.
    if args
        .first()
        .is_some_and(|arg| COMMANDS.contains(&arg.as_str()))
    {
        quiet_pipes();
    }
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
        // Textures from words were taken out in 0.5.7: say so, rather than
        // open the window on files called "texture".
        Some("texture") => anyhow::bail!(
            "amber texture was taken out in 0.5.7: the textures it drew from words came \
             out too messy to print. Add your own picture as a texture in the window's \
             Texture tool, under Mine, or use the library's patterns and scanned surfaces."
        ),
        Some("lithophane") => return cli::lithophane(&args[1..]),
        Some("case") => return cli::case(&args[1..]),
        Some("remote") => return cli::network::run(&args[1..]),
        Some("verify") => return cli::verify_cmd(&args[1..]),
        Some("mcp") => return mcp::serve_stdio(),
        Some("update") => return update::command(&args[1..]),
        Some("--version" | "-V") => {
            println!("Amber {VERSION}");
            return Ok(());
        }
        Some("--licenses") => {
            use std::io::Write;
            // Quietly, if a pager is closed before the end.
            let _ = std::io::stdout().write_all(LICENSES.as_bytes());
            return Ok(());
        }
        Some("--help" | "-h" | "help") => {
            println!("Amber {VERSION}\n");
            println!("amber [files...]    open the window, with these models or .amber plates");
            println!("amber mcp           serve AI agents, over the Model Context Protocol");
            println!("amber --drive       work the window from standard input, off the screen");
            println!("amber update        install the newest version (--check only looks,");
            println!("                    --back returns to the version before)");
            println!("amber --licenses    the licenses of Amber and of everything built into it\n");
            println!("{}", cli::help());
            return Ok(());
        }
        // A word that is no file: a command misspelt, not a model.
        Some(word) if no_command(word) => {
            anyhow::bail!(
                "there is no command or file called {word} · amber --help lists the commands"
            )
        }
        _ => {}
    }
    #[cfg(not(target_os = "android"))]
    if args.first().is_some_and(|arg| arg == "--drive") {
        return app::drive::launch(&args[1..]);
    }
    let files = args
        .iter()
        .filter(|arg| !arg.starts_with('-'))
        .map(std::path::PathBuf::from)
        .collect();
    app::run(files).map_err(|err| anyhow::anyhow!("{err}"))?;
    update::start_again().map_err(|err| anyhow::anyhow!(err))
}

#[cfg(test)]
mod tests {
    use super::LICENSES;

    /// The notices name what goes into every build: if this fails, run
    /// `python3 packaging/licenses.py`.
    #[test]
    fn the_licenses_cover_what_amber_is_built_with() {
        assert!(LICENSES.starts_with("Amber's licenses"));
        // Each package's heading follows a rule of dashes.
        let lines: Vec<&str> = LICENSES.lines().collect();
        let packages: Vec<&str> = lines
            .windows(2)
            .filter(|pair| pair[0] == "-".repeat(72))
            .filter_map(|pair| pair[1].split_once(' ').map(|(name, _)| name))
            .collect();
        for name in [
            "eframe",
            "egui",
            "manifold-rust",
            "rusty_h264-decoder",
            "ureq",
            "objc2",
            "windows-sys",
        ] {
            assert!(
                packages.contains(&name),
                "{name} is missing from assets/licenses.txt"
            );
        }
        let fonts =
            std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/fonts")).unwrap();
        for font in fonts.flatten() {
            let name = font.file_name().to_string_lossy().into_owned();
            if let Some(family) = name.strip_suffix("-OFL.txt") {
                assert!(
                    LICENSES.contains(&format!("\n{family}:\n")),
                    "the {family} font is missing from assets/licenses.txt"
                );
            }
        }
    }
}
