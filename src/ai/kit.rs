//! Amber's drawing model, fetched when the person asks for it.
//!
//! The model is FLUX.2 [klein] 4B by Black Forest Labs, with Qwen3 4B by
//! Alibaba's Qwen team to read the words and Black Forest Labs' small
//! decoder to finish the picture. All three are free for any use under the
//! Apache License 2.0. stable-diffusion.cpp, under the MIT licence, runs
//! them. Each file comes from its publisher's page on GitHub or Hugging
//! Face, at the version tried with Amber, and is only used when all of it
//! matches the checksum written down here. Nothing is sent but the requests
//! for the files.
//!
//! The system's own curl does the downloading, so a download that stops
//! half way carries on where it left off, through whatever proxy and
//! certificates the system uses.

use crate::csg::CancelToken;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// One file of the kit.
struct Item {
    /// What it is, for the person.
    what: &'static str,
    /// The name it goes by in Amber's folder.
    name: &'static str,
    url: &'static str,
    bytes: u64,
    sha256: &'static str,
}

/// stable-diffusion.cpp for this system, if a build is offered for it. The
/// Vulkan builds run on any recent graphics card, and on the processor
/// without one.
const PROGRAM: Option<Item> = if cfg!(all(windows, target_arch = "x86_64")) {
    Some(Item {
        what: "the drawing program",
        name: "stable-diffusion.cpp-8dfbec8.zip",
        url: "https://github.com/leejet/stable-diffusion.cpp/releases/download/master-1226-8dfbec8/sd-master-8dfbec8-bin-win-vulkan-x64.zip",
        bytes: 32_653_990,
        sha256: "38932aa5a44f4bd5a5fe13f0193ee32e3e95e2bf90b7f817dbba83a19d73796a",
    })
} else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    Some(Item {
        what: "the drawing program",
        name: "stable-diffusion.cpp-8dfbec8.zip",
        url: "https://github.com/leejet/stable-diffusion.cpp/releases/download/master-1226-8dfbec8/sd-master-8dfbec8-bin-Linux-Ubuntu-24.04-x86_64-vulkan.zip",
        bytes: 45_942_879,
        sha256: "12f601284a97664ddfc38832f49e7e49eb490eaead08eb4234b27148137baa19",
    })
} else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    Some(Item {
        what: "the drawing program",
        name: "stable-diffusion.cpp-8dfbec8.zip",
        url: "https://github.com/leejet/stable-diffusion.cpp/releases/download/master-1226-8dfbec8/sd-master-8dfbec8-bin-Darwin-macOS-26.7.3-arm64.zip",
        bytes: 48_520_692,
        sha256: "1239dde77a5a1d26df0d2fd43ca47e2b4b318444e8227a74236b900cc6d05076",
    })
} else {
    None
};

const MODEL: [Item; 3] = [
    Item {
        what: "FLUX.2 [klein] 4B",
        name: "flux-2-klein-4b-Q4_0.gguf",
        url: "https://huggingface.co/leejet/FLUX.2-klein-4B-GGUF/resolve/3b1f5a9dc3abb32238b053aeb3d823c30afdacbd/flux-2-klein-4b-Q4_0.gguf",
        bytes: 2_460_378_560,
        sha256: "d1023499ef3f2f82ff7c50e6778495195c1b6cc34835741778868428111f9ff4",
    },
    Item {
        what: "Qwen3 4B, which reads the words",
        name: "Qwen3-4B-Q4_K_M.gguf",
        url: "https://huggingface.co/unsloth/Qwen3-4B-GGUF/resolve/22c9fc8a8c7700b76a1789366280a6a5a1ad1120/Qwen3-4B-Q4_K_M.gguf",
        bytes: 2_497_281_312,
        sha256: "f6f851777709861056efcdad3af01da38b31223a3ba26e61a4f8bf3a2195813a",
    },
    Item {
        what: "the FLUX.2 picture decoder",
        name: "flux2-small-decoder.safetensors",
        url: "https://huggingface.co/black-forest-labs/FLUX.2-small-decoder/resolve/a3efc24f613ef42d9428af62fdbd6f5fd8856c4a/full_encoder_small_decoder.safetensors",
        bytes: 249_519_092,
        sha256: "ea4273f02d1fafbf8e1d1c2cf6018ed8748652eb0bf34f2dd91171f16f15ab62",
    },
];

/// The folder the kit goes in, inside Amber's `ai` folder.
const DIR: &str = "flux2-klein";

/// Where the files came from, left beside them.
const ABOUT: &str = "\
Amber's drawing model

flux-2-klein-4b-Q4_0.gguf
  FLUX.2 [klein] 4B by Black Forest Labs, made smaller by leejet
  https://huggingface.co/black-forest-labs/FLUX.2-klein-4B
  Apache License 2.0
Qwen3-4B-Q4_K_M.gguf
  Qwen3 4B by the Qwen team at Alibaba Cloud, made smaller by unsloth
  https://huggingface.co/Qwen/Qwen3-4B
  Apache License 2.0
flux2-small-decoder.safetensors
  FLUX.2 small decoder by Black Forest Labs
  https://huggingface.co/black-forest-labs/FLUX.2-small-decoder
  Apache License 2.0
stable-diffusion.cpp
  https://github.com/leejet/stable-diffusion.cpp
  MIT License, in the program's own folder

The licences' full words are at https://www.apache.org/licenses/LICENSE-2.0
and in stable-diffusion.cpp.txt. You may delete this folder at any time;
Amber offers to fetch it again.
";

/// How far the fetching has got.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fetched {
    /// What is being fetched, or being done with it.
    pub what: String,
    pub done: u64,
    pub of: u64,
}

pub type Shared = Arc<Mutex<Fetched>>;

/// Whether this system has a build of the program to fetch.
pub fn offered() -> bool {
    PROGRAM.is_some()
}

/// How much there is to fetch, in bytes.
pub fn size() -> u64 {
    MODEL.iter().chain(PROGRAM.iter()).map(|i| i.bytes).sum()
}

/// The kit's folder, in Amber's `ai` folder.
pub fn dir(folder: &Path) -> PathBuf {
    folder.join(DIR)
}

/// Where the program is unpacked.
fn program_dir(folder: &Path) -> PathBuf {
    dir(folder).join("program")
}

fn program_file(folder: &Path) -> PathBuf {
    program_dir(folder).join(if cfg!(windows) {
        "sd-cli.exe"
    } else {
        "sd-cli"
    })
}

/// Whether a file of the kit is there, whole. Files are only given their
/// names once they have been checked, so their length is enough.
fn whole(dir: &Path, item: &Item) -> bool {
    std::fs::metadata(dir.join(item.name)).is_ok_and(|m| m.len() == item.bytes)
}

/// The kit's model, once all of the kit is there.
pub fn model(folder: &Path) -> Option<PathBuf> {
    let dir = dir(folder);
    (program_file(folder).is_file() && MODEL.iter().all(|i| whole(&dir, i)))
        .then(|| dir.join(MODEL[0].name))
}

/// Deletes the kit. It can be fetched again.
pub fn remove(folder: &Path) -> Result<(), String> {
    let dir = dir(folder);
    if !dir.exists() {
        return Ok(());
    }
    std::fs::remove_dir_all(&dir).map_err(|e| format!("Could not delete {}: {e}", dir.display()))
}

/// The system's curl.
fn curl() -> Command {
    if cfg!(windows) {
        // The one Windows comes with, not whichever is first on the path.
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        Command::new(PathBuf::from(root).join("System32").join("curl.exe"))
    } else {
        Command::new("curl")
    }
}

fn quiet(command: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

fn say(progress: &Shared, what: &str, done: u64) {
    if let Ok(mut p) = progress.lock() {
        p.what = what.to_string();
        p.done = done;
    }
}

/// Reads a whole file through SHA-256, stopping if asked to.
fn checksum(path: &Path, cancel: &CancelToken) -> Result<String, String> {
    let mut file =
        std::fs::File::open(path).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        if cancel.is_cancelled() {
            return Err("Stopped.".into());
        }
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("Could not read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

fn length(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| m.len())
}

/// Runs curl once, adding what it sends to the end of `part`. The data comes
/// through Amber rather than from curl straight to the file, so when Amber
/// closes, curl has nobody to send to and stops too.
fn pull(
    item: &Item,
    part: &Path,
    before: u64,
    progress: &Shared,
    cancel: &CancelToken,
) -> Result<(), String> {
    let start = length(part);
    let mut to = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(part)
        .map_err(|e| format!("Could not write {}: {e}", part.display()))?;
    let mut command = curl();
    command
        .args(["--location", "--fail", "--silent", "--show-error"])
        .args(["--proto", "=https", "--proto-redir", "=https"])
        .args([
            "--connect-timeout",
            "20",
            "--speed-limit",
            "1024",
            "--speed-time",
            "60",
        ])
        .args(["--user-agent", "Amber"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if start > 0 {
        command.arg("--continue-at").arg(start.to_string());
    }
    let mut child = quiet(command.arg(item.url))
        .spawn()
        .map_err(|e| format!("Could not start curl, which fetches files: {e}"))?;
    let (out, err) = (child.stdout.take(), child.stderr.take());
    let (Some(mut out), Some(mut err)) = (out, err) else {
        let _ = child.kill();
        return Err("Could not listen to curl".into());
    };
    let complaint = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = err.read_to_string(&mut text);
        text
    });
    let (most, what, shared) = (item.bytes, item.what, Arc::clone(progress));
    let writer = std::thread::spawn(move || -> Result<(), String> {
        let mut buf = vec![0u8; 1 << 18];
        let mut done = start;
        loop {
            let n = out
                .read(&mut buf)
                .map_err(|e| format!("The download broke off: {e}"))?;
            if n == 0 {
                return Ok(());
            }
            done += n as u64;
            if done > most {
                return Err("more came than its makers published".into());
            }
            to.write_all(&buf[..n])
                .map_err(|e| format!("Could not write the file: {e}"))?;
            say(&shared, what, before + done);
        }
    });
    let status = loop {
        if cancel.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            let _ = writer.join();
            return Err("Stopped.".into());
        }
        if writer.is_finished() {
            // Nothing more to write: either all came, or curl is cut short.
            break child.wait();
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let wrote = writer
        .join()
        .unwrap_or_else(|_| Err("the download broke off".into()));
    if let Err(err) = wrote {
        let _ = child.kill();
        return Err(err);
    }
    match status {
        Ok(status) if status.success() => Ok(()),
        Ok(_) | Err(_) => {
            let said = complaint.join().unwrap_or_default();
            let said = said.lines().last().unwrap_or_default();
            Err(said.trim_start_matches("curl: ").trim().to_string())
        }
    }
}

/// Fetches one file to `to`, carrying on from what an earlier try left, and
/// keeps it only if it is exactly the file expected.
fn fetch_one(
    item: &Item,
    to: &Path,
    before: u64,
    progress: &Shared,
    cancel: &CancelToken,
) -> Result<(), String> {
    let part = to.with_extension("part");
    if length(&part) > item.bytes {
        let _ = std::fs::remove_file(&part);
    }
    // Cut off, it carries on from what came, until nothing more does.
    let mut stuck = 0;
    while length(&part) < item.bytes {
        let had = length(&part);
        say(progress, item.what, before + had);
        let Err(err) = pull(item, &part, before, progress, cancel) else {
            if length(&part) < item.bytes {
                stuck += 1;
            }
            if stuck > 4 {
                return Err(format!(
                    "{} keeps arriving short · try again later",
                    item.what
                ));
            }
            continue;
        };
        if err == "Stopped." {
            return Err(err);
        }
        stuck = if length(&part) > had { 1 } else { stuck + 1 };
        if stuck > 4 {
            return Err(format!(
                "Could not fetch {} · {err} · what came is kept, so trying again carries on",
                item.what
            ));
        }
        let pause = Instant::now();
        while pause.elapsed() < Duration::from_secs(2 * stuck) {
            if cancel.is_cancelled() {
                return Err("Stopped.".into());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    say(progress, "Checking every byte", before + item.bytes);
    if checksum(&part, cancel)? != item.sha256 {
        let _ = std::fs::remove_file(&part);
        return Err(format!(
            "{} came out different from what its makers published and was deleted · try again",
            item.what
        ));
    }
    std::fs::rename(&part, to).map_err(|e| format!("Could not keep {}: {e}", to.display()))
}

/// Unpacks the program, never outside its folder.
fn unpack(zip: &Path, into: &Path) -> Result<(), String> {
    const MOST: u64 = 1 << 30;
    let fail = |e: &dyn std::fmt::Display| format!("Could not unpack the drawing program: {e}");
    let file = std::fs::File::open(zip).map_err(|e| fail(&e))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| fail(&e))?;
    // Into a folder beside it first, so a stopped unpacking never looks done.
    let fresh = into.with_extension("new");
    let _ = std::fs::remove_dir_all(&fresh);
    let mut total = 0u64;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| fail(&e))?;
        let Some(name) = entry.enclosed_name() else {
            return Err(fail(&"it holds a file meant for outside its folder"));
        };
        let out = fresh.join(name);
        if entry.is_dir() {
            std::fs::create_dir_all(&out).map_err(|e| fail(&e))?;
            continue;
        }
        total += entry.size();
        if total > MOST {
            return Err(fail(&"it is far bigger than it should be"));
        }
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent).map_err(|e| fail(&e))?;
        }
        let mut to = std::fs::File::create(&out).map_err(|e| fail(&e))?;
        std::io::copy(&mut (&mut entry).take(MOST), &mut to).map_err(|e| fail(&e))?;
        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&out, std::fs::Permissions::from_mode(mode | 0o600));
        }
    }
    // The program may sit in a folder of its own inside the zip.
    let name = if cfg!(windows) {
        "sd-cli.exe"
    } else {
        "sd-cli"
    };
    let found = if fresh.join(name).is_file() {
        fresh.clone()
    } else {
        std::fs::read_dir(&fresh)
            .map_err(|e| fail(&e))?
            .flatten()
            .map(|e| e.path())
            .find(|p| p.join(name).is_file())
            .ok_or_else(|| fail(&"there is no sd-cli in it"))?
    };
    let _ = std::fs::remove_dir_all(into);
    std::fs::rename(&found, into).map_err(|e| fail(&e))?;
    let _ = std::fs::remove_dir_all(&fresh);
    Ok(())
}

/// Fetches whatever of the kit is missing from Amber's `ai` folder, and
/// returns its model once everything is there. Stopped or cut off, it
/// carries on next time.
pub fn fetch(folder: &Path, progress: &Shared, cancel: &CancelToken) -> Result<PathBuf, String> {
    let Some(program) = &PROGRAM else {
        return Err("There is no build of the drawing program for this system".into());
    };
    let dir = dir(folder);
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not make {}: {e}", dir.display()))?;
    let _ = std::fs::write(dir.join("ABOUT.txt"), ABOUT);
    if let Ok(mut p) = progress.lock() {
        *p = Fetched {
            what: "Starting".into(),
            done: 0,
            of: size(),
        };
    }
    let mut before = 0;
    if !program_file(folder).is_file() {
        let zip = dir.join(program.name);
        if !zip.is_file() {
            fetch_one(program, &zip, before, progress, cancel)?;
        }
        say(
            progress,
            "Unpacking the drawing program",
            before + program.bytes,
        );
        unpack(&zip, &program_dir(folder))?;
        let _ = std::fs::remove_file(&zip);
    }
    before += program.bytes;
    for item in &MODEL {
        let to = dir.join(item.name);
        if !whole(&dir, item) {
            fetch_one(item, &to, before, progress, cancel)?;
        }
        before += item.bytes;
    }
    say(progress, "Ready", size());
    model(folder).ok_or_else(|| "The drawing model is not all there · try again".into())
}

/// Bytes a second since the last look, for showing the speed.
pub struct Speed {
    at: Instant,
    done: u64,
    per_second: f64,
}

impl Speed {
    pub fn new() -> Self {
        Speed {
            at: Instant::now(),
            done: 0,
            per_second: 0.0,
        }
    }

    /// Takes in how far it has got, and gives a steady speed.
    pub fn seen(&mut self, done: u64) -> f64 {
        let seconds = self.at.elapsed().as_secs_f64();
        if done < self.done {
            *self = Speed {
                done,
                ..Speed::new()
            };
        } else if seconds > 0.5 {
            let now = (done - self.done) as f64 / seconds;
            self.per_second = if self.per_second == 0.0 {
                now
            } else {
                self.per_second * 0.7 + now * 0.3
            };
            self.at = Instant::now();
            self.done = done;
        }
        self.per_second
    }
}

impl Default for Speed {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("amber-kit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn every_file_is_pinned_to_one_version_over_https() {
        for item in MODEL.iter().chain(PROGRAM.iter()) {
            assert!(item.url.starts_with("https://"), "{}", item.url);
            assert_eq!(item.sha256.len(), 64, "{}", item.name);
            assert!(item.sha256.bytes().all(|b| b.is_ascii_hexdigit()));
            // A branch can move; a release or a commit cannot.
            assert!(!item.url.contains("/resolve/main/"), "{}", item.url);
            assert!(!item.url.contains("/latest/"), "{}", item.url);
        }
        assert!(size() > 5_000_000_000);
    }

    #[test]
    fn a_file_is_kept_only_when_it_matches() {
        let dir = scratch("match");
        let good = b"the right bytes";
        let sum: String = Sha256::digest(good)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let item = Item {
            what: "a test",
            name: "test.bin",
            url: "https://example.invalid/test.bin",
            bytes: good.len() as u64,
            sha256: Box::leak(sum.into_boxed_str()),
        };
        let to = dir.join("test.bin");
        let progress = Shared::default();
        let cancel = CancelToken::new();
        // All of it came already: only the check is left, and it passes.
        std::fs::write(to.with_extension("part"), good).unwrap();
        fetch_one(&item, &to, 0, &progress, &cancel).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), good);
        // The same length with one byte wrong is thrown away.
        let mut bad = good.to_vec();
        bad[3] ^= 1;
        std::fs::write(dir.join("other.part"), &bad).unwrap();
        let err = fetch_one(&item, &dir.join("other.bin"), 0, &progress, &cancel).unwrap_err();
        assert!(err.contains("try again"), "{err}");
        assert!(!dir.join("other.bin").exists() && !dir.join("other.part").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_program_unpacks_from_a_folder_of_its_own() {
        let dir = scratch("unpack");
        let zip_path = dir.join("program.zip");
        let exe = if cfg!(windows) {
            "sd-cli.exe"
        } else {
            "sd-cli"
        };
        {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
            let plain = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            for (name, body) in [
                (format!("bin/{exe}"), "run"),
                ("bin/ggml.dll".into(), "lib"),
            ] {
                zip.start_file(name, plain).unwrap();
                zip.write_all(body.as_bytes()).unwrap();
            }
            zip.finish().unwrap();
        }
        let into = dir.join("program");
        unpack(&zip_path, &into).unwrap();
        assert_eq!(std::fs::read(into.join(exe)).unwrap(), b"run");
        assert_eq!(std::fs::read(into.join("ggml.dll")).unwrap(), b"lib");
        assert!(!dir.join("program.new").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_counts_only_at_its_full_length() {
        let dir = scratch("whole");
        let item = Item {
            what: "a test",
            name: "part.gguf",
            url: "https://example.invalid/part.gguf",
            bytes: 10,
            sha256: "",
        };
        assert!(!whole(&dir, &item));
        std::fs::write(dir.join(item.name), b"12345").unwrap();
        assert!(!whole(&dir, &item));
        std::fs::write(dir.join(item.name), b"1234567890").unwrap();
        assert!(whole(&dir, &item));
        // A folder with only some of the kit has no model to use, and
        // deleting it leaves nothing behind.
        std::fs::create_dir_all(program_dir(&dir)).unwrap();
        std::fs::write(program_file(&dir), b"run").unwrap();
        assert_eq!(model(&dir), None);
        remove(&dir).unwrap();
        assert!(!super::dir(&dir).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
