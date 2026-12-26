//! Newer versions of Amber: asking GitHub whether there is one, fetching it,
//! trying it out and putting it in this one's place.
//!
//! Amber speaks no HTTPS of its own, since printers do not. Windows, macOS
//! and nearly every Linux come with curl, which uses the system's own
//! certificates, so that does the fetching.
//!
//! Nothing is replaced until the new version has matched the checksum GitHub
//! gives for it, said which version it is and opened its window. The version
//! before is kept, to go back to.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::fmt;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

const LATEST: &str =
    "https://api.github.com/repos/krickatthedisco/universal-resin-slicer/releases/latest";
const DOWNLOADS: &str =
    "https://github.com/krickatthedisco/universal-resin-slicer/releases/download/";
/// Where a person can fetch a new version themselves.
pub const PAGE: &str = "https://github.com/krickatthedisco/universal-resin-slicer/releases/latest";
/// Tries the whole thing out against a server on this very computer.
const TRIAL: &str = "AMBER_UPDATES_FROM";
/// In a trial, the version to pass for, so that a build can update to
/// itself, and whether to do without a window, on a computer that shows none.
const TRIAL_AS: &str = "AMBER_UPDATES_AS";
const TRIAL_BLIND: &str = "AMBER_UPDATES_BLIND";
/// The most a download may hold: several times what Amber does.
const MOST_BYTES: u64 = 512 * 1024 * 1024;

/// The file of a release that is for this system, if there is one Amber can
/// put in its own place.
const FILE: Option<&str> = if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
    Some("amber.exe")
} else if cfg!(target_os = "macos") {
    Some("Amber-macos.dmg")
} else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    Some("amber-linux-x86_64.tar.gz")
} else {
    None
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(u32, u32, u32);

impl Version {
    pub fn this() -> Self {
        Self::parse(crate::VERSION).unwrap_or(Version(0, 0, 0))
    }

    /// Reads "0.6.10" or "v0.6.10".
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.trim().trim_start_matches('v').split('.');
        let mut next = || parts.next()?.parse().ok();
        let version = Version(next()?, next()?, next()?);
        parts.next().is_none().then_some(version)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// What to do about a new version when Amber opens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Say there is one, and leave it to the person.
    #[default]
    Ask,
    /// Install it, for people who chose that.
    Auto,
    /// Never look.
    Off,
}

/// What is remembered between starts, in `updates.json` beside the settings.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Memory {
    pub mode: Mode,
    /// A version the person went back from or does not want.
    pub skip: String,
    /// The version kept to go back to.
    pub previous: String,
}

impl Memory {
    fn path() -> Option<PathBuf> {
        Some(crate::data_dir()?.join("updates.json"))
    }

    pub fn load() -> Self {
        Self::path()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        if let Some(path) = Self::path()
            && let Ok(raw) = serde_json::to_vec_pretty(self)
        {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = crate::mesh::write_atomic(&path, &raw);
        }
    }

    /// The version kept to go back to, if its program is still there.
    pub fn kept(&self) -> Option<Version> {
        Version::parse(&self.previous).filter(|_| kept_program().is_some_and(|p| p.exists()))
    }
}

/// A version newer than this one.
#[derive(Clone, Debug, PartialEq)]
pub struct Newer {
    pub version: Version,
    /// What is new in it, as plain text.
    pub notes: String,
    /// The file for this system, unless this system has to fetch it by hand.
    file: Option<File>,
}

#[derive(Clone, Debug, PartialEq)]
struct File {
    url: String,
    size: u64,
    sha256: String,
}

impl Newer {
    /// Amber can put this version in its own place.
    pub fn installs(&self) -> bool {
        self.file.is_some()
    }
}

/// Where new versions come from: GitHub, or for a trial this very computer.
struct Source {
    latest: String,
    downloads: String,
    schemes: &'static str,
}

fn source() -> Source {
    if let Ok(at) = std::env::var(TRIAL)
        && let Some(rest) = at.strip_prefix("http://127.0.0.1:")
        && let Some((port, _)) = rest.split_once('/')
        && port.parse::<u16>().is_ok()
    {
        return Source {
            downloads: format!("http://127.0.0.1:{port}/"),
            latest: at,
            schemes: "=http",
        };
    }
    Source {
        latest: LATEST.into(),
        downloads: DOWNLOADS.into(),
        schemes: "=https",
    }
}

/// True while a trial server on this computer stands in for GitHub.
pub fn on_trial() -> bool {
    source().latest != LATEST
}

/// In a trial, the version to pass for.
fn passes_for() -> Option<Version> {
    let named = std::env::var(TRIAL_AS).ok()?;
    Version::parse(&named).filter(|_| on_trial())
}

/// How an update is getting on, read by the window while it runs.
#[derive(Default)]
pub struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
    /// Set to give up.
    pub stop: AtomicBool,
}

impl Progress {
    fn check(&self) -> Result<(), String> {
        if self.stop.load(Ordering::Relaxed) {
            Err("Stopped".into())
        } else {
            Ok(())
        }
    }
}

/// Asks whether there is a version newer than this one.
pub fn check() -> Result<Option<Newer>, String> {
    let source = source();
    let child = curl(source.schemes)
        .args(["--max-time", "60", "--max-filesize", "8000000"])
        .args(["--header", "Accept: application/vnd.github+json"])
        .arg(&source.latest)
        .spawn()
        .map_err(no_curl)?;
    let (ok, out, err) = finish(child, Duration::from_secs(90))?;
    if !ok {
        return Err(format!("Cannot ask about new versions: {}", told(&err)));
    }
    let this = passes_for().unwrap_or(Version::this());
    read_release(&out, this, &source.downloads)
}

/// Reads GitHub's answer about the latest release.
fn read_release(raw: &[u8], this: Version, downloads: &str) -> Result<Option<Newer>, String> {
    #[derive(Deserialize)]
    struct Release {
        tag_name: String,
        #[serde(default)]
        body: Option<String>,
        #[serde(default)]
        draft: bool,
        #[serde(default)]
        prerelease: bool,
        #[serde(default)]
        assets: Vec<Asset>,
    }
    #[derive(Deserialize)]
    struct Asset {
        name: String,
        size: u64,
        #[serde(default)]
        digest: Option<String>,
        browser_download_url: String,
    }
    let release: Release = serde_json::from_slice(raw)
        .map_err(|_| "The answer about new versions makes no sense".to_string())?;
    let Some(version) = Version::parse(&release.tag_name) else {
        return Ok(None);
    };
    if release.draft || release.prerelease || version <= this {
        return Ok(None);
    }
    let file = match FILE {
        None => None,
        Some(name) => {
            // A release is out some minutes before its files are.
            let Some(asset) = release.assets.into_iter().find(|a| a.name == name) else {
                return Ok(None);
            };
            let sha256 = asset
                .digest
                .as_deref()
                .and_then(|d| d.strip_prefix("sha256:"))
                .filter(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
                .ok_or("The new version comes without a checksum")?
                .to_ascii_lowercase();
            if !asset.browser_download_url.starts_with(downloads)
                || asset.size == 0
                || asset.size > MOST_BYTES
            {
                return Err("The new version is not where it should be".into());
            }
            Some(File {
                url: asset.browser_download_url,
                size: asset.size,
                sha256,
            })
        }
    };
    Ok(Some(Newer {
        version,
        notes: plain(release.body.as_deref().unwrap_or_default()),
        file,
    }))
}

/// Release notes without their marks for headings and bold.
fn plain(notes: &str) -> String {
    let lines: Vec<String> = notes
        .lines()
        .filter(|line| !line.contains("Generated with"))
        .map(|line| {
            let line = line.replace("**", "").replace('`', "");
            let line = line.trim_end();
            match line.trim_start_matches('#') {
                short if short.len() < line.len() => short.trim().to_string(),
                _ => match line.strip_prefix("- ") {
                    Some(item) => format!("• {item}"),
                    None => line.to_string(),
                },
            }
        })
        .collect();
    lines.join("\n").trim().to_string()
}

/// Fetches a version, tries it out and puts it in this one's place. This one
/// runs on; the new one is there from the next start.
pub fn install(newer: &Newer, progress: &Progress) -> Result<(), String> {
    let file = newer
        .file
        .as_ref()
        .ok_or("Fetch the new version from the download page")?;
    let home = home()?;
    let _only = only_one()?;
    // Another window may have been quicker.
    if passes_for().is_none() && says_version(&program_in(&home), newer.version).is_ok() {
        return Ok(());
    }
    let work = Workplace::beside(&home)?;
    let packed = work.dir.join("download");
    fetch(file, &packed, progress, source().schemes)?;
    let fresh = unpack(&packed, &work, &home)?;
    let _ = std::fs::remove_file(&packed);
    progress.check()?;
    replace(&home, &fresh, newer.version, &work)?;
    Ok(())
}

/// Puts the version kept from before back in this one's place.
pub fn go_back(version: Version) -> Result<(), String> {
    let home = home()?;
    let _only = only_one()?;
    let kept = kept_program().ok_or("No version is kept")?;
    let work = Workplace::beside(&home)?;
    let fresh = work.dir.join(name_of(&home));
    copy_program(&kept, &fresh)?;
    replace(&home, &fresh, version, &work)
}

/// Tries `fresh` out, keeps the version at `home` to go back to, and swaps
/// the two.
fn replace(home: &Path, fresh: &Path, version: Version, work: &Workplace) -> Result<(), String> {
    let blind = on_trial() && std::env::var_os(TRIAL_BLIND).is_some();
    let program = program_in(fresh);
    let fit = says_version(&program, version).and_then(|()| {
        if blind {
            return Ok(());
        }
        opens_window(&program)
    });
    if let Err(unfit) = fit {
        // Not to be offered again at every start, only to fail the same way.
        let mut memory = Memory::load();
        memory.skip = version.to_string();
        memory.save();
        return Err(unfit);
    }
    // The version there now, which is this one unless another window has
    // replaced it since.
    let old = version_of(&program_in(home)).unwrap_or(Version::this());
    let mut memory = Memory::load();
    memory.previous = match keep(home) {
        Ok(()) => old.to_string(),
        Err(_) => String::new(),
    };
    let aside = work.dir.join("old");
    // A program that runs can be renamed, on every system.
    std::fs::rename(home, &aside).map_err(|e| format!("Cannot replace {}: {e}", home.display()))?;
    if let Err(e) = std::fs::rename(fresh, home) {
        let _ = std::fs::rename(&aside, home);
        return Err(format!("Cannot put the new version in place: {e}"));
    }
    memory.save();
    Ok(())
}

/// This copy of Amber on the disk: the program, or on a Mac all of Amber.app.
/// Worked out once, since a program that was replaced loses track of itself.
pub fn home() -> Result<PathBuf, String> {
    static HOME: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    HOME.get_or_init(|| {
        if FILE.is_none() {
            return Err("Fetch the new version from the download page".into());
        }
        let exe = std::env::current_exe().map_err(|e| format!("Cannot find Amber: {e}"))?;
        if !cfg!(target_os = "macos") {
            return Ok(exe);
        }
        let app = exe
            .ancestors()
            .find(|dir| dir.extension() == Some(OsStr::new("app")))
            .ok_or("This Amber is not in an Amber.app")?;
        // macOS runs an app from a read-only place until it has been moved.
        if app
            .components()
            .any(|c| c.as_os_str() == "AppTranslocation")
        {
            return Err("Move Amber to Applications first, and it can update itself".into());
        }
        Ok(app.to_path_buf())
    })
    .clone()
}

/// The program inside `home`.
fn program_in(home: &Path) -> PathBuf {
    if home.extension() == Some(OsStr::new("app"))
        || home.file_name() == Some(OsStr::new("old")) && home.is_dir()
    {
        home.join("Contents/MacOS/amber")
    } else {
        home.to_path_buf()
    }
}

static AGAIN: AtomicBool = AtomicBool::new(false);

/// Starts the version that is in place once this window has closed, with the
/// work kept from it.
pub fn start_again_later() {
    AGAIN.store(true, Ordering::Relaxed);
}

/// The last thing Amber does, once everything it had open is on the disk.
pub fn start_again() -> Result<(), String> {
    if !AGAIN.load(Ordering::Relaxed) {
        return Ok(());
    }
    let home = home()?;
    let mut command = Command::new(program_in(&home));
    command.env(RESTORE, "1");
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Cannot start {}: {e}", home.display()))
}

/// Set for an Amber started in place of one that closed to be updated: it
/// opens what that one had open, without asking.
const RESTORE: &str = "AMBER_RESTORE";

pub fn takes_over() -> bool {
    std::env::var_os(RESTORE).is_some()
}

/// A folder beside Amber for the new version, so that putting it in place is
/// only a change of name.
struct Workplace {
    dir: PathBuf,
}

const WORKPLACE: &str = "amber-update-";

impl Workplace {
    fn beside(home: &Path) -> Result<Self, String> {
        let parent = home.parent().ok_or("Amber is nowhere")?;
        clear_away(parent);
        // The one a running program was moved to stays until it closes.
        let dir = (0..100)
            .map(|n| parent.join(format!("{WORKPLACE}{}{n:02}", std::process::id())))
            .find(|dir| !dir.exists())
            .ok_or("Close Amber and try again")?;
        std::fs::create_dir(&dir).map_err(|e| {
            format!(
                "Amber may not change {} ({e}) · fetch the new version from the download page",
                parent.display()
            )
        })?;
        Ok(Self { dir })
    }
}

impl Drop for Workplace {
    fn drop(&mut self) {
        clear(&self.dir);
    }
}

/// Removes what updates left beside Amber. The program that was replaced
/// cannot go while it still runs, so the next start does this again.
pub fn tidy() {
    if let Ok(home) = home()
        && let Some(parent) = home.parent()
        && let Ok(_only) = only_one()
    {
        clear_away(parent);
    }
}

fn clear_away(parent: &Path) {
    for entry in std::fs::read_dir(parent).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let ours = name
            .to_str()
            .and_then(|n| n.strip_prefix(WORKPLACE))
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()));
        if ours && entry.file_type().is_ok_and(|t| t.is_dir()) {
            clear(&entry.path());
        }
    }
}

/// Removes the files an update makes, and the folder once it is empty. A
/// file of anyone else's in it stays, and the folder with it.
fn clear(dir: &Path) {
    for name in ["download", "old", "amber.exe", "amber", "Amber.app"] {
        let path = dir.join(name);
        let _ = if path.is_dir() {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_file(path)
        };
    }
    let _ = std::fs::remove_dir(dir);
}

/// Held while an update runs, so two windows do not work on one at once.
fn only_one() -> Result<std::fs::File, String> {
    let dir = crate::data_dir().ok_or("Amber has no settings folder")?;
    let _ = std::fs::create_dir_all(&dir);
    let file = std::fs::File::create(dir.join("updates.lock")).map_err(|e| e.to_string())?;
    file.try_lock()
        .map_err(|_| "Another Amber window is updating")?;
    Ok(file)
}

fn name_of(home: &Path) -> &OsStr {
    if cfg!(target_os = "windows") {
        OsStr::new("amber.exe")
    } else if home.extension() == Some(OsStr::new("app")) {
        OsStr::new("Amber.app")
    } else {
        OsStr::new("amber")
    }
}

/// Where the version before is kept.
fn kept_program() -> Option<PathBuf> {
    let home = home().ok()?;
    Some(crate::data_dir()?.join("previous").join(name_of(&home)))
}

fn keep(home: &Path) -> Result<(), String> {
    let to = kept_program().ok_or("Amber has no settings folder")?;
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    if to.is_dir() {
        std::fs::remove_dir_all(&to).map_err(|e| e.to_string())?;
    }
    copy_program(home, &to)
}

fn copy_program(from: &Path, to: &Path) -> Result<(), String> {
    if from.is_dir() {
        // Keeps the links and rights inside an app, which its seal covers.
        return run(
            Command::new("/usr/bin/ditto").arg(from).arg(to),
            Duration::from_secs(120),
        );
    }
    std::fs::copy(from, to)
        .map(|_| ())
        .map_err(|e| format!("Cannot copy {}: {e}", from.display()))
}

/// Downloads a file and holds it to its size and checksum.
fn fetch(file: &File, to: &Path, progress: &Progress, schemes: &str) -> Result<(), String> {
    progress.done.store(0, Ordering::Relaxed);
    progress.total.store(file.size, Ordering::Relaxed);
    let mut child = curl(schemes)
        .args(["--speed-limit", "500", "--speed-time", "60"])
        .args(["--max-filesize", &file.size.to_string()])
        .arg("--output")
        .arg(to)
        .arg(&file.url)
        .spawn()
        .map_err(no_curl)?;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => return Err(e.to_string()),
        }
        if let Err(stopped) = progress.check() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(stopped);
        }
        let got = std::fs::metadata(to).map_or(0, |m| m.len());
        progress.done.store(got, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(100));
    };
    if !status.success() {
        let mut err = Vec::new();
        if let Some(mut said) = child.stderr.take() {
            let _ = said.read_to_end(&mut err);
        }
        return Err(format!("The download failed: {}", told(&err)));
    }
    progress.done.store(file.size, Ordering::Relaxed);
    let (size, sum) = sum_of(to).map_err(|e| format!("Cannot read the download: {e}"))?;
    if size != file.size || sum != file.sha256 {
        return Err("The download is damaged: its checksum does not match".into());
    }
    Ok(())
}

fn sum_of(path: &Path) -> std::io::Result<(u64, String)> {
    let mut file = std::fs::File::open(path)?;
    let mut sum = Sha256::new();
    let mut size = 0;
    let mut chunk = vec![0; 1 << 20];
    loop {
        let n = file.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        sum.update(&chunk[..n]);
    }
    let hex = sum.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok((size, hex))
}

/// Takes the program out of a download, into the workplace.
fn unpack(packed: &Path, work: &Workplace, home: &Path) -> Result<PathBuf, String> {
    let fresh = work.dir.join(name_of(home));
    let long = Duration::from_secs(180);
    if cfg!(target_os = "macos") {
        let disk = work.dir.join("disk");
        let hdiutil = || Command::new("/usr/bin/hdiutil");
        run(
            hdiutil()
                .args([
                    "attach",
                    "-nobrowse",
                    "-readonly",
                    "-noverify",
                    "-mountpoint",
                ])
                .arg(&disk)
                .arg(packed),
            long,
        )?;
        let copied = copy_program(&disk.join("Amber.app"), &fresh);
        let _ = run(hdiutil().args(["detach", "-force"]).arg(&disk), long);
        let _ = std::fs::remove_dir(&disk);
        copied?;
    } else if cfg!(target_os = "linux") {
        // The archive holds one folder, with the program in it.
        run(
            Command::new("tar")
                .args(["-xzf"])
                .arg(packed)
                .arg("-C")
                .arg(&work.dir)
                .args(["--strip-components=1", "amber/amber"]),
            long,
        )?;
    } else {
        std::fs::rename(packed, &fresh).map_err(|e| e.to_string())?;
    }
    Ok(fresh)
}

/// The version a program says it is.
fn version_of(program: &Path) -> Result<Version, String> {
    let child = quiet(Command::new(program).arg("--version"))
        .spawn()
        .map_err(|e| format!("The new version does not start: {e}"))?;
    // The first start of a new program can wait a while on a virus check.
    let (ok, out, _) = finish(child, Duration::from_secs(120))?;
    String::from_utf8_lossy(&out)
        .trim()
        .strip_prefix("Amber ")
        .filter(|_| ok)
        .and_then(Version::parse)
        .ok_or_else(|| "The new version does not start".into())
}

fn says_version(program: &Path, wanted: Version) -> Result<(), String> {
    match version_of(program)? {
        version if version == wanted => Ok(()),
        version => Err(format!("The download is {version}, not {wanted}")),
    }
}

/// Opens the program's window off the screen and closes it again. One that
/// cannot do that here never takes this one's place.
fn opens_window(program: &Path) -> Result<(), String> {
    let mut child = quiet(Command::new(program).arg("--drive").stdin(Stdio::piped()))
        .env_remove("AMBER_DATA")
        .env_remove("AMBER_DRIVEN")
        .env_remove(RESTORE)
        .env_remove(TRIAL)
        .env_remove(TRIAL_AS)
        .spawn()
        .map_err(|e| format!("The new version does not start: {e}"))?;
    if let Some(mut say) = child.stdin.take() {
        let _ = say.write_all(b"list File\nquit\n");
    }
    let (ok, out, _) = finish(child, Duration::from_secs(120))?;
    let answered = String::from_utf8_lossy(&out)
        .lines()
        .next()
        .and_then(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .is_some_and(|answer| answer["ok"] == true);
    if ok && answered {
        Ok(())
    } else {
        Err("The new version does not open on this computer · this one stays".into())
    }
}

/// curl, with nothing of a person's own settings for it.
fn curl(schemes: &str) -> Command {
    let system = std::env::var_os("SystemRoot")
        .map(|root| Path::new(&root).join("System32").join("curl.exe"))
        .filter(|path| cfg!(target_os = "windows") && path.exists());
    let usual = Path::new("/usr/bin/curl");
    let program = system.unwrap_or_else(|| {
        if usual.exists() {
            usual.into()
        } else {
            "curl".into()
        }
    });
    let mut command = Command::new(program);
    command
        .arg("-q")
        .args(["--silent", "--show-error", "--fail", "--location"])
        .args(["--max-redirs", "5", "--connect-timeout", "20"])
        .args(["--proto", schemes, "--proto-redir", schemes, "--tlsv1.2"])
        .args(["--user-agent", "Amber"]);
    quiet(&mut command);
    command
}

/// No console window and no input, and what it says kept.
fn quiet(command: &mut Command) -> &mut Command {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped())
}

fn no_curl(err: std::io::Error) -> String {
    if err.kind() == std::io::ErrorKind::NotFound {
        "Looking for new versions needs curl, which this system does not have".into()
    } else {
        format!("curl does not start: {err}")
    }
}

/// The last line a program complained with.
fn told(err: &[u8]) -> String {
    let text = String::from_utf8_lossy(err);
    let line = text.lines().rfind(|l| !l.trim().is_empty());
    let line = line.unwrap_or("no reason given").trim();
    line.strip_prefix("curl: ").unwrap_or(line).to_string()
}

fn run(command: &mut Command, wait: Duration) -> Result<(), String> {
    let child = quiet(command)
        .stdin(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let (ok, _, err) = finish(child, wait)?;
    if ok { Ok(()) } else { Err(told(&err)) }
}

/// Waits for a program to end and gives what it said. One that takes too
/// long is ended.
fn finish(mut child: Child, wait: Duration) -> Result<(bool, Vec<u8>, Vec<u8>), String> {
    fn listen(from: Option<impl Read + Send + 'static>) -> std::sync::mpsc::Receiver<Vec<u8>> {
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut said = Vec::new();
            if let Some(from) = from {
                let _ = from.take(16 << 20).read_to_end(&mut said);
            }
            let _ = send.send(said);
        });
        receive
    }
    let (out, err) = (listen(child.stdout.take()), listen(child.stderr.take()));
    let end = Instant::now() + wait;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("No answer in time".into());
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    // Something it started may still hold the pipes open.
    let rest = Duration::from_secs(5);
    let out = out.recv_timeout(rest).unwrap_or_default();
    let err = err.recv_timeout(rest).unwrap_or_default();
    Ok((status.success(), out, err))
}

/// `amber update`: the same from the command line.
pub fn command(args: &[String]) -> anyhow::Result<()> {
    let fail = |e: String| anyhow::anyhow!(e);
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["--back"] => {
            let version = Memory::load()
                .kept()
                .ok_or_else(|| anyhow::anyhow!("no earlier version is kept"))?;
            let left = Version::this();
            go_back(version).map_err(fail)?;
            let mut memory = Memory::load();
            memory.skip = left.to_string();
            memory.save();
            println!("Amber is back at {version} · it will not offer {left} again");
        }
        ref rest @ ([] | ["--check"]) => {
            let Some(newer) = check().map_err(fail)? else {
                println!("Amber {} is the newest version", crate::VERSION);
                return Ok(());
            };
            println!("Amber {} is out\n\n{}\n", newer.version, newer.notes);
            if !rest.is_empty() {
                return Ok(());
            }
            install(&newer, &Progress::default()).map_err(fail)?;
            println!("Amber {} is installed", newer.version);
        }
        _ => anyhow::bail!("amber update [--check | --back]"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, url: &str, digest: &str) -> Vec<u8> {
        let name = FILE.unwrap_or("amber.exe");
        serde_json::to_vec(&serde_json::json!({
            "tag_name": tag, "draft": false, "prerelease": false,
            "body": "## Fixes\n\n- **Speed.** Faster `slices`.\n\n🤖 Generated with [x](y)",
            "assets": [{ "name": name, "size": 48_000_000, "digest": digest,
                         "browser_download_url": url }],
        }))
        .unwrap()
    }

    #[test]
    fn versions_are_told_apart_by_number_not_by_letter() {
        let v = |t: &str| Version::parse(t).unwrap();
        assert!(v("0.6.10") > v("v0.6.9") && v("1.0.0") > v("0.99.99"));
        assert_eq!(v("v0.6.10").to_string(), "0.6.10");
        for bad in ["", "0.6", "0.6.10.1", "0.6.x", "nightly", "0.6.-1"] {
            assert_eq!(Version::parse(bad), None, "{bad}");
        }
        assert!(Version::this() > Version(0, 0, 0));
    }

    #[test]
    fn only_a_newer_release_with_its_file_and_checksum_counts() {
        let this = Version(0, 6, 10);
        let url = format!("{DOWNLOADS}v0.6.11/file");
        let sum = format!("sha256:{}", "ab".repeat(32));
        let read = |raw: &[u8]| read_release(raw, this, DOWNLOADS);
        let newer = read(&release("v0.6.11", &url, &sum)).unwrap().unwrap();
        assert_eq!(newer.version, Version(0, 6, 11));
        assert_eq!(newer.notes, "Fixes\n\n• Speed. Faster slices.");
        for old in ["v0.6.10", "v0.6.9", "v0.5.99", "nightly"] {
            assert_eq!(read(&release(old, &url, &sum)), Ok(None), "{old}");
        }
        if FILE.is_some() {
            // Not from Amber's own releases, or nothing to hold it to.
            let away = "https://github.com/someone/else/releases/download/v0.6.11/file";
            assert!(read(&release("v0.6.11", away, &sum)).is_err());
            let plain = url.replace("https", "http");
            assert!(read(&release("v0.6.11", &plain, &sum)).is_err());
            for bad in ["", "sha256:", "md5:abcd", "sha256:zz"] {
                assert!(read(&release("v0.6.11", &url, bad)).is_err(), "{bad}");
            }
            // Out, with its files still to come.
            let bare = br#"{"tag_name":"v0.6.11","assets":[]}"#;
            assert_eq!(read(bare), Ok(None));
        }
        assert!(read(b"<html>").is_err());
    }

    #[test]
    fn clearing_up_takes_only_what_an_update_made() {
        let dir = std::env::temp_dir().join(format!("amber-tidy-{}", std::process::id()));
        let make = |path: &str| {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"x").unwrap();
        };
        for path in [
            "amber.exe",
            "amber-update-12/old",
            "amber-update-12/amber.exe",
            "amber-update-13/notes.txt",
            "amber-update-13/download",
            "amber-update-mine/old",
        ] {
            make(path);
        }
        clear_away(&dir);
        let there = |path: &str| dir.join(path).exists();
        assert!(there("amber.exe") && there("amber-update-mine/old"));
        assert!(!there("amber-update-12"));
        assert!(there("amber-update-13/notes.txt") && !there("amber-update-13/download"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_download_is_held_to_its_checksum_and_can_be_stopped() {
        // A server that gives the file at once, or drips it for a minute.
        let body: Vec<u8> = (0..600_000u32).map(|i| (i * 7) as u8).collect();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let sent = body.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let sent = sent.clone();
                std::thread::spawn(move || {
                    let mut stream = stream;
                    let mut asked = [0; 2048];
                    let n = stream.read(&mut asked).unwrap_or(0);
                    let slow = asked[..n].starts_with(b"GET /slow");
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                        sent.len()
                    );
                    for part in sent.chunks(if slow { 1000 } else { sent.len() }) {
                        if stream.write_all(part).is_err() {
                            return;
                        }
                        if slow {
                            std::thread::sleep(Duration::from_millis(100));
                        }
                    }
                });
            }
        });
        let dir = std::env::temp_dir().join(format!("amber-fetch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let to = dir.join("download");
        let sha256: String = Sha256::digest(&body)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let file = |path: &str, sha256: &str, size: u64| File {
            url: format!("http://127.0.0.1:{port}/{path}"),
            size,
            sha256: sha256.into(),
        };
        let size = body.len() as u64;
        let progress = Progress::default();
        fetch(&file("x", &sha256, size), &to, &progress, "=http").unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), body);
        assert_eq!(progress.done.load(Ordering::Relaxed), size);
        let bad = "ab".repeat(32);
        let why = fetch(&file("x", &bad, size), &to, &progress, "=http").unwrap_err();
        assert!(why.contains("checksum"), "{why}");
        assert!(fetch(&file("x", &sha256, size - 1), &to, &progress, "=http").is_err());
        // Only HTTPS outside a trial.
        assert!(fetch(&file("x", &sha256, size), &to, &progress, "=https").is_err());
        // Stopped partway.
        let progress = std::sync::Arc::new(Progress::default());
        let stopper = std::sync::Arc::clone(&progress);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(700));
            stopper.stop.store(true, Ordering::Relaxed);
        });
        let begun = Instant::now();
        let why = fetch(&file("slow", &sha256, size), &to, &progress, "=http").unwrap_err();
        assert_eq!(why, "Stopped");
        assert!(begun.elapsed() < Duration::from_secs(10));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nothing_is_installed_unless_someone_chose_that() {
        assert_eq!(Memory::default().mode, Mode::Ask);
        // A file from another version, or one that lost its choice.
        let read = |raw: &str| serde_json::from_str::<Memory>(raw).unwrap_or_default();
        for raw in [
            "{}",
            "not json",
            r#"{"skip":"0.6.11"}"#,
            r#"{"mode":"later"}"#,
        ] {
            assert_eq!(read(raw).mode, Mode::Ask, "{raw}");
        }
        assert_eq!(read(r#"{"mode":"auto"}"#).mode, Mode::Auto);
        assert_eq!(read(r#"{"mode":"off"}"#).mode, Mode::Off);
    }
}
