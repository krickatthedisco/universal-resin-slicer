//! `amber remote …`: printers on the network, from the command line.

use crate::remote::{self, Kind, Link, Printer, RemoteFile};
use anyhow::{Context, Result, anyhow, bail};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const HELP: &str = "\
amber remote scan [HOST...] [--wait S]     find printers on this network: SDCP
                                           and early Chitu boards answer a
                                           broadcast; HOSTs are asked directly
amber remote add HOST [options]            save a printer; without --kind,
                                           Amber works out what it is
  --name NAME              what to call it (default: what it calls itself)
  --kind KIND              sdcp3, sdcp1, chitu, anycubic, halot, prusalink or
                           nanodlp
  --user USER              PrusaLink's user (default maker)
  --password WORD          PrusaLink's password or API key, the password set
                           on a HALOT, or a NanoDLP API token
  --machine ID             the printer from `amber printers` it is, so
                           `amber slice --send` slices for it
  --camera URL             a camera to watch it by, when it is not the
                           printer's own: rtsp://… (H.264) or http://…
                           (Motion JPEG or pictures)
amber remote list                          the saved printers
amber remote forget PRINTER                stop knowing a saved printer
amber remote status PRINTER [--watch]      how it is doing; --watch keeps
                                           looking until the print ends
amber remote send PRINTER FILE [--print] [--as NAME]
                                           send a print file, and start it
amber remote print PRINTER FILE            start a file already on the printer
amber remote pause PRINTER                 (and resume, stop)
amber remote files PRINTER                 the print files on the printer
amber remote delete PRINTER FILE
amber remote camera PRINTER [--picture FILE]
                                           where to watch its camera;
                                           --picture saves one picture as PNG

  PRINTER is a saved printer's name, or an address (with :port when it is
  not the usual one) and --kind, --user and --password as needed. Saved
  printers are shared with the window's Printers panel. Each protocol is
  built from its published or open-source description; see docs/network.md.";

#[derive(Default)]
struct Args {
    words: Vec<String>,
    name: Option<String>,
    kind: Option<Kind>,
    user: Option<String>,
    password: Option<String>,
    machine: Option<String>,
    wait: Option<f32>,
    watch: bool,
    print: bool,
    as_name: Option<String>,
    camera: Option<String>,
    picture: Option<PathBuf>,
}

impl Args {
    fn parse(args: &[String]) -> Result<Self> {
        let mut a = Args::default();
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
                "--name" => a.name = Some(value()?),
                "--kind" => {
                    let key = value()?;
                    a.kind = Some(Kind::from_key(&key).with_context(|| {
                        let keys: Vec<&str> = Kind::ALL.iter().map(|k| k.key()).collect();
                        format!("--kind is one of {}, not {key}", keys.join(", "))
                    })?);
                }
                "--user" => a.user = Some(value()?),
                "--password" => a.password = Some(value()?),
                "--machine" => a.machine = Some(value()?),
                "--wait" => {
                    let v = value()?;
                    a.wait = Some(
                        v.parse()
                            .ok()
                            .filter(|s: &f32| *s > 0.0)
                            .with_context(|| format!("--wait expects seconds, got {v}"))?,
                    );
                }
                "--watch" => a.watch = true,
                "--print" => a.print = true,
                "--as" => a.as_name = Some(value()?),
                "--camera" => a.camera = Some(value()?),
                "--picture" => a.picture = Some(PathBuf::from(value()?)),
                flag if flag.starts_with("--") => bail!("unknown option {flag}"),
                word => a.words.push(word.to_string()),
            }
            i += 1;
        }
        Ok(a)
    }

    fn word(&self, at: usize, what: &str) -> Result<&str> {
        self.words
            .get(at)
            .map(String::as_str)
            .with_context(|| format!("name {what}.\n\n{HELP}"))
    }
}

/// A saved printer by name, or one at an address.
pub fn reach(
    word: &str,
    kind: Option<Kind>,
    user: Option<&str>,
    password: Option<&str>,
) -> Result<Printer> {
    let saved = remote::load_saved();
    if let Some(mut p) = remote::find_saved(&saved, word) {
        if let Some(user) = user {
            p.user = user.to_string();
        }
        if let Some(password) = password {
            p.password = password.to_string();
        }
        return Ok(p);
    }
    if !looks_like_address(word) {
        bail!(
            "no saved printer is called {word}. `amber remote list` shows them; an address works too."
        );
    }
    let mut p = match kind {
        Some(kind) => Printer::new(word, kind, word),
        None => {
            eprintln!("Finding out what is at {word}…");
            remote::identify(word, user.unwrap_or(""), password.unwrap_or(""))
                .map_err(|err| anyhow!(err))?
                .printer()
        }
    };
    if let Some(user) = user {
        p.user = user.to_string();
    }
    if let Some(password) = password {
        p.password = password.to_string();
    }
    Ok(p)
}

fn looks_like_address(word: &str) -> bool {
    word.contains('.') || word.contains(':') || word.eq_ignore_ascii_case("localhost")
}

fn link_to(printer: &Printer) -> Result<Box<dyn Link>> {
    remote::open(printer).map_err(|err| anyhow!("{}: {err}", printer.name))
}

fn mb(bytes: u64) -> f64 {
    bytes as f64 / 1_048_576.0
}

/// `amber remote …`
pub fn run(args: &[String]) -> Result<()> {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{HELP}");
        return Ok(());
    }
    let command = args[0].as_str();
    let a = Args::parse(&args[1..])?;
    let reach_it = |at: usize| -> Result<Printer> {
        reach(
            a.word(at, "a printer")?,
            a.kind,
            a.user.as_deref(),
            a.password.as_deref(),
        )
    };
    match command {
        "scan" => scan(&a),
        "add" => add(&a),
        "list" => {
            let saved = remote::load_saved();
            if saved.is_empty() {
                println!(
                    "No printers are saved. `amber remote scan` finds them; `amber remote add` saves one."
                );
            }
            for p in saved {
                let machine = if p.machine.is_empty() {
                    String::new()
                } else {
                    format!("  slices for {}", p.machine)
                };
                let camera = if p.camera.is_empty() {
                    String::new()
                } else {
                    // Without the login, which may hold a password.
                    format!("  camera {}", remote::camera::shown_address(&p.camera))
                };
                println!(
                    "{:<24} {:<14} {}{machine}{camera}",
                    p.name,
                    p.kind.short(),
                    p.host
                );
            }
            Ok(())
        }
        "forget" => {
            let word = a.word(0, "a saved printer")?;
            let mut saved = remote::load_saved();
            let before = saved.len();
            saved.retain(|p| !p.name.eq_ignore_ascii_case(word));
            if saved.len() == before {
                bail!("no saved printer is called {word}");
            }
            remote::save_printers(&saved).map_err(|err| anyhow!(err))?;
            println!("Forgot {word}.");
            Ok(())
        }
        "status" => status(&reach_it(0)?, a.watch),
        "send" => {
            let printer = reach_it(0)?;
            let file = PathBuf::from(a.word(1, "a print file to send")?);
            send(&printer, &file, a.as_name.as_deref(), a.print)
        }
        "print" | "start" => {
            let printer = reach_it(0)?;
            let wanted = a.word(1, "the file to print")?;
            let mut link = link_to(&printer)?;
            let id = match link.files() {
                Ok(files) => {
                    pick(&files, wanted).map_or_else(|| wanted.to_string(), |f| f.id.clone())
                }
                Err(_) => wanted.to_string(),
            };
            link.start(&id).map_err(|err| anyhow!(err))?;
            println!("{} is printing {wanted}.", printer.name);
            Ok(())
        }
        "pause" | "resume" | "stop" => {
            let printer = reach_it(0)?;
            let mut link = link_to(&printer)?;
            let (result, done) = match command {
                "pause" => (link.pause(), "is pausing"),
                "resume" => (link.resume(), "is printing again"),
                _ => (link.stop(), "is stopping the print"),
            };
            result.map_err(|err| anyhow!(err))?;
            println!("{} {done}.", printer.name);
            Ok(())
        }
        "files" => {
            let printer = reach_it(0)?;
            let files = link_to(&printer)?.files().map_err(|err| anyhow!(err))?;
            if files.is_empty() {
                println!("{} has no print files.", printer.name);
            }
            for f in files {
                let size = f
                    .size
                    .map(|s| format!("{:>9.1} MB", mb(s)))
                    .unwrap_or_default();
                let id = if f.id != f.name && !f.id.ends_with(&f.name) {
                    format!("  ({})", f.id)
                } else {
                    String::new()
                };
                println!("{:<40}{size}{id}", f.name);
            }
            Ok(())
        }
        "delete" => {
            let printer = reach_it(0)?;
            let wanted = a.word(1, "the file to delete")?;
            let mut link = link_to(&printer)?;
            let files = link.files().map_err(|err| anyhow!(err))?;
            let file = pick(&files, wanted)
                .with_context(|| format!("{} has no file called {wanted}", printer.name))?;
            link.delete(file).map_err(|err| anyhow!(err))?;
            println!("Deleted {} from {}.", file.name, printer.name);
            Ok(())
        }
        "camera" => {
            let printer = reach_it(0)?;
            // The camera set for the printer, or the printer's own.
            let mut link = None;
            let url = if printer.camera.is_empty() {
                let mut l = link_to(&printer)?;
                let url = l.camera().map_err(|err| anyhow!(err))?;
                link = Some(l);
                url
            } else {
                printer.camera.clone()
            };
            let Some(path) = &a.picture else {
                println!("{url}");
                return Ok(());
            };
            eprintln!(
                "Waiting for a picture from {}…",
                remote::camera::shown_address(&url)
            );
            let picture = grab(&url, Duration::from_secs(30));
            // The printer can stop keeping its camera on.
            if let Some(mut l) = link {
                let _ = l.camera_off();
            }
            let frame = picture?;
            let file = std::fs::File::create(path)
                .with_context(|| format!("cannot write {}", path.display()))?;
            let mut encoder = png::Encoder::new(
                std::io::BufWriter::new(file),
                frame.width as u32,
                frame.height as u32,
            );
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .and_then(|mut w| w.write_image_data(&frame.rgba))
                .with_context(|| format!("cannot write {}", path.display()))?;
            println!(
                "Saved a {} × {} picture from {} to {}",
                frame.width,
                frame.height,
                printer.name,
                path.display()
            );
            Ok(())
        }
        other => bail!("unknown remote command {other}.\n\n{HELP}"),
    }
}

/// One picture from the camera at `url`, waiting up to `wait`.
fn grab(url: &str, wait: Duration) -> Result<remote::camera::Frame> {
    use remote::camera::{Seeing, Viewer};
    let mut viewer = Viewer::start(url, || {}, None);
    let end = Instant::now() + wait;
    let mut said = String::new();
    let picture = loop {
        if let Some(frame) = viewer.take_frame() {
            break Ok(frame);
        }
        match viewer.watching().seeing {
            Seeing::Failed(why) => break Err(anyhow!(why)),
            Seeing::Retrying(why) if why != said => {
                eprintln!("{why}");
                said = why;
            }
            _ => {}
        }
        if viewer.finished() {
            break Err(anyhow!("The camera stopped before a picture came."));
        }
        if Instant::now() >= end {
            break Err(anyhow!(
                "No picture came from the camera in {} s.",
                wait.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    // End the stream properly: cameras keep a viewer's place until told.
    viewer.stop_and_wait(Duration::from_secs(3));
    picture
}

/// A file by what it is shown as or known by.
fn pick<'a>(files: &'a [RemoteFile], wanted: &str) -> Option<&'a RemoteFile> {
    files
        .iter()
        .find(|f| f.name == wanted || f.id == wanted)
        .or_else(|| files.iter().find(|f| f.name.eq_ignore_ascii_case(wanted)))
}

fn scan(a: &Args) -> Result<()> {
    let wait = Duration::from_secs_f32(a.wait.unwrap_or(2.0));
    let seconds = format!("{:.1}", wait.as_secs_f32());
    eprintln!(
        "Asking the network for {} s…",
        seconds.trim_end_matches(".0")
    );
    let found = remote::scan(wait, &a.words);
    if found.is_empty() {
        println!(
            "Nothing answered. Printers that do not answer a broadcast (Anycubic, HALOT, PrusaLink, NanoDLP) are added by address: `amber remote add HOST`."
        );
    }
    let saved = remote::load_saved();
    for f in found {
        let known = saved
            .iter()
            .find(|p| remote::split_host(&p.host, 0).0 == f.host)
            .map(|p| format!("  saved as {}", p.name))
            .unwrap_or_default();
        println!("{:<24} {:<16} {}{known}", f.name, f.host, f.about);
    }
    Ok(())
}

fn add(a: &Args) -> Result<()> {
    let host = a.word(0, "the printer's address")?;
    let mut printer = match a.kind {
        Some(kind) => Printer::new(host, kind, host),
        None => {
            eprintln!("Finding out what is at {host}…");
            remote::identify(
                host,
                a.user.as_deref().unwrap_or(""),
                a.password.as_deref().unwrap_or(""),
            )
            .map_err(|err| anyhow!(err))?
            .printer()
        }
    };
    if let Some(user) = &a.user {
        printer.user = user.clone();
    }
    if let Some(password) = &a.password {
        printer.password = password.clone();
    }
    if let Some(name) = &a.name {
        printer.name = name.clone();
    }
    if let Some(machine) = &a.machine {
        let profile = crate::catalog::find(machine).with_context(|| {
            format!("unknown printer {machine}. `amber printers` lists the ids.")
        })?;
        printer.machine = profile.id.to_string();
    }
    if let Some(camera) = &a.camera {
        let camera = camera.trim();
        if let Some(problem) = remote::camera::address_problem(camera) {
            bail!("--camera {camera}: {problem}");
        }
        printer.camera = camera.to_string();
    }
    // Make sure it answers before saving it.
    let snapshot = link_to(&printer)?
        .poll()
        .map_err(|err| anyhow!("{}: {err}", printer.name))?;
    let mut saved = remote::load_saved();
    saved.retain(|p| !p.name.eq_ignore_ascii_case(&printer.name));
    saved.push(printer.clone());
    remote::save_printers(&saved).map_err(|err| anyhow!(err))?;
    println!(
        "Saved {} ({}, {}): {}",
        printer.name,
        printer.kind.short(),
        printer.host,
        remote::headline(&snapshot)
    );
    Ok(())
}

fn status(printer: &Printer, watch: bool) -> Result<()> {
    let mut link = link_to(printer)?;
    println!(
        "{} ({}, {})",
        printer.name,
        printer.kind.short(),
        printer.host
    );
    let mut last = String::new();
    let mut was_active = false;
    loop {
        let s = link.poll().map_err(|err| anyhow!(err))?;
        let mut line = remote::headline(&s);
        if let Some(progress) = remote::progress_words(&s) {
            line = format!("{line}  {progress}");
        }
        if let Some(problem) = &s.problem {
            line = format!("{line}  ({problem})");
        }
        if !watch {
            println!("  {line}");
            if !s.details.is_empty() {
                let details: Vec<String> =
                    s.details.iter().map(|(k, v)| format!("{k} {v}")).collect();
                println!("  {}", details.join(" · "));
            }
            return Ok(());
        }
        if line != last {
            println!("  {line}");
            last = line;
        }
        if was_active && !s.state.active() {
            return Ok(());
        }
        was_active |= s.state.active();
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// Sends `file` to `printer`, showing how far it has got, and starts it
/// when `print`.
pub fn send(printer: &Printer, file: &Path, as_name: Option<&str>, print: bool) -> Result<()> {
    if !printer.kind.can().send {
        bail!("{}: {}", printer.name, printer.kind.note());
    }
    let name = remote::file_name(
        as_name.unwrap_or_else(|| file.file_name().and_then(|n| n.to_str()).unwrap_or("print")),
    );
    let total = std::fs::metadata(file)
        .with_context(|| format!("cannot read {}", file.display()))?
        .len();
    let mut link = link_to(printer)?;
    let started = Instant::now();
    let mut shown = Instant::now() - Duration::from_secs(1);
    let mut err = std::io::stderr();
    link.send(file, &name, &mut |done, all| {
        if shown.elapsed() >= Duration::from_millis(200) || done >= all {
            let rate = mb(done) / started.elapsed().as_secs_f64().max(0.001);
            let _ = write!(
                err,
                "\rSending {name} to {}: {:>3.0} % ({:.1} of {:.1} MB, {rate:.1} MB/s)   ",
                printer.name,
                done as f64 * 100.0 / all.max(1) as f64,
                mb(done),
                mb(all)
            );
            let _ = err.flush();
            shown = Instant::now();
        }
        true
    })
    .map_err(|e| {
        eprintln!();
        anyhow!("{}: {e}", printer.name)
    })?;
    eprintln!();
    println!(
        "Sent {name} to {} ({:.1} MB in {:.0} s).",
        printer.name,
        mb(total),
        started.elapsed().as_secs_f32()
    );
    if print {
        link.start(&link.sent_as(&name))
            .map_err(|err| anyhow!("{}: {err}", printer.name))?;
        println!("{} is printing {name}.", printer.name);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    #[test]
    fn options_are_read() {
        let a = Args::parse(&args(&[
            "10.0.0.5",
            "--kind",
            "PrusaLink",
            "--user",
            "maker",
            "--password",
            "pw",
            "--name",
            "SL1S",
            "--wait",
            "1.5",
            "--print",
            "--as",
            "ring.sl1s",
            "--camera",
            "rtsp://10.0.0.6/live",
            "--picture",
            "shot.png",
        ]))
        .unwrap();
        assert_eq!(a.camera.as_deref(), Some("rtsp://10.0.0.6/live"));
        assert_eq!(a.picture, Some(PathBuf::from("shot.png")));
        assert_eq!(a.words, ["10.0.0.5"]);
        assert_eq!(a.kind, Some(Kind::PrusaLink));
        assert_eq!(
            (a.user.as_deref(), a.password.as_deref()),
            (Some("maker"), Some("pw"))
        );
        assert_eq!(a.wait, Some(1.5));
        assert!(a.print);
        assert_eq!(a.as_name.as_deref(), Some("ring.sl1s"));
        assert!(Args::parse(&args(&["--kind", "octoprint"])).is_err());
        assert!(Args::parse(&args(&["--wait", "-1"])).is_err());
        assert!(Args::parse(&args(&["--nope"])).is_err());
    }

    #[test]
    fn addresses_are_told_from_names() {
        assert!(looks_like_address("192.168.1.40"));
        assert!(looks_like_address("printer.local:8080"));
        assert!(looks_like_address("localhost"));
        assert!(!looks_like_address("Saturn"));
    }
}
