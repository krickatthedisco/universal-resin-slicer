//! Textures drawn from words by an image model that runs on this computer.
//!
//! The model is too big to come with Amber. When the person asks for it,
//! [`kit`] fetches one that anybody may use, FLUX.2 [klein] 4B, and
//! stable-diffusion.cpp's `sd-cli` to run it, into Amber's `ai` folder.
//! Other models work too: put them in that folder, or pick them anywhere.
//! Amber runs the program the way the model needs, asks for a picture that
//! repeats without a seam, and turns the picture into heights: light stands
//! up, dark sinks in.
//!
//! The words never leave the computer: they go to the program as an
//! argument and the picture comes back as a file.

pub mod kit;

use crate::csg::CancelToken;
use crate::texture::Heightmap;
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Where the program is published, with builds for each system.
pub const PROGRAM_PAGE: &str = "https://github.com/leejet/stable-diffusion.cpp/releases";
/// The program's own list of small, fast models and where to get them.
pub const MODELS_PAGE: &str =
    "https://github.com/leejet/stable-diffusion.cpp/blob/master/docs/models/distilled_sd.md";

/// What the words are wrapped in, so the model draws a heightmap rather
/// than a photo: seen from straight above, light for high, dark for low.
/// Short, since Stable Diffusion reads only the first 70 words or so.
const PROMPT: &str = "top-down orthographic grayscale heightmap displacement texture of {}, \
pure elevation depth map, bright white raised peaks, dark black recessed grooves, \
smooth symmetric bevels, flat even ambient brightness, seamless repeating tileable pattern";
const NEGATIVE: &str = "perspective, shadows, shading, directional lighting, highlights, specular, \
reflections, colour, photo, 3d render, grain, noise, speckles, uneven lighting, vignette, \
frame, border, watermark, signature";

/// Affirmative 2D monochrome relief prompt for all-over surface textures on DiT models.
const LONG_TEXTURE_PROMPT: &str = "Flat high-contrast black and white 2D relief texture of {}, \
pure bright white raised pattern on a solid pure black background, crisp clean monochrome graphic, \
uniform flat top-down orthographic view filling the entire square edge to edge";

/// Affirmative centered 2D vector stencil prompt for logos, emblems, and single motifs on DiT models.
const LONG_MOTIF_PROMPT: &str = "Single centered flat 2D black and white vector stencil of {} on \
a solid pure black background, crisp solid pure white graphic with generous pure black margin \
around all four edges, clean high-contrast monochrome silhouette, flat orthographic view";

/// Amber's own folder for the program and models.
pub fn folder() -> Option<PathBuf> {
    crate::data_dir().map(|dir| dir.join("ai"))
}

/// The person's choices, kept between runs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Setup {
    /// The program, when picked; otherwise Amber looks for it.
    pub program: Option<PathBuf>,
    /// The model, when picked; otherwise the first one in the `ai` folder.
    pub model: Option<PathBuf>,
    /// Steps to take; 0 lets the model's name decide.
    pub steps: u32,
    /// The picture's side in pixels; 0 for the size the model draws best.
    pub side: u32,
    /// The same seed draws the same picture from the same words; `None`
    /// draws a new one each time.
    pub seed: Option<u32>,
}

impl Default for Setup {
    fn default() -> Self {
        Setup {
            program: None,
            model: None,
            steps: 0,
            side: 0,
            seed: None,
        }
    }
}

/// How a model comes, which decides what the program is given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// All in one file: Stable Diffusion 1.5 and its quick kinds.
    OneFile,
    /// In three: the model, the language model that reads the words for
    /// it, and the decoder that turns what it drew into a picture.
    Klein4,
    Klein9,
    ZImage,
}

/// How a model wants to be run, which its name tells.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tuning {
    pub steps: u32,
    /// How hard the picture is pulled toward the words; 1 turns that off,
    /// as the one-step models need.
    pub cfg: f32,
    pub sampler: Option<&'static str>,
    /// The side of the pictures it was trained on, in pixels.
    pub side: u32,
    pub layout: Layout,
    /// What kind of model it is, for the person.
    pub kind: &'static str,
}

pub fn tuning(model: &Path) -> Tuning {
    let name = model
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let has = |word: &str| name.contains(word);
    if has("klein") {
        let (steps, cfg) = if has("base") { (20, 4.0) } else { (4, 1.0) };
        let nine = has("9b");
        Tuning {
            steps,
            cfg,
            sampler: None,
            side: 1024,
            layout: if nine { Layout::Klein9 } else { Layout::Klein4 },
            kind: if nine {
                "FLUX.2 [klein] 9B: draws what you describe, not for commercial use"
            } else {
                "FLUX.2 [klein] 4B: draws what you describe, ten seconds or so on a recent graphics card"
            },
        }
    } else if has("z_image") || has("z-image") || has("zimage") {
        let (steps, cfg) = if has("turbo") { (8, 1.0) } else { (25, 5.0) };
        Tuning {
            steps,
            cfg,
            sampler: None,
            side: 1024,
            layout: Layout::ZImage,
            kind: "Z-Image: draws what you describe, twenty seconds or so on a recent graphics card",
        }
    } else if has("sdxs") {
        Tuning {
            steps: 1,
            cfg: 1.0,
            sampler: None,
            side: 512,
            layout: Layout::OneFile,
            kind: "SDXS: one step, a second or two",
        }
    } else if has("turbo") {
        Tuning {
            steps: 4,
            cfg: 1.0,
            sampler: None,
            side: 512,
            layout: Layout::OneFile,
            kind: "Turbo: four steps",
        }
    } else if has("lcm") {
        Tuning {
            steps: 6,
            cfg: 1.5,
            sampler: Some("lcm"),
            side: 512,
            layout: Layout::OneFile,
            kind: "LCM: six steps",
        }
    } else if has("lightning") || has("hyper") {
        Tuning {
            steps: 6,
            cfg: 1.0,
            sampler: None,
            side: 512,
            layout: Layout::OneFile,
            kind: "Lightning: six steps",
        }
    } else {
        Tuning {
            steps: 20,
            cfg: 7.0,
            sampler: None,
            side: 512,
            layout: Layout::OneFile,
            kind: "a full model: twenty steps, slow without a graphics card",
        }
    }
}

/// The program's names. A bare `sd` is only trusted in Amber's own
/// folder: elsewhere on the search path it is often another tool.
fn program_names(own_folder: bool) -> &'static [&'static str] {
    match (cfg!(windows), own_folder) {
        (true, true) => &["sd-cli.exe", "sd.exe"],
        (true, false) => &["sd-cli.exe"],
        (false, true) => &["sd-cli", "sd"],
        (false, false) => &["sd-cli"],
    }
}

/// The folder and the folders in it: a release unpacked into Amber's
/// folder lands one level down.
fn with_subfolders(dir: &Path) -> Vec<PathBuf> {
    let mut out = vec![dir.to_path_buf()];
    if let Ok(entries) = std::fs::read_dir(dir) {
        let mut subs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        subs.sort();
        out.extend(subs);
    }
    out
}

/// The program: the one picked, else one in Amber's folder or beside
/// Amber, else `sd-cli` on the search path.
pub fn find_program(setup: &Setup, folder: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = &setup.program {
        return path.is_file().then(|| path.clone());
    }
    let mut own = Vec::new();
    if let Some(dir) = folder {
        own.extend(with_subfolders(dir));
        own.extend(with_subfolders(&kit::dir(dir)));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        own.push(dir.to_path_buf());
        own.extend(with_subfolders(&dir.join("ai")));
    }
    let mut path: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    // An app opened from the Finder gets a short search path without
    // Homebrew's folders.
    if cfg!(target_os = "macos") {
        for dir in ["/opt/homebrew/bin", "/usr/local/bin"] {
            let dir = PathBuf::from(dir);
            if !path.contains(&dir) {
                path.push(dir);
            }
        }
    }
    let places = own
        .iter()
        .map(|d| (d, true))
        .chain(path.iter().map(|d| (d, false)));
    for (dir, own_folder) in places {
        for name in program_names(own_folder) {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Parts of a model that are not a whole model on their own, such as the
/// language models that read the words for it.
const NOT_A_MODEL: &[&str] = &[
    "qwen",
    "mistral",
    "gemma",
    "llm",
    "decoder",
    "vae",
    "taesd",
    "lora",
    "clip",
    "t5",
    "text_encoder",
    "controlnet",
    "upscale",
    "esrgan",
];

/// Model files in the folder and the folders in it, the quick kinds first.
pub fn find_models(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for dir in with_subfolders(folder) {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            let model_file = [".gguf", ".safetensors", ".ckpt"]
                .iter()
                .any(|ext| name.ends_with(ext));
            let part = name.starts_with("ae.") || NOT_A_MODEL.iter().any(|w| name.contains(w));
            if model_file && path.is_file() && !part {
                found.push(path);
            }
        }
    }
    let rank = |p: &PathBuf| tuning(p).steps;
    found.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| a.cmp(b)));
    found.dedup();
    found
}

/// The model to use: the one picked, else the one Amber fetched, else the
/// quickest in the folder.
pub fn find_model(setup: &Setup, folder: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = &setup.model {
        return path.is_file().then(|| path.clone());
    }
    let folder = folder?;
    kit::model(folder).or_else(|| find_models(folder).into_iter().next())
}

/// The two files a model in three parts needs beside itself.
#[derive(Clone, Debug, PartialEq)]
pub struct Parts {
    /// Reads the words.
    pub reader: PathBuf,
    /// Turns what the model drew into a picture.
    pub decoder: PathBuf,
}

/// Finds a model's other parts, beside it or in Amber's `ai` folder. A
/// model in one file has none.
pub fn find_parts(
    model: &Path,
    layout: Layout,
    folder: Option<&Path>,
) -> Result<Option<Parts>, String> {
    let reader_size = match layout {
        Layout::OneFile => return Ok(None),
        Layout::Klein4 | Layout::ZImage => "4b",
        Layout::Klein9 => "8b",
    };
    let mut dirs: Vec<PathBuf> = model.parent().map(Path::to_path_buf).into_iter().collect();
    if let Some(folder) = folder {
        dirs.extend(with_subfolders(folder));
    }
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut here: Vec<(String, PathBuf)> = entries
            .flatten()
            .map(|e| {
                (
                    e.file_name().to_string_lossy().to_ascii_lowercase(),
                    e.path(),
                )
            })
            .filter(|(name, _)| {
                [".gguf", ".safetensors", ".sft"]
                    .iter()
                    .any(|ext| name.ends_with(ext))
            })
            .collect();
        here.sort();
        files.extend(here);
    }
    let find = |fits: &dyn Fn(&str) -> bool| {
        files
            .iter()
            .find(|(name, path)| fits(name) && path.is_file())
            .map(|(_, path)| path.clone())
    };
    let reader = find(&|n| n.contains("qwen") && n.contains(reader_size));
    let decoder = find(&|n| {
        let flux2 = n.contains("flux2") || n.contains("flux-2") || n.contains("flux.2");
        let decodes = n.contains("vae") || n.contains("decoder") || n.contains("_ae");
        match layout {
            Layout::ZImage => n.starts_with("ae.") || (decodes && !flux2),
            _ => decodes && flux2 && !n.contains("klein"),
        }
    });
    match (reader, decoder) {
        (Some(reader), Some(decoder)) => Ok(Some(Parts { reader, decoder })),
        (reader, _) => {
            let missing = match (reader.is_some(), layout) {
                (false, Layout::Klein9) => "Qwen3 8B, which reads the words",
                (false, _) => "Qwen3 4B, which reads the words",
                (true, Layout::ZImage) => "its picture decoder, ae.safetensors",
                (true, _) => "its picture decoder, the FLUX.2 VAE",
            };
            Err(format!(
                "This model comes in three files, and {missing}, is not beside it"
            ))
        }
    }
}

/// A tiny decoder beside the models makes the last step quicker.
fn find_tiny_decoder(model: &Path) -> Option<PathBuf> {
    let dir = model.parent()?;
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .is_some_and(|n| n.to_string_lossy().to_ascii_lowercase().contains("taesd"))
        })
        .collect();
    found.sort();
    found.into_iter().next()
}

fn looks_like_surface_texture(words: &str) -> bool {
    const SURFACE_KEYWORDS: &[&str] = &[
        "brick",
        "wood",
        "stone",
        "rock",
        "cobble",
        "scale",
        "bark",
        "leather",
        "honeycomb",
        "knurl",
        "weave",
        "fabric",
        "cloth",
        "mesh",
        "grid",
        "crackle",
        "wave",
        "stripe",
        "diamond",
        "hex",
        "tile",
        "sand",
        "gravel",
        "fur",
        "feather",
        "moss",
        "marble",
        "granite",
        "concrete",
        "metal",
        "tread",
        "chainmail",
        "carbon",
        "pattern",
        "texture",
        "camo",
        "circuit",
        "voronoi",
        "cellular",
        "floral",
        "damask",
        "paisley",
        "plaid",
        "tartan",
        "chevron",
        "herringbone",
        "basket",
        "pebble",
        "rib",
        "groove",
        "hatch",
    ];
    let lower = words.to_ascii_lowercase();
    SURFACE_KEYWORDS.iter().any(|k| lower.contains(k))
}

pub fn prompt_for(words: &str, layout: Layout) -> String {
    let wrap = match layout {
        Layout::OneFile => PROMPT,
        _ if looks_like_surface_texture(words) => LONG_TEXTURE_PROMPT,
        _ => LONG_MOTIF_PROMPT,
    };
    wrap.replace("{}", words.trim())
}

/// The program's arguments for one picture.
pub fn arguments(
    model: &Path,
    words: &str,
    output: &Path,
    setup: &Setup,
    seed: u32,
    parts: Option<&Parts>,
    tiny_decoder: Option<&Path>,
) -> Vec<OsString> {
    let tune = tuning(model);
    let steps = if setup.steps > 0 {
        setup.steps
    } else {
        tune.steps
    };
    let side = if setup.side == 0 {
        tune.side
    } else {
        setup.side
    };
    let side = side.clamp(256, 1536) / 64 * 64;
    let mut args: Vec<OsString> = match parts {
        Some(parts) => vec![
            "--diffusion-model".into(),
            model.into(),
            "--llm".into(),
            parts.reader.clone().into(),
            "--vae".into(),
            parts.decoder.clone().into(),
            "--offload-to-cpu".into(),
            "--diffusion-fa".into(),
        ],
        None => vec!["-m".into(), model.into()],
    };
    args.extend([
        "-p".into(),
        prompt_for(words, tune.layout).into(),
        "-o".into(),
        output.into(),
        "-W".into(),
        side.to_string().into(),
        "-H".into(),
        side.to_string().into(),
        "--steps".into(),
        steps.to_string().into(),
        "--cfg-scale".into(),
        format!("{}", tune.cfg).into(),
        "-s".into(),
        seed.to_string().into(),
    ]);
    // --circular patches Conv2d UNet layers (SD 1.5). On DiT models (FLUX.2 / Z-Image),
    // transformer attention does not wrap and --circular causes VAE edge artifacts.
    if tune.layout == Layout::OneFile {
        args.push("--circular".into());
    }
    // What to keep away from only counts with guidance on.
    if tune.cfg > 1.0 || tune.layout == Layout::OneFile {
        args.push("-n".into());
        args.push(NEGATIVE.into());
    }
    if let Some(sampler) = tune.sampler {
        args.push("--sampling-method".into());
        args.push(sampler.into());
    }
    if let Some(decoder) = tiny_decoder {
        args.push("--taesd".into());
        args.push(decoder.into());
    }
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    args.push("-t".into());
    args.push(threads.to_string().into());
    args
}

/// How far the drawing has got, for the progress bar.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Progress {
    pub phase: String,
    /// Steps done and steps in all, while there is a count to show.
    pub done: u32,
    pub of: u32,
}

pub type Shared = Arc<Mutex<Progress>>;

/// Reads a run of the program's output for a count such as `3/20`, and
/// what it is doing.
fn read_progress(chunk: &str, progress: &mut Progress) {
    let lower = chunk.to_ascii_lowercase();
    if lower.contains("loading") {
        progress.phase = "Loading the model".into();
    } else if lower.contains("sampling") || lower.contains("generating") {
        progress.phase = "Drawing".into();
    } else if lower.contains("decod") {
        progress.phase = "Finishing the picture".into();
    } else if lower.contains("save") {
        progress.phase = "Saving".into();
    } else if lower.contains("it/s") || lower.contains("s/it") {
        // A bar of steps with their speed is the drawing itself.
        progress.phase = "Drawing".into();
    }
    // The bar ends in "k/n"; the last count in the chunk is the newest.
    let bytes = chunk.as_bytes();
    let mut found = None;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'/' {
            let left = chunk[..i]
                .chars()
                .rev()
                .take_while(char::is_ascii_digit)
                .count();
            let right = chunk[i + 1..]
                .chars()
                .take_while(char::is_ascii_digit)
                .count();
            if left > 0 && right > 0 {
                let a: u32 = chunk[i - left..i].parse().unwrap_or(0);
                let b: u32 = chunk[i + 1..i + 1 + right].parse().unwrap_or(0);
                if b > 0 && a <= b {
                    found = Some((a, b));
                }
            }
        }
        i += 1;
    }
    if let Some((a, b)) = found {
        progress.done = a;
        progress.of = b;
    }
}

/// Collects one of the program's streams: counts go to the progress, and
/// the last lines are kept to explain a failure.
fn listen(
    mut stream: impl Read + Send + 'static,
    progress: Shared,
    tail: Arc<Mutex<Vec<String>>>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        let mut line = String::new();
        loop {
            let n = match stream.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            for ch in String::from_utf8_lossy(&buf[..n]).chars() {
                if ch == '\r' || ch == '\n' {
                    if !line.trim().is_empty() {
                        if let Ok(mut p) = progress.lock() {
                            read_progress(&line, &mut p);
                        }
                        if ch == '\n'
                            && let Ok(mut t) = tail.lock()
                        {
                            t.push(line.trim().to_string());
                            if t.len() > 30 {
                                t.remove(0);
                            }
                        }
                    }
                    line.clear();
                } else {
                    line.push(ch);
                }
            }
        }
    })
}

/// A file name in the temporary folder that nothing else is using.
fn scratch_file() -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    std::env::temp_dir().join(format!("amber-ai-{}-{nanos}.png", std::process::id()))
}

/// The line that says why the program failed, if one does.
fn why(tail: &[String]) -> String {
    let telling = tail.iter().rev().find(|l| {
        let lower = l.to_ascii_lowercase();
        lower.contains("error")
            || lower.contains("fail")
            || lower.contains("unknown")
            || lower.contains("invalid")
    });
    match telling.or(tail.last()) {
        Some(line) => {
            let line: String = line.chars().take(200).collect();
            format!(" It said: {line}")
        }
        None => String::new(),
    }
}

/// Draws a texture from the words with the program and model set up, and
/// turns it into heights. `folder` is Amber's `ai` folder.
pub fn draw(
    setup: &Setup,
    folder: Option<&Path>,
    words: &str,
    name: &str,
    progress: &Shared,
    cancel: &CancelToken,
) -> Result<Heightmap, String> {
    if words.trim().is_empty() {
        return Err("No description".into());
    }
    let program = find_program(setup, folder).ok_or_else(|| {
        "The drawing program (stable-diffusion.cpp's sd-cli) is not here · get Amber's drawing model under AI setup".to_string()
    })?;
    let model = find_model(setup, folder)
        .ok_or_else(|| "No image model · get Amber's drawing model under AI setup".to_string())?;
    let parts = find_parts(&model, tuning(&model).layout, folder)?;
    let seed = setup.seed.unwrap_or_else(|| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.subsec_nanos());
        nanos % 1_000_000_007
    });
    let output = scratch_file();
    let decoder = find_tiny_decoder(&model);
    let args = arguments(
        &model,
        words,
        &output,
        setup,
        seed,
        parts.as_ref(),
        decoder.as_deref(),
    );
    if let Ok(mut p) = progress.lock() {
        *p = Progress {
            phase: "Starting".into(),
            done: 0,
            of: 0,
        };
    }
    let mut command = Command::new(&program);
    command
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = program.parent() {
        // Its libraries sit beside it on Windows.
        command.current_dir(dir);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("Could not start {}: {e}", program.display()))?;
    let tail = Arc::new(Mutex::new(Vec::new()));
    let readers: Vec<std::thread::JoinHandle<()>> = [
        child
            .stdout
            .take()
            .map(|out| listen(out, Arc::clone(progress), Arc::clone(&tail))),
        child
            .stderr
            .take()
            .map(|err| listen(err, Arc::clone(progress), Arc::clone(&tail))),
    ]
    .into_iter()
    .flatten()
    .collect();
    let started = Instant::now();
    let status = loop {
        if cancel.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&output);
            return Err("Stopped.".into());
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(40)),
            Err(e) => return Err(format!("Lost track of the program: {e}")),
        }
    };
    // The readers end when the program's output closes: wait for them, so
    // the last lines are there to explain a failure.
    for reader in readers {
        let _ = reader.join();
    }
    let tail = tail.lock().map(|t| t.clone()).unwrap_or_default();
    if !status.success() {
        let _ = std::fs::remove_file(&output);
        let mut message = format!("sd-cli stopped without a picture{}", why(&tail));
        if tail.iter().any(|l| l.contains("circular")) {
            message.push_str(
                " · this sd-cli may be too old for seamless pictures, get the latest release",
            );
        }
        return Err(message);
    }
    let bytes = std::fs::read(&output).map_err(|_| {
        format!(
            "The program finished in {:.0} s but left no picture.{}",
            started.elapsed().as_secs_f32(),
            why(&tail)
        )
    })?;
    let _ = std::fs::remove_file(&output);
    let picture = image::load_from_memory(&bytes)
        .map_err(|e| format!("Could not read the picture it drew: {e}"))?;
    heights_from_picture(&picture, name)
}

/// Blurs a picture that wraps round, with a box `r` wide either way, three
/// times over: close to a Gaussian of spread `r`.
fn wrapped_blur(values: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    let mut out = values.to_vec();
    if r == 0 {
        return out;
    }
    let mut line = Vec::new();
    for _ in 0..3 {
        // Rows.
        for y in 0..h {
            line.clear();
            line.extend_from_slice(&out[y * w..(y + 1) * w]);
            box_line(&line, &mut out[y * w..(y + 1) * w], r);
        }
        // Columns.
        let mut column = vec![0.0; h];
        for x in 0..w {
            line.clear();
            line.extend((0..h).map(|y| out[y * w + x]));
            box_line(&line, &mut column, r);
            for (y, v) in column.iter().enumerate() {
                out[y * w + x] = *v;
            }
        }
    }
    out
}

/// A running mean along a line that wraps round.
fn box_line(input: &[f32], out: &mut [f32], r: usize) {
    let n = input.len();
    let r = r.min(n.saturating_sub(1) / 2);
    let span = (2 * r + 1) as f32;
    let mut sum: f32 = (0..=2 * r).map(|k| input[(k + n - r) % n]).sum();
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = sum / span;
        sum += input[(i + r + 1) % n] - input[(i + n - r) % n];
    }
}

/// Makes a non-periodic image tile seamlessly using a half-offset feathered
/// crossfade when opposite edges disagree, leaving already-seamless tiles untouched.
fn make_seamless(values: &mut [f32], w: usize, h: usize) {
    if w < 8 || h < 8 {
        return;
    }
    let mut lr_diff = 0.0f32;
    for y in 0..h {
        lr_diff += (values[y * w] - values[y * w + w - 1]).abs();
    }
    lr_diff /= h as f32;
    let mut tb_diff = 0.0f32;
    for x in 0..w {
        tb_diff += (values[x] - values[(h - 1) * w + x]).abs();
    }
    tb_diff /= w as f32;
    if lr_diff < 0.04 && tb_diff < 0.04 {
        return;
    }
    let orig = values.to_vec();
    let hx = w / 2;
    let hy = h / 2;
    for y in 0..h {
        let dy = ((y as f32 + 0.5) / h as f32 - 0.5).abs() * 2.0; // 0 at center, 1 at edge
        let wy = (1.0 - dy).clamp(0.0, 1.0);
        let sy = (y + hy) % h;
        for x in 0..w {
            let dx = ((x as f32 + 0.5) / w as f32 - 0.5).abs() * 2.0;
            let wx = (1.0 - dx).clamp(0.0, 1.0);
            // Smoothstep weights: 1 in center (original), 0 at outer edges (half-shifted copy).
            let a = (wx * wy).clamp(0.0, 1.0);
            let s = a * a * (3.0 - 2.0 * a);
            let sx = (x + hx) % w;
            values[y * w + x] = orig[y * w + x] * s + orig[sy * w + sx] * (1.0 - s);
        }
    }
}

/// Takes out the broadest waves of brightness, the ones that go once
/// across or once up the whole picture: on a picture that wraps round,
/// that is how light falling on it shows. Anything smaller is left alone.
fn without_broad_light(values: &mut [f32], w: usize, h: usize, strength: f32) {
    use std::f64::consts::TAU;
    let n = (w * h) as f64;
    for (kx, ky) in [(1.0, 0.0), (0.0, 1.0), (1.0, 1.0), (1.0, -1.0)] {
        let angle =
            |x: usize, y: usize| TAU * (kx * x as f64 / w as f64 + ky * y as f64 / h as f64);
        let (mut re, mut im) = (0.0f64, 0.0f64);
        for y in 0..h {
            for x in 0..w {
                let (sin, cos) = angle(x, y).sin_cos();
                let v = f64::from(values[y * w + x]);
                re += v * cos;
                im += v * sin;
            }
        }
        let (re, im) = (re / n, im / n);
        for y in 0..h {
            for x in 0..w {
                let (sin, cos) = angle(x, y).sin_cos();
                // The wave and its mirror image, which together are real.
                let wave = 2.0 * (re * cos + im * sin);
                values[y * w + x] -= strength * wave as f32;
            }
        }
    }
}

/// Turns a drawn picture into heights: grey levels, with the light across
/// it taken out, stretched to use the full range, and the finest grain
/// smoothed away.
pub fn heights_from_picture(
    picture: &image::DynamicImage,
    name: &str,
) -> Result<Heightmap, String> {
    let grey = picture.to_luma32f();
    let (w, h) = (grey.width() as usize, grey.height() as usize);
    if w < 2 || h < 2 {
        return Err("Picture too small to use".into());
    }
    let mut flat: Vec<f32> = grey.into_raw();
    without_broad_light(&mut flat, w, h, 0.95);
    // Gentle broad leveling removes uneven illumination without hollowing out
    // solid white graphic shapes or adding dark recessed halos around them.
    if w.min(h) >= 64 {
        let level_r = (w.min(h) / 6).clamp(16, 96);
        let low = wrapped_blur(&flat, w, h, level_r);
        let mean = low.iter().sum::<f32>() / (low.len().max(1) as f32);
        for (v, l) in flat.iter_mut().zip(&low) {
            *v -= 0.25 * (*l - mean);
        }
    }
    // Use the full range, ignoring the odd speck at either end (2nd–98th pct).
    let mut sorted = flat.clone();
    sorted.sort_by(f32::total_cmp);
    let trim = (sorted.len() / 50).min(sorted.len().saturating_sub(2) / 2);
    let lo = sorted[trim];
    let hi = sorted[sorted.len() - 1 - trim];
    if hi - lo < 1e-3 {
        return Err("Picture came out as one flat shade · try other words".into());
    }
    let stretched: Vec<f32> = flat
        .iter()
        .map(|v| ((v - lo) / (hi - lo)).clamp(0.0, 1.0))
        .collect();
    // Resolution-scaled wrapped Gaussian blur removes diffusion grit while keeping crisp bevels.
    let denoise_r = (w.min(h) / 300).clamp(1, 3);
    let smooth = wrapped_blur(&stretched, w, h, denoise_r);
    let mut soft: Vec<f32> = stretched
        .iter()
        .zip(&smooth)
        .map(|(a, b)| 0.25 * a + 0.75 * b)
        .collect();
    // Enforce seamless periodic boundaries so DiT models (whose attention does not
    // wrap with --circular) tile cleanly without visible cliff seams.
    make_seamless(&mut soft, w, h);
    Heightmap::from_heights(name, w as u32, h as u32, &soft)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_names_choose_how_to_run() {
        assert_eq!(tuning(Path::new("/m/sdxs-512-0.9.safetensors")).steps, 1);
        assert_eq!(tuning(Path::new("sd_turbo-f16.gguf")).cfg, 1.0);
        assert_eq!(
            tuning(Path::new("LCM_Dreamshaper_v7.gguf")).sampler,
            Some("lcm")
        );
        assert_eq!(
            tuning(Path::new("v1-5-pruned-emaonly.safetensors")).steps,
            20
        );
        // Z-Image-Turbo is not SD-Turbo, and the 9B [klein] wants another
        // reader than the 4B.
        assert_eq!(
            tuning(Path::new("z_image_turbo-Q4_0.gguf")).layout,
            Layout::ZImage
        );
        let klein = tuning(Path::new("flux-2-klein-4b-Q4_0.gguf"));
        assert_eq!(
            (klein.layout, klein.steps, klein.cfg),
            (Layout::Klein4, 4, 1.0)
        );
        assert_eq!(
            tuning(Path::new("flux-2-klein-base-9b.safetensors")),
            Tuning {
                steps: 20,
                cfg: 4.0,
                layout: Layout::Klein9,
                ..tuning(Path::new("flux-2-klein-9b.safetensors"))
            }
        );
    }

    #[test]
    fn a_model_in_three_parts_finds_the_other_two() {
        let dir = std::env::temp_dir().join(format!("amber-ai-parts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("flux")).unwrap();
        let model = dir.join("flux").join("flux-2-klein-4b-Q4_0.gguf");
        for path in [
            &model,
            &dir.join("flux").join("flux2-small-decoder.safetensors"),
            &dir.join("ae.safetensors"),
        ] {
            std::fs::write(path, b"x").unwrap();
        }
        let err = find_parts(&model, Layout::Klein4, Some(&dir)).unwrap_err();
        assert!(err.contains("Qwen3 4B"), "{err}");
        std::fs::write(dir.join("Qwen3-4B-Q4_K_M.gguf"), b"x").unwrap();
        let parts = find_parts(&model, Layout::Klein4, Some(&dir))
            .unwrap()
            .unwrap();
        assert_eq!(parts.reader, dir.join("Qwen3-4B-Q4_K_M.gguf"));
        assert_eq!(
            parts.decoder,
            dir.join("flux").join("flux2-small-decoder.safetensors")
        );
        let z = find_parts(&dir.join("z_image.gguf"), Layout::ZImage, Some(&dir));
        assert_eq!(z.unwrap().unwrap().decoder, dir.join("ae.safetensors"));
        assert_eq!(find_parts(&model, Layout::OneFile, None), Ok(None));
        // None of the parts is offered as a model of its own.
        assert_eq!(find_models(&dir), vec![model.clone()]);
        // Told in whole sentences, at the size it draws best.
        let args = arguments(
            &model,
            "tree bark",
            Path::new("/tmp/out.png"),
            &Setup::default(),
            7,
            Some(&parts),
            None,
        );
        let text: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(text[0], "--diffusion-model");
        assert!(text.contains(&"--llm".to_string()) && text.contains(&"1024".to_string()));
        assert!(
            text.iter()
                .any(|a| a.contains("relief texture of tree bark"))
        );
        assert!(!text.contains(&"-n".to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn arguments_ask_for_a_seamless_heightmap() {
        let setup = Setup::default();
        let args = arguments(
            Path::new("/m/sdxs.safetensors"),
            "tree bark",
            Path::new("/tmp/out.png"),
            &setup,
            7,
            None,
            None,
        );
        let text: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let at = |flag: &str| {
            text.iter()
                .position(|a| a == flag)
                .map(|i| text[i + 1].clone())
        };
        assert!(text.contains(&"--circular".to_string()));
        assert_eq!(at("--steps").as_deref(), Some("1"));
        assert_eq!(at("--cfg-scale").as_deref(), Some("1"));
        assert_eq!(at("-W").as_deref(), Some("512"));
        assert_eq!(at("-s").as_deref(), Some("7"));
        assert!(
            at("-p")
                .unwrap()
                .contains("heightmap displacement texture of tree bark")
        );
        assert_eq!(at("-o").as_deref(), Some("/tmp/out.png"));
    }

    #[test]
    fn make_seamless_levels_periodic_seams() {
        let (w, h) = (64usize, 64usize);
        let mut values = vec![0.0f32; w * h];
        for y in 0..h {
            for x in 0..w {
                values[y * w + x] = (x as f32 / w as f32) * 0.6 + (y as f32 / h as f32) * 0.4;
            }
        }
        make_seamless(&mut values, w, h);
        let max_lr = (0..h)
            .map(|y| (values[y * w] - values[y * w + w - 1]).abs())
            .fold(0.0f32, f32::max);
        let max_tb = (0..w)
            .map(|x| (values[x] - values[(h - 1) * w + x]).abs())
            .fold(0.0f32, f32::max);
        assert!(max_lr < 0.02, "left-right seam too large: {max_lr}");
        assert!(max_tb < 0.02, "top-bottom seam too large: {max_tb}");
    }

    #[test]
    fn progress_is_read_from_the_bar() {
        let mut p = Progress::default();
        read_progress("  |=====>          | 3/20 - 1.20s/it", &mut p);
        assert_eq!((p.done, p.of), (3, 20));
        assert_eq!(p.phase, "Drawing");
        read_progress(
            "[INFO ] stable-diffusion.cpp:2104 - sampling using Euler A method",
            &mut p,
        );
        assert_eq!(p.phase, "Drawing");
        read_progress("loading tensors from model.safetensors", &mut p);
        assert_eq!(p.phase, "Loading the model");
        // A date is not a count.
        let mut q = Progress::default();
        read_progress("saved to out.png 12/01", &mut q);
        assert_eq!((q.done, q.of), (0, 0));
    }

    #[test]
    fn a_picture_becomes_heights_without_its_shading() {
        // Small bumps under a broad wave of light: a picture drawn to wrap
        // round can only be lit in waves that wrap round too.
        let side = 64u32;
        let img = image::GrayImage::from_fn(side, side, |x, y| {
            let bump = ((x as f32 * 0.6).sin() * (y as f32 * 0.6).sin()) * 0.25 + 0.5;
            let light = 0.2 * (x as f32 / side as f32 * std::f32::consts::TAU).sin();
            image::Luma([((bump + light).clamp(0.0, 1.0) * 255.0) as u8])
        });
        let map = heights_from_picture(&image::DynamicImage::ImageLuma8(img), "Bumps").unwrap();
        assert_eq!((map.width, map.height), (side, side));
        // The lit and the shaded quarters are now about as bright as each other.
        let mean = |x0: u32, x1: u32| {
            let mut s = 0.0;
            for y in 0..side {
                for x in x0..x1 {
                    s += map.at(x, y);
                }
            }
            s / ((x1 - x0) * side) as f32
        };
        let (lit, shaded) = (
            mean(side / 8, 3 * side / 8),
            mean(5 * side / 8, 7 * side / 8),
        );
        assert!((lit - shaded).abs() < 0.12, "{lit} {shaded}");
        let flat =
            image::DynamicImage::ImageLuma8(image::GrayImage::from_pixel(8, 8, image::Luma([90])));
        assert!(heights_from_picture(&flat, "Flat").is_err());
    }

    #[test]
    fn models_are_found_quickest_first() {
        let dir = std::env::temp_dir().join(format!("amber-ai-models-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("more")).unwrap();
        for name in ["v1-5.safetensors", "taesd.safetensors", "notes.txt"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        std::fs::write(dir.join("more").join("sdxs-512.gguf"), b"x").unwrap();
        let found = find_models(&dir);
        let names: Vec<String> = found
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["sdxs-512.gguf", "v1-5.safetensors"]);
        let setup = Setup::default();
        assert_eq!(find_model(&setup, Some(&dir)), Some(found[0].clone()));
        assert_eq!(
            find_tiny_decoder(&dir.join("v1-5.safetensors")),
            Some(dir.join("taesd.safetensors"))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A stand-in for the program: a script that reports progress and
    /// copies a picture to where it was asked to write.
    #[cfg(unix)]
    fn stand_in(dir: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.join("sd-cli");
        std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    #[cfg(unix)]
    #[test]
    fn the_program_is_run_and_its_picture_used() {
        let dir = std::env::temp_dir().join(format!("amber-ai-run-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let picture = dir.join("drawn.png");
        image::GrayImage::from_fn(64, 64, |x, y| image::Luma([((x * 7 + y * 3) % 256) as u8]))
            .save(&picture)
            .unwrap();
        std::fs::write(dir.join("sdxs-512.safetensors"), b"x").unwrap();
        let body = format!(
            r#"out=""
while [ $# -gt 0 ]; do
  case "$1" in -o) out="$2"; shift;; esac
  shift
done
printf 'sampling using Euler A method\n'
printf '  |=====     | 1/1 - 1.00s/it\r'
cp "{}" "$out""#,
            picture.display()
        );
        stand_in(&dir, &body);
        let setup = Setup::default();
        let progress: Shared = Arc::default();
        let map = draw(
            &setup,
            Some(&dir),
            "tree bark",
            "Tree bark",
            &progress,
            &CancelToken::new(),
        )
        .unwrap();
        assert_eq!((map.width, map.height), (64, 64));
        assert_eq!(map.name, "Tree bark");
        assert_eq!(progress.lock().unwrap().of, 1);

        // A failure says what the program said.
        stand_in(
            &dir,
            "echo 'error: unknown argument: --circular' >&2\nexit 2",
        );
        let err = draw(
            &setup,
            Some(&dir),
            "tree bark",
            "Bark",
            &progress,
            &CancelToken::new(),
        )
        .unwrap_err();
        assert!(err.contains("unknown argument"), "{err}");
        assert!(err.contains("too old"), "{err}");

        // Stop ends a long run at once.
        stand_in(&dir, "exec sleep 30");
        let cancel = CancelToken::new();
        let stopper = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            stopper.cancel();
        });
        let started = Instant::now();
        let err = draw(&setup, Some(&dir), "tree bark", "Bark", &progress, &cancel).unwrap_err();
        assert_eq!(err, "Stopped.");
        assert!(started.elapsed() < Duration::from_secs(5));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
