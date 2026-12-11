//! Textures drawn from words by a small image model that runs on this
//! computer.
//!
//! Amber does not come with the model or the program that runs it, and it
//! never downloads either. The person gets stable-diffusion.cpp's `sd-cli`
//! and a model from their official pages and puts them in Amber's `ai`
//! folder (or anywhere, and picks them). Amber then runs the program the way
//! that model needs, asks for a picture that repeats without a seam, and
//! turns the picture into heights: light stands up, dark sinks in.
//!
//! Nothing leaves the computer: the words go to the program as an argument
//! and the picture comes back as a file.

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
const PROMPT: &str = "top-down orthographic grayscale heightmap displacement texture of {}, \
flat lighting, no shadows, white raised black recessed, seamless pattern";
const NEGATIVE: &str = "perspective, shadows, shading, highlights, reflections, colour, photo, \
3d render, blurry, noise, frame, border, vignette, watermark, signature";

/// Amber's own folder for the program and models.
pub fn folder() -> Option<PathBuf> {
    eframe::storage_dir("Amber").map(|dir| dir.join("ai"))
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
    /// The picture's side in pixels. Small models are trained at 512.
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
            side: 512,
            seed: None,
        }
    }
}

/// How a model wants to be run, which its name tells.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tuning {
    pub steps: u32,
    /// How hard the picture is pulled toward the words; 1 turns that off,
    /// as the one-step models need.
    pub cfg: f32,
    pub sampler: Option<&'static str>,
    /// What kind of model it is, for the person.
    pub kind: &'static str,
}

pub fn tuning(model: &Path) -> Tuning {
    let name = model
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let has = |word: &str| name.contains(word);
    if has("sdxs") {
        Tuning {
            steps: 1,
            cfg: 1.0,
            sampler: None,
            kind: "SDXS: one step, a second or two",
        }
    } else if has("turbo") {
        Tuning {
            steps: 4,
            cfg: 1.0,
            sampler: None,
            kind: "Turbo: four steps",
        }
    } else if has("lcm") {
        Tuning {
            steps: 6,
            cfg: 1.5,
            sampler: Some("lcm"),
            kind: "LCM: six steps",
        }
    } else if has("lightning") || has("hyper") {
        Tuning {
            steps: 6,
            cfg: 1.0,
            sampler: None,
            kind: "Lightning: six steps",
        }
    } else {
        Tuning {
            steps: 20,
            cfg: 7.0,
            sampler: None,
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

/// Parts of a model that are not a whole model on their own.
const NOT_A_MODEL: &[&str] = &[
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
            if model_file && path.is_file() && !NOT_A_MODEL.iter().any(|w| name.contains(w)) {
                found.push(path);
            }
        }
    }
    let rank = |p: &PathBuf| tuning(p).steps;
    found.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| a.cmp(b)));
    found.dedup();
    found
}

/// The model to use: the one picked, else the quickest in the folder.
pub fn find_model(setup: &Setup, folder: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = &setup.model {
        return path.is_file().then(|| path.clone());
    }
    folder.and_then(|dir| find_models(dir).into_iter().next())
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

pub fn prompt_for(words: &str) -> String {
    PROMPT.replace("{}", words.trim())
}

/// The program's arguments for one picture.
pub fn arguments(
    model: &Path,
    words: &str,
    output: &Path,
    setup: &Setup,
    seed: u32,
    tiny_decoder: Option<&Path>,
) -> Vec<OsString> {
    let tune = tuning(model);
    let steps = if setup.steps > 0 {
        setup.steps
    } else {
        tune.steps
    };
    let side = setup.side.clamp(256, 1024) / 64 * 64;
    let mut args: Vec<OsString> = vec![
        "-m".into(),
        model.into(),
        "-p".into(),
        prompt_for(words).into(),
        "-n".into(),
        NEGATIVE.into(),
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
        // Wraps the picture round both ways as it is drawn, so its edges
        // meet without a seam.
        "--circular".into(),
    ];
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
        "sd-cli (stable-diffusion.cpp) not found · put it in the ai folder or pick it under AI setup".to_string()
    })?;
    let model = find_model(setup, folder).ok_or_else(|| {
        "No image model · put one (SDXS-512, SD-Turbo) in the ai folder or pick it under AI setup".to_string()
    })?;
    let seed = setup.seed.unwrap_or_else(|| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.subsec_nanos());
        nanos % 1_000_000_007
    });
    let output = scratch_file();
    let decoder = find_tiny_decoder(&model);
    let args = arguments(&model, words, &output, setup, seed, decoder.as_deref());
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
    without_broad_light(&mut flat, w, h, 0.9);
    // Use the full range, ignoring the odd speck at either end.
    let mut sorted = flat.clone();
    sorted.sort_by(f32::total_cmp);
    let lo = sorted[sorted.len() / 100];
    let hi = sorted[sorted.len() - 1 - sorted.len() / 100];
    if hi - lo < 1e-3 {
        return Err("Picture came out as one flat shade · try other words".into());
    }
    let stretched: Vec<f32> = flat
        .iter()
        .map(|v| ((v - lo) / (hi - lo)).clamp(0.0, 1.0))
        .collect();
    let smooth = wrapped_blur(&stretched, w, h, 1);
    let soft: Vec<f32> = stretched
        .iter()
        .zip(&smooth)
        .map(|(a, b)| 0.4 * a + 0.6 * b)
        .collect();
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
