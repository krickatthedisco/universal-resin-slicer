//! Printers on the network: finding them, watching their prints, sending
//! them files, and pausing, resuming or stopping them.
//!
//! Each make speaks its own protocol, all on the local network:
//!
//! - **SDCP 3** (Elegoo Saturn 4 Ultra, Mars 5 Ultra and other newer Chitu
//!   boards): JSON over a WebSocket on port 3030; files go up over HTTP.
//! - **SDCP 1** (Elegoo Saturn 3 Ultra and other Chitu WiFi boards of its
//!   time): the printer connects back to a small MQTT server Amber runs,
//!   and fetches the file from Amber over HTTP.
//! - **Chitu over UDP** (the original Anycubic Photon and Photon S, Phrozen
//!   Shuffle and other early Chitu WiFi boards): G-code lines on UDP port
//!   3000.
//! - **Anycubic WiFi** (Photon Mono X, Mono X 6K, Mono SE): text commands
//!   on TCP port 6000. These print from their USB stick; files cannot be
//!   sent to them.
//! - **Creality HALOT**: JSON over a WebSocket on port 18188, signed with a
//!   token made from the printer's password. Watching, pausing and
//!   stopping only.
//! - **PrusaLink** (Prusa SL1 and SL1S): HTTP with a digest login.
//! - **NanoDLP**: HTTP.
//!
//! The first three answer a broadcast, so a scan finds them. The rest are
//! added by address.

mod anycubic;
pub mod camera;
mod chitu;
mod halot;
mod http;
mod mqtt;
mod nanodlp;
mod prusalink;
mod sdcp;
mod serve;

use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Which way a printer is talked to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Kind {
    Sdcp3,
    Sdcp1,
    ChituUdp,
    Anycubic,
    Halot,
    PrusaLink,
    NanoDlp,
}

/// What a protocol lets Amber do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Can {
    pub send: bool,
    pub start: bool,
    pub pause: bool,
    pub resume: bool,
    pub stop: bool,
    pub files: bool,
    pub delete: bool,
    pub camera: bool,
    pub jog_z: bool,
    pub home_z: bool,
    pub exposure_test: bool,
    pub vat_clean: bool,
    pub console: bool,
    pub web_ui: bool,
}

impl Kind {
    pub const ALL: [Kind; 7] = [
        Kind::Sdcp3,
        Kind::Sdcp1,
        Kind::ChituUdp,
        Kind::Anycubic,
        Kind::Halot,
        Kind::PrusaLink,
        Kind::NanoDlp,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Kind::Sdcp3 => "Elegoo and Chitu, SDCP 3 (Saturn 4 Ultra, Mars 5 Ultra…)",
            Kind::Sdcp1 => "Elegoo and Chitu, SDCP 1 (Saturn 3 Ultra…)",
            Kind::ChituUdp => "Early Chitu WiFi (Anycubic Photon, Photon S, Phrozen Shuffle…)",
            Kind::Anycubic => "Anycubic WiFi (Photon Mono X, Mono X 6K, Mono SE)",
            Kind::Halot => "Creality HALOT",
            Kind::PrusaLink => "PrusaLink (Prusa SL1, SL1S)",
            Kind::NanoDlp => "NanoDLP",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Kind::Sdcp3 => "SDCP 3",
            Kind::Sdcp1 => "SDCP 1",
            Kind::ChituUdp => "Chitu UDP",
            Kind::Anycubic => "Anycubic WiFi",
            Kind::Halot => "HALOT",
            Kind::PrusaLink => "PrusaLink",
            Kind::NanoDlp => "NanoDLP",
        }
    }

    /// The name the command line takes.
    pub fn key(self) -> &'static str {
        match self {
            Kind::Sdcp3 => "sdcp3",
            Kind::Sdcp1 => "sdcp1",
            Kind::ChituUdp => "chitu",
            Kind::Anycubic => "anycubic",
            Kind::Halot => "halot",
            Kind::PrusaLink => "prusalink",
            Kind::NanoDlp => "nanodlp",
        }
    }

    pub fn from_key(key: &str) -> Option<Kind> {
        let key = key.to_ascii_lowercase();
        Kind::ALL.into_iter().find(|k| k.key() == key)
    }

    pub fn can(self) -> Can {
        let all = Can {
            send: true,
            start: true,
            pause: true,
            resume: true,
            stop: true,
            files: true,
            delete: true,
            camera: false,
            jog_z: false,
            home_z: false,
            exposure_test: false,
            vat_clean: false,
            console: false,
            web_ui: false,
        };
        match self {
            Kind::Sdcp3 => Can {
                camera: true,
                console: true,
                ..all
            },
            Kind::Sdcp1 => Can {
                files: false,
                delete: false,
                console: true,
                ..all
            },
            Kind::ChituUdp => Can {
                jog_z: true,
                home_z: true,
                exposure_test: true,
                vat_clean: true,
                console: true,
                ..all
            },
            Kind::NanoDlp => Can {
                jog_z: true,
                home_z: true,
                exposure_test: true,
                vat_clean: true,
                console: true,
                web_ui: true,
                ..all
            },
            Kind::PrusaLink => Can {
                web_ui: true,
                ..all
            },
            Kind::Anycubic => Can {
                send: false,
                console: true,
                ..all
            },
            Kind::Halot => Can {
                pause: true,
                resume: true,
                stop: true,
                ..Can::default()
            },
        }
    }

    pub fn port(self) -> u16 {
        match self {
            Kind::Sdcp3 => 3030,
            Kind::Sdcp1 | Kind::ChituUdp => 3000,
            Kind::Anycubic => 6000,
            Kind::Halot => 18188,
            Kind::PrusaLink | Kind::NanoDlp => 80,
        }
    }

    /// The printer asks for a password (or key, or token).
    pub fn password(self) -> Option<&'static str> {
        match self {
            Kind::Halot => Some("Network password set on the printer's screen"),
            Kind::PrusaLink => {
                Some("Printer: Settings → Network → Login credentials · or an API key with no user")
            }
            Kind::NanoDlp => Some("NanoDLP API token, if required"),
            _ => None,
        }
    }

    /// What the printer calls its secret.
    pub fn password_label(self) -> &'static str {
        match self {
            Kind::NanoDlp => "Token",
            _ => "Password",
        }
    }

    /// The printer asks for a user name.
    pub fn user(self) -> bool {
        self == Kind::PrusaLink
    }

    /// Where the printer finds the file it is asked to print.
    pub fn note(self) -> &'static str {
        match self {
            Kind::Anycubic => "Prints from its USB stick only · no WiFi uploads",
            Kind::Halot => "Watch, pause and stop only · send files by USB stick",
            Kind::Sdcp1 => "Connects back to Amber · allow Amber through the firewall",
            _ => "",
        }
    }
}

/// A printer on the network, as saved.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Printer {
    pub name: String,
    pub kind: Kind,
    /// Its address, with a port when it is not the usual one:
    /// `192.168.1.40` or `printer.local:8080`.
    pub host: String,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub password: String,
    /// The board's own id, where the protocol has one.
    #[serde(default)]
    pub id: String,
    /// The catalog printer it is, to slice for.
    #[serde(default)]
    pub machine: String,
    /// A camera to watch it by, when it is not the printer's own: an
    /// `rtsp://` or `http://` address.
    #[serde(default)]
    pub camera: String,
}

impl Printer {
    pub fn new(name: &str, kind: Kind, host: &str) -> Self {
        Self {
            name: name.to_string(),
            kind,
            host: host.trim().to_string(),
            user: if kind == Kind::PrusaLink {
                "maker".into()
            } else {
                String::new()
            },
            password: String::new(),
            id: String::new(),
            machine: String::new(),
            camera: String::new(),
        }
    }

    /// Host name and port.
    pub fn address(&self) -> (String, u16) {
        split_host(&self.host, self.kind.port())
    }

    /// The first address the host name resolves to, on `port`.
    pub fn socket(&self, port: u16) -> Result<SocketAddr, String> {
        let (host, _) = self.address();
        resolve(&host, port)
    }

    /// URL of the printer's native web interface, when the protocol serves one.
    pub fn web_url(&self) -> Option<String> {
        if !self.kind.can().web_ui {
            return None;
        }
        let (host, port) = self.address();
        if host.is_empty() {
            return None;
        }
        let host_fmt = if host.contains(':') {
            format!("[{host}]")
        } else {
            host
        };
        if port == 80 {
            Some(format!("http://{host_fmt}/"))
        } else {
            Some(format!("http://{host_fmt}:{port}/"))
        }
    }
}

/// `host` and `host:port`, the bare forms of an IPv6 address included.
pub fn split_host(host: &str, default: u16) -> (String, u16) {
    let host = host.trim();
    let host = host
        .strip_prefix("http://")
        .or_else(|| host.strip_prefix("ws://"))
        .unwrap_or(host)
        .trim_end_matches('/');
    if let Some(rest) = host.strip_prefix('[')
        && let Some((inner, tail)) = rest.split_once(']')
    {
        let port = tail.strip_prefix(':').and_then(|p| p.parse().ok());
        return (inner.to_string(), port.unwrap_or(default));
    }
    match host.rsplit_once(':') {
        Some((name, port)) if !name.contains(':') => match port.parse() {
            Ok(port) => (name.to_string(), port),
            Err(_) => (host.to_string(), default),
        },
        _ => (host.to_string(), default),
    }
}

fn resolve(host: &str, port: u16) -> Result<SocketAddr, String> {
    (host, port)
        .to_socket_addrs()
        .map_err(|err| format!("Cannot find {host}: {err}"))?
        .next()
        .ok_or_else(|| format!("Cannot find {host}."))
}

/// This computer's own address on the network that leads to `addr`, or every
/// address when the system does not say. Nothing is sent to find out.
fn address_facing(addr: SocketAddr) -> std::net::IpAddr {
    let any: std::net::IpAddr = match addr {
        SocketAddr::V4(_) => std::net::Ipv4Addr::UNSPECIFIED.into(),
        SocketAddr::V6(_) => std::net::Ipv6Addr::UNSPECIFIED.into(),
    };
    UdpSocket::bind((any, 0))
        .and_then(|socket| {
            socket.connect(addr)?;
            socket.local_addr()
        })
        .map_or(any, |own| own.ip())
}

/// How a print is going, as far as the printer says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Unknown,
    Idle,
    /// Doing something else: taking a file, testing, checking a file.
    Busy,
    Printing,
    Pausing,
    Paused,
    Stopping,
    Stopped,
    Finished,
    Error,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            State::Unknown => "Checking…",
            State::Idle => "Ready",
            State::Busy => "Busy",
            State::Printing => "Printing",
            State::Pausing => "Pausing",
            State::Paused => "Paused",
            State::Stopping => "Stopping",
            State::Stopped => "Stopped",
            State::Finished => "Finished",
            State::Error => "Error",
        }
    }

    /// A print is under way, paused or not.
    pub fn active(self) -> bool {
        matches!(
            self,
            State::Printing | State::Pausing | State::Paused | State::Stopping
        )
    }
}

/// What the printer last said.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub state: State,
    /// What it is doing, in words, when the state alone does not say.
    pub doing: Option<String>,
    pub file: Option<String>,
    /// The layer it is on and how many there are.
    pub layer: Option<(u32, u32)>,
    /// 0 to 1.
    pub progress: Option<f32>,
    pub elapsed: Option<Duration>,
    pub remaining: Option<Duration>,
    /// A file the printer is taking in: bytes so far and in all.
    pub receiving: Option<(u64, u64)>,
    /// Temperatures, firmware and the like, to show as they are.
    pub details: Vec<(String, String)>,
    /// What went wrong, when it did.
    pub problem: Option<String>,
}

impl Snapshot {
    /// Progress from the layers, where the printer gives no percentage.
    pub fn fraction(&self) -> Option<f32> {
        self.progress.or_else(|| {
            self.layer
                .filter(|(_, total)| *total > 0)
                .map(|(at, total)| (at as f32 / total as f32).clamp(0.0, 1.0))
        })
    }
}

/// A file on the printer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteFile {
    /// What to show.
    pub name: String,
    /// What the printer calls it in commands.
    pub id: String,
    pub size: Option<u64>,
}

/// Talks to one printer.
pub trait Link: Send {
    /// Asks the printer how it is doing.
    fn poll(&mut self) -> Result<Snapshot, String>;
    /// Sends a print file under `name`. `progress(done, total)` hears how
    /// far it has gone, and stops the transfer by returning false.
    fn send(
        &mut self,
        path: &Path,
        name: &str,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<(), String> {
        let _ = (path, name, progress);
        Err("No network uploads on this printer".into())
    }
    /// Starts printing a file on the printer, named as `send` or `files`
    /// named it.
    fn start(&mut self, file: &str) -> Result<(), String> {
        let _ = file;
        Err("No network print start on this printer".into())
    }
    fn pause(&mut self) -> Result<(), String>;
    fn resume(&mut self) -> Result<(), String>;
    fn stop(&mut self) -> Result<(), String>;
    fn files(&mut self) -> Result<Vec<RemoteFile>, String> {
        Err("No file list over the network on this printer".into())
    }
    fn delete(&mut self, file: &RemoteFile) -> Result<(), String> {
        let _ = file;
        Err("No file deletion over the network on this printer".into())
    }
    /// Turns its camera on, and says where to watch it.
    fn camera(&mut self) -> Result<String, String> {
        Err("No camera Amber can show on this printer".into())
    }
    /// Says the camera is no longer watched.
    fn camera_off(&mut self) -> Result<(), String> {
        Ok(())
    }
    /// The name a sent file is started by, when the printer renames it.
    fn sent_as(&self, name: &str) -> String {
        name.to_string()
    }
    /// Moves the build plate along Z by `delta_mm` (positive = up, negative = down).
    fn jog_z(&mut self, delta_mm: f32) -> Result<(), String> {
        let _ = delta_mm;
        Err("Z-axis jog is not supported on this printer protocol".into())
    }
    /// Homes the Z axis to its endstop.
    fn home_z(&mut self) -> Result<(), String> {
        Err("Z-axis homing is not supported on this printer protocol".into())
    }
    /// Lights the whole screen, or turns it off. It stays as it is told
    /// until told otherwise: the worker keeps the time.
    fn uv_light(&mut self, on: bool) -> Result<(), String> {
        let _ = on;
        Err("The UV light cannot be switched over the network on this printer".into())
    }
    /// Sends a raw protocol command (G-code, SDCP JSON, or text command) and returns the reply.
    fn raw_command(&mut self, command: &str) -> Result<String, String> {
        let _ = command;
        Err("Direct console commands are not supported on this printer protocol".into())
    }
}

/// Opens a link to `printer`.
pub fn open(printer: &Printer) -> Result<Box<dyn Link>, String> {
    Ok(match printer.kind {
        Kind::Sdcp3 => Box::new(sdcp::V3::open(printer)?),
        Kind::Sdcp1 => Box::new(sdcp::V1::open(printer)?),
        Kind::ChituUdp => Box::new(chitu::ChituUdp::open(printer)?),
        Kind::Anycubic => Box::new(anycubic::Anycubic::open(printer)?),
        Kind::Halot => Box::new(halot::Halot::open(printer)?),
        Kind::PrusaLink => Box::new(prusalink::PrusaLink::open(printer)?),
        Kind::NanoDlp => Box::new(nanodlp::NanoDlp::open(printer)?),
    })
}

// ---------------------------------------------------------------------------
// Saved printers

/// Where the printers Amber knows are kept, for the window and the command
/// line alike.
pub fn saved_path() -> Option<PathBuf> {
    crate::data_dir().map(|dir| dir.join("printers.json"))
}

/// The saved printers; none when there are none or the file is unreadable.
pub fn load_saved() -> Vec<Printer> {
    saved_path()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Saves the printers, readable by this user alone where the system allows,
/// as they hold passwords.
pub fn save_printers(printers: &[Printer]) -> Result<(), String> {
    let path = saved_path().ok_or("No folder to keep settings in")?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|err| format!("Cannot make {}: {err}", dir.display()))?;
    }
    let text = serde_json::to_string_pretty(printers).map_err(|err| err.to_string())?;
    let part = path.with_extension("json.part");
    // Private from the start, not once it is written: the passwords would
    // be there to read in between.
    let _ = std::fs::remove_file(&part);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(&part)
        .and_then(|mut file| std::io::Write::write_all(&mut file, text.as_bytes()))
        .map_err(|err| format!("Cannot write {}: {err}", part.display()))?;
    std::fs::rename(&part, &path).map_err(|err| format!("Cannot write {}: {err}", path.display()))
}

/// A saved printer by name (or address), ignoring case.
pub fn find_saved(printers: &[Printer], word: &str) -> Option<Printer> {
    let word = word.trim();
    printers
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(word))
        .or_else(|| printers.iter().find(|p| p.host.eq_ignore_ascii_case(word)))
        .cloned()
}

/// What a snapshot says, in a line: "Printing ring.goo", "Ready".
pub fn headline(s: &Snapshot) -> String {
    let mut words = s.state.label().to_string();
    if let Some(doing) = &s.doing {
        if s.state == State::Unknown {
            words = doing.clone();
        } else {
            words = format!("{words}: {}", doing.to_lowercase());
        }
    }
    match &s.file {
        Some(file) if s.state.active() || matches!(s.state, State::Finished | State::Stopped) => {
            format!("{words} {file}")
        }
        _ => words,
    }
}

/// How far a print has got, in a line: "Layer 120 of 400 · 30 % · 2 h 40 min left".
pub fn progress_words(s: &Snapshot) -> Option<String> {
    let mut parts = Vec::new();
    if let Some((done, all)) = s.receiving
        && all > 0
    {
        parts.push(format!(
            "taking in a file: {:.0} %",
            done as f64 * 100.0 / all as f64
        ));
    }
    if s.state.active() || s.state == State::Finished {
        if let Some((at, all)) = s.layer {
            parts.push(format!("layer {at} of {all}"));
        }
        if let Some(f) = s.fraction() {
            parts.push(format!("{:.0} %", f * 100.0));
        }
        if let Some(gone) = s.elapsed {
            parts.push(format!("{} gone", duration_words(gone)));
        }
        if let Some(left) = s.remaining {
            parts.push(format!("{} left", duration_words(left)));
        }
    }
    if parts.is_empty() {
        return None;
    }
    let mut line = parts.join(" · ");
    if let Some(first) = line.get(..1) {
        let upper = first.to_uppercase();
        line.replace_range(..1, &upper);
    }
    Some(line)
}

// ---------------------------------------------------------------------------
// Finding printers

/// A printer that answered.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub name: String,
    pub kind: Kind,
    pub host: String,
    pub id: String,
    /// Model, firmware and the like.
    pub about: String,
}

impl Found {
    pub fn printer(&self) -> Printer {
        Printer {
            id: self.id.clone(),
            ..Printer::new(&self.name, self.kind, &self.host)
        }
    }
}

/// Asks every printer on the local network to answer, and lists those that
/// do within `wait`: SDCP boards and early Chitu boards answer a
/// broadcast. `extra` are addresses to ask directly as well.
pub fn scan(wait: Duration, extra: &[String]) -> Vec<Found> {
    // Early Chitu boards answer to port 3001; take it when it is free.
    let socket = UdpSocket::bind("0.0.0.0:3001").or_else(|_| UdpSocket::bind("0.0.0.0:0"));
    let Ok(socket) = socket else {
        return Vec::new();
    };
    let _ = socket.set_broadcast(true);
    let mut targets: Vec<SocketAddr> = vec![SocketAddr::from(([255, 255, 255, 255], 3000))];
    for host in extra {
        let (name, port) = split_host(host, 3000);
        if let Ok(addr) = resolve(&name, port) {
            targets.push(addr);
        }
    }
    for target in &targets {
        let _ = socket.send_to(b"M99999", target);
    }
    let mut found: Vec<Found> = Vec::new();
    let end = Instant::now() + wait;
    let mut buf = [0u8; 4096];
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        if left.is_zero() {
            break;
        }
        let _ = socket.set_read_timeout(Some(left.max(Duration::from_millis(5))));
        let Ok((n, from)) = socket.recv_from(&mut buf) else {
            break;
        };
        if let Some(f) = sdcp::parse_answer(&buf[..n], from)
            && !found.iter().any(|g| g.host == f.host && g.kind == f.kind)
        {
            found.push(f);
        }
    }
    found.sort_by(|a, b| a.name.cmp(&b.name).then(a.host.cmp(&b.host)));
    found
}

/// Works out what is at `host`, trying each protocol in turn.
pub fn identify(host: &str, user: &str, password: &str) -> Result<Found, String> {
    let (name, port) = split_host(host, 0);
    let given = (port != 0).then_some(port);
    // Boards that answer the SDCP or Chitu hello.
    if (given.is_none() || given == Some(3000))
        && let Some(f) = scan(Duration::from_millis(1200), std::slice::from_ref(&name))
            .into_iter()
            .find(|f| split_host(&f.host, 0).0 == name)
    {
        return Ok(f);
    }
    let mut tried = Vec::new();
    let mut attempt = |kind: Kind| -> Option<Found> {
        let mut printer = Printer::new(
            &name,
            kind,
            &match given {
                Some(p) => format!("{name}:{p}"),
                None => name.clone(),
            },
        );
        if !user.is_empty() {
            printer.user = user.to_string();
        }
        printer.password = password.to_string();
        match open(&printer).and_then(|mut link| link.poll().map(|s| (link, s))) {
            Ok((_, snapshot)) => {
                let about = snapshot
                    .details
                    .iter()
                    .map(|(k, v)| format!("{k} {v}"))
                    .collect::<Vec<_>>()
                    .join(" · ");
                Some(Found {
                    name: name.clone(),
                    kind,
                    host: printer.host.clone(),
                    id: String::new(),
                    about,
                })
            }
            Err(err) => {
                tried.push(format!("{}: {err}", kind.short()));
                None
            }
        }
    };
    for kind in [Kind::Anycubic, Kind::PrusaLink, Kind::NanoDlp, Kind::Halot] {
        if given.is_some_and(|p| p != kind.port() && matches!(kind, Kind::Anycubic | Kind::Halot)) {
            continue;
        }
        if let Some(f) = attempt(kind) {
            return Ok(f);
        }
    }
    Err(format!(
        "Nothing Amber knows answered at {host} · {}",
        tried.join(" · ")
    ))
}

// ---------------------------------------------------------------------------
// Watching a printer

/// Something the person asked a printer to do.
#[derive(Clone, Debug)]
pub enum Order {
    /// Send a print file, then start it when `start`. The file is deleted
    /// afterwards when `remove`.
    Send {
        path: PathBuf,
        name: String,
        start: bool,
        remove: bool,
    },
    Start(String),
    Pause,
    Resume,
    Stop,
    Files,
    Delete(RemoteFile),
    /// Turn the camera on and say where it is: the answer goes to
    /// [`Watch::take_camera`].
    Camera,
    /// The camera is no longer watched.
    CameraOff,
    /// Move the Z axis by `delta_mm` (positive raises, negative lowers).
    JogZ(f32),
    /// Home the Z axis.
    HomeZ,
    /// Run an LCD/UV screen exposure test for the given number of seconds.
    ExposureTest(u32),
    /// Run a full-screen vat clean for the given number of seconds.
    VatClean(u32),
    /// Send a raw command from the printer console.
    Command(String),
}

/// Something that happened, to tell the person.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// An order went through.
    Done(String),
    /// An order did not.
    Failed(String),
    /// A print finished.
    Finished(String),
    /// A print stopped with an error.
    PrintFailed(String),
}

/// A file going up to the printer.
#[derive(Clone, Debug)]
pub struct Sending {
    pub name: String,
    pub done: u64,
    pub total: u64,
    pub started: Instant,
}

/// What Amber knows about a watched printer.
#[derive(Clone, Debug, Default)]
pub struct Seen {
    pub snapshot: Snapshot,
    pub online: bool,
    /// Why it cannot be reached.
    pub unreachable: Option<String>,
    pub files: Option<Vec<RemoteFile>>,
    pub sending: Option<Sending>,
    /// The answer to the last [`Order::Camera`]: where to watch, or why
    /// not.
    pub camera: Option<Result<String, String>>,
    /// What it is being asked to do now.
    pub working: Option<String>,
    /// Amber has its UV light on, and [`Watch::cancel`] turns it off.
    pub light: bool,
    pub events: Vec<Event>,
    pub checked: Option<Instant>,
    /// Console transcript: `(is_outgoing, line)`.
    pub console: Vec<(bool, String)>,
}

/// A printer watched on its own thread.
pub struct Watch {
    pub printer: Printer,
    seen: Arc<Mutex<Seen>>,
    orders: mpsc::Sender<Order>,
    cancel: Arc<AtomicBool>,
    quit: Arc<AtomicBool>,
    lit: Arc<AtomicBool>,
}

impl Watch {
    /// Starts watching. `wake` is called whenever there is news.
    pub fn start(printer: Printer, wake: impl Fn() + Send + 'static) -> Watch {
        let seen = Arc::new(Mutex::new(Seen::default()));
        let (orders, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let quit = Arc::new(AtomicBool::new(false));
        let lit = Arc::new(AtomicBool::new(false));
        let worker = Worker {
            printer: printer.clone(),
            seen: Arc::clone(&seen),
            cancel: Arc::clone(&cancel),
            quit: Arc::clone(&quit),
            lit: Arc::clone(&lit),
            wake: Box::new(wake),
            link: None,
            was: State::Unknown,
            last_file: None,
        };
        let started = std::thread::Builder::new()
            .name(format!("printer {}", printer.name))
            .spawn(move || worker.run(rx));
        if let Err(err) = started
            && let Ok(mut seen) = seen.lock()
        {
            seen.unreachable = Some(format!("Amber cannot watch it: {err}"));
        }
        Watch {
            printer,
            seen,
            orders,
            cancel,
            quit,
            lit,
        }
    }

    /// Takes the answer to the last [`Order::Camera`], if it has come.
    pub fn take_camera(&self) -> Option<Result<String, String>> {
        self.seen.lock().ok().and_then(|mut s| s.camera.take())
    }

    /// Somewhere to send orders from another thread.
    pub fn orders(&self) -> mpsc::Sender<Order> {
        self.orders.clone()
    }

    pub fn order(&self, order: Order) {
        if matches!(
            order,
            Order::Send { .. } | Order::ExposureTest(_) | Order::VatClean(_)
        ) {
            self.cancel.store(false, Ordering::Relaxed);
        }
        let _ = self.orders.send(order);
    }

    /// Stops a file on its way up, or turns off the UV light Amber has on.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Amber is closing: whatever is going on ends, and a UV light it has
    /// on is turned off.
    pub fn quit(&self) {
        self.quit.store(true, Ordering::SeqCst);
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Waits until `end` at most for a UV light Amber had on to be off.
    pub fn wait_dark(&self, end: Instant) {
        while self.lit.load(Ordering::SeqCst) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn seen(&self) -> Seen {
        self.seen.lock().map(|s| s.clone()).unwrap_or_default()
    }

    /// Takes the news so far.
    pub fn events(&self) -> Vec<Event> {
        self.seen
            .lock()
            .map(|mut s| std::mem::take(&mut s.events))
            .unwrap_or_default()
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.quit();
    }
}

struct Worker {
    printer: Printer,
    seen: Arc<Mutex<Seen>>,
    cancel: Arc<AtomicBool>,
    quit: Arc<AtomicBool>,
    /// Its UV light is on, or about to be, by Amber's order.
    lit: Arc<AtomicBool>,
    wake: Box<dyn Fn() + Send>,
    link: Option<Box<dyn Link>>,
    was: State,
    last_file: Option<String>,
}

impl Worker {
    fn run(mut self, rx: mpsc::Receiver<Order>) {
        let mut wait = Duration::ZERO;
        let mut retry = Duration::from_secs(2);
        loop {
            if self.quit.load(Ordering::Relaxed) {
                return;
            }
            match rx.recv_timeout(wait) {
                Ok(order) => {
                    self.carry_out(order);
                    (self.wake)();
                    wait = Duration::from_millis(300);
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
            match self.check() {
                Ok(state) => {
                    retry = Duration::from_secs(2);
                    wait = if state.active() || state == State::Busy {
                        Duration::from_secs(2)
                    } else {
                        Duration::from_secs(5)
                    };
                }
                Err(err) => {
                    self.link = None;
                    if let Ok(mut seen) = self.seen.lock() {
                        seen.online = false;
                        seen.unreachable = Some(err);
                        seen.checked = Some(Instant::now());
                    }
                    wait = retry;
                    retry = (retry * 2).min(Duration::from_secs(30));
                }
            }
            (self.wake)();
        }
    }

    fn link(&mut self) -> Result<&mut Box<dyn Link>, String> {
        if self.link.is_none() {
            self.link = Some(open(&self.printer)?);
        }
        Ok(self.link.as_mut().expect("just opened"))
    }

    fn check(&mut self) -> Result<State, String> {
        let snapshot = self.link()?.poll()?;
        let state = snapshot.state;
        let file = snapshot.file.clone().or_else(|| self.last_file.clone());
        let mut news = None;
        if self.was.active() {
            let name = file.clone().unwrap_or_else(|| "The print".into());
            if state == State::Finished
                || (state == State::Idle
                    && snapshot
                        .layer
                        .is_some_and(|(at, all)| all > 0 && at + 1 >= all))
            {
                news = Some(Event::Finished(format!(
                    "{} finished {name}.",
                    self.printer.name
                )));
            } else if state == State::Error {
                news = Some(Event::PrintFailed(format!(
                    "{} stopped {name}: {}",
                    self.printer.name,
                    snapshot
                        .problem
                        .as_deref()
                        .unwrap_or("an error on the printer")
                )));
            }
        }
        if snapshot.file.is_some() {
            self.last_file = snapshot.file.clone();
        }
        self.was = state;
        if let Ok(mut seen) = self.seen.lock() {
            seen.snapshot = snapshot;
            seen.online = true;
            seen.unreachable = None;
            seen.checked = Some(Instant::now());
            if let Some(news) = news {
                seen.events.push(news);
            }
        }
        Ok(state)
    }

    fn working(&self, what: Option<String>) {
        if let Ok(mut seen) = self.seen.lock() {
            seen.working = what;
        }
        (self.wake)();
    }

    fn tell(&self, event: Event) {
        if let Ok(mut seen) = self.seen.lock() {
            seen.events.push(event);
        }
    }

    fn carry_out(&mut self, order: Order) {
        let name = self.printer.name.clone();
        let outcome = match order {
            Order::Send {
                path,
                name: file,
                start,
                remove,
            } => {
                let result = self.send(&path, &file, start);
                if remove {
                    let _ = std::fs::remove_file(&path);
                }
                result
            }
            Order::Start(file) => {
                self.working(Some(format!("Starting {file}…")));
                self.link()
                    .and_then(|l| l.start(&file))
                    .map(|()| format!("{name} is printing {file}."))
            }
            Order::Pause => {
                self.working(Some("Pausing…".into()));
                self.link()
                    .and_then(|l| l.pause())
                    .map(|()| format!("{name} pausing"))
            }
            Order::Resume => {
                self.working(Some("Resuming…".into()));
                self.link()
                    .and_then(|l| l.resume())
                    .map(|()| format!("{name} printing again"))
            }
            Order::Stop => {
                self.working(Some("Stopping…".into()));
                self.link()
                    .and_then(|l| l.stop())
                    .map(|()| format!("{name} stopping the print"))
            }
            Order::Files => {
                self.working(Some("Reading the file list…".into()));
                match self.link().and_then(|l| l.files()) {
                    Ok(files) => {
                        let count = files.len();
                        if let Ok(mut seen) = self.seen.lock() {
                            seen.files = Some(files);
                        }
                        self.working(None);
                        if count == 0 {
                            self.tell(Event::Done(format!("No print files on {name}")));
                        }
                        return;
                    }
                    Err(err) => Err(err),
                }
            }
            Order::Delete(file) => {
                self.working(Some(format!("Deleting {}…", file.name)));
                let result = self.link().and_then(|l| l.delete(&file));
                if result.is_ok()
                    && let Ok(mut seen) = self.seen.lock()
                    && let Some(files) = &mut seen.files
                {
                    files.retain(|f| f.id != file.id);
                }
                result.map(|()| format!("Deleted {} from {name}.", file.name))
            }
            Order::Camera => {
                // The camera window shows the answer, so it is not logged.
                self.working(Some("Turning the camera on…".into()));
                let answer = self.link().and_then(|l| l.camera());
                if answer.is_err() {
                    self.link = None;
                }
                if let Ok(mut seen) = self.seen.lock() {
                    seen.camera = Some(answer);
                }
                self.working(None);
                return;
            }
            Order::CameraOff => {
                if let Ok(link) = self.link()
                    && link.camera_off().is_err()
                {
                    self.link = None;
                }
                return;
            }
            Order::JogZ(delta) => {
                self.working(Some(format!("Moving Z {delta:+.1} mm…")));
                self.link()
                    .and_then(|l| l.jog_z(delta))
                    .map(|()| format!("{name}: moved Z {delta:+.1} mm"))
            }
            Order::HomeZ => {
                self.working(Some("Homing Z axis…".into()));
                self.link()
                    .and_then(|l| l.home_z())
                    .map(|()| format!("{name}: Z axis homed"))
            }
            Order::ExposureTest(secs) => {
                let secs = secs.clamp(1, 60);
                self.working(Some(format!("Exposure test ({secs} s)…")));
                self.shine(secs)
                    .map(|how| format!("{name}: exposure test {how}"))
            }
            Order::VatClean(secs) => {
                let secs = secs.clamp(3, 120);
                self.working(Some(format!("Vat clean ({secs} s)…")));
                self.shine(secs)
                    .map(|how| format!("{name}: vat clean {how}"))
            }
            Order::Command(cmd) => {
                let cmd = cmd.trim().to_string();
                if cmd.is_empty() {
                    return;
                }
                if let Ok(mut seen) = self.seen.lock() {
                    seen.console.push((true, cmd.clone()));
                    if seen.console.len() > 160 {
                        let drop_n = seen.console.len() - 160;
                        seen.console.drain(..drop_n);
                    }
                }
                self.working(Some(format!("Sending `{cmd}`…")));
                match self.link().and_then(|l| l.raw_command(&cmd)) {
                    Ok(reply) => {
                        if let Ok(mut seen) = self.seen.lock() {
                            for line in reply.lines() {
                                seen.console.push((false, line.to_string()));
                            }
                            if seen.console.len() > 160 {
                                let drop_n = seen.console.len() - 160;
                                seen.console.drain(..drop_n);
                            }
                        }
                        self.working(None);
                        return;
                    }
                    Err(err) => {
                        if let Ok(mut seen) = self.seen.lock() {
                            seen.console.push((false, format!("Error: {err}")));
                        }
                        Err(err)
                    }
                }
            }
        };
        self.working(None);
        match outcome {
            Ok(message) => self.tell(Event::Done(message)),
            Err(err) => {
                // A link that failed may be stale; open a fresh one next time.
                self.link = None;
                self.tell(Event::Failed(format!("{name}: {err}")))
            }
        }
    }

    /// Lights the whole screen for `secs`, or until told to stop or Amber
    /// closes, and says how it went. Whatever happens the light is told to
    /// go off again, more than once if need be.
    fn shine(&mut self, secs: u32) -> Result<String, String> {
        self.lit.store(true, Ordering::SeqCst);
        if self.quit.load(Ordering::SeqCst) {
            self.lit.store(false, Ordering::SeqCst);
            return Err("Amber is closing".into());
        }
        self.show_light(true);
        let on = self.link().and_then(|l| l.uv_light(true));
        let began = Instant::now();
        let time = Duration::from_secs(u64::from(secs));
        let stopped = |w: &Self| w.cancel.load(Ordering::Relaxed) || w.quit.load(Ordering::Relaxed);
        while on.is_ok() && began.elapsed() < time && !stopped(self) {
            let left = time.saturating_sub(began.elapsed());
            std::thread::sleep(left.min(Duration::from_millis(50)));
        }
        let lit = began.elapsed().min(time);
        // Even when turning it on seemed to fail: the answer may be what
        // was lost.
        let mut off = self.link().and_then(|l| l.uv_light(false));
        for _ in 0..2 {
            if off.is_ok() {
                break;
            }
            self.link = None;
            std::thread::sleep(Duration::from_millis(300));
            off = self.link().and_then(|l| l.uv_light(false));
        }
        self.show_light(false);
        self.lit.store(false, Ordering::SeqCst);
        on?;
        off.map_err(|err| {
            format!("The UV light may still be on · switch the printer off · {err}")
        })?;
        Ok(if lit < time {
            format!("stopped after {} s", lit.as_secs())
        } else {
            format!("finished ({secs} s)")
        })
    }

    fn show_light(&self, on: bool) {
        if let Ok(mut seen) = self.seen.lock() {
            seen.light = on;
        }
        (self.wake)();
    }

    fn send(&mut self, path: &Path, file: &str, start: bool) -> Result<String, String> {
        let total = std::fs::metadata(path)
            .map_err(|err| format!("Cannot read {}: {err}", path.display()))?
            .len();
        let started = Instant::now();
        let progress_of = |done: u64| Sending {
            name: file.to_string(),
            done,
            total,
            started,
        };
        if let Ok(mut seen) = self.seen.lock() {
            seen.sending = Some(progress_of(0));
        }
        (self.wake)();
        let seen = Arc::clone(&self.seen);
        let cancel = Arc::clone(&self.cancel);
        let quit = Arc::clone(&self.quit);
        let last = AtomicU64::new(0);
        let wake = &self.wake;
        let mut progress = |done: u64, all: u64| -> bool {
            if let Ok(mut s) = seen.lock() {
                s.sending = Some(Sending {
                    total: all.max(1),
                    ..progress_of(done)
                });
            }
            // News at most every 100 ms.
            let now = started.elapsed().as_millis() as u64;
            if now >= last.load(Ordering::Relaxed) + 100 {
                last.store(now, Ordering::Relaxed);
                wake();
            }
            !cancel.load(Ordering::Relaxed) && !quit.load(Ordering::Relaxed)
        };
        // The link is taken out while it sends, as `progress` holds on to
        // the worker's wake-up.
        let opened = match self.link.take() {
            Some(link) => Ok(link),
            None => open(&self.printer),
        };
        let result = match opened {
            Ok(mut link) => {
                let sent = link.send(path, file, &mut progress);
                self.link = Some(link);
                sent
            }
            Err(err) => Err(err),
        };
        if let Ok(mut s) = self.seen.lock() {
            s.sending = None;
        }
        result?;
        let sent = format!(
            "Sent {file} to {} · {:.1} MB in {}",
            self.printer.name,
            total as f64 / 1_048_576.0,
            seconds_words(started.elapsed())
        );
        if !start {
            return Ok(sent);
        }
        self.working(Some(format!("Starting {file}…")));
        let link = self.link()?;
        let as_named = link.sent_as(file);
        link.start(&as_named)
            .map(|()| format!("{sent} · printing now"))
    }
}

// ---------------------------------------------------------------------------
// Shared helpers

/// MD5 of a file, as lowercase hex.
pub(crate) fn md5_file(path: &Path) -> Result<String, String> {
    use md5::{Digest, Md5};
    use std::io::Read;
    let mut file = std::fs::File::open(path)
        .map_err(|err| format!("Cannot read {}: {err}", path.display()))?;
    let mut hasher = Md5::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf).map_err(|err| err.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

pub(crate) fn md5_hex(data: &[u8]) -> String {
    use md5::{Digest, Md5};
    hex(&Md5::digest(data))
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Opens a WebSocket to a printer over `stream`. Printers' messages are
/// small, so nothing larger than a few megabytes is taken in.
pub(crate) fn web_socket(
    url: &str,
    stream: std::net::TcpStream,
) -> Result<
    (
        tungstenite::WebSocket<std::net::TcpStream>,
        tungstenite::handshake::client::Response,
    ),
    String,
> {
    const MOST: Option<usize> = Some(4 << 20);
    let config = tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(MOST)
        .max_frame_size(MOST);
    tungstenite::client::client_with_config(url, stream, Some(config))
        .map_err(|err| err.to_string())
}

/// A printer's name for a file, when it can stand in a command: a line
/// break in it, or one of `barred`, would start another command.
pub(crate) fn in_command<'a>(file: &'a str, barred: &[char]) -> Result<&'a str, String> {
    if file.chars().any(|c| c.is_control() || barred.contains(&c)) {
        return Err("That file's name cannot be put in a command to the printer".into());
    }
    Ok(file)
}

/// Text as it stands between the quotes of a login header.
pub(crate) fn quoted(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Random bits for request ids and logins. The system's own randomness is
/// in it, by way of the keys the standard library picks for its hash maps.
pub(crate) fn random_u64() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    static COUNTER: AtomicU64 = AtomicU64::new(0x9E37_79B9_7F4A_7C15);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let stack = &nanos as *const u64 as u64;
    let mut keyed = std::collections::hash_map::RandomState::new().build_hasher();
    keyed.write_u64(nanos);
    let mut z = COUNTER.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed)
        ^ keyed.finish()
        ^ stack.rotate_left(32);
    // SplitMix64.
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

pub(crate) fn random_hex(bytes: usize) -> String {
    let mut out = String::with_capacity(bytes * 2);
    while out.len() < bytes * 2 {
        let _ = write!(out, "{:016x}", random_u64());
    }
    out.truncate(bytes * 2);
    out
}

/// A random version 4 UUID.
pub(crate) fn uuid4() -> String {
    let h = random_hex(16);
    let variant = ["8", "9", "a", "b"][(random_u64() % 4) as usize];
    format!(
        "{}-{}-4{}-{}{}-{}",
        &h[0..8],
        &h[8..12],
        &h[13..16],
        variant,
        &h[17..20],
        &h[20..32]
    )
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Standard base64 with padding.
pub(crate) fn base64(data: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for k in 0..4 {
            if k <= chunk.len() {
                out.push(ABC[(n >> (18 - 6 * k)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// `seconds` as "1 h 12 min", "4 min 10 s" or "12 s".
pub fn duration_words(d: Duration) -> String {
    let s = d.as_secs();
    let (h, m, sec) = (s / 3600, (s / 60) % 60, s % 60);
    if h > 0 {
        format!("{h} h {m} min")
    } else if m > 0 {
        format!("{m} min {sec} s")
    } else {
        format!("{sec} s")
    }
}

/// Why `target` could not be reached, in words a person can act on.
pub(crate) fn unreachable(target: impl std::fmt::Display, err: &std::io::Error) -> String {
    use std::io::ErrorKind as K;
    let why = match err.kind() {
        K::ConnectionRefused => "nothing answered · check the address".into(),
        K::TimedOut | K::WouldBlock => "no answer".into(),
        K::HostUnreachable | K::NetworkUnreachable | K::AddrNotAvailable => "no route to it".into(),
        K::ConnectionReset | K::ConnectionAborted => "it hung up".into(),
        _ => {
            let text = err.to_string();
            match text.find(" (os error") {
                Some(at) => text[..at].to_string(),
                None => text,
            }
        }
    };
    format!("Cannot reach {target}: {why}")
}

/// A short wait as "0.4 s" or "3.2 s", a longer one as `duration_words`.
pub fn seconds_words(d: Duration) -> String {
    if d < Duration::from_secs(10) {
        format!("{:.1} s", d.as_secs_f32())
    } else {
        duration_words(d)
    }
}

/// A file name the printer will take: no folders, no odd characters.
pub fn file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let clean: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if clean.trim_matches(['.', '_']).is_empty() {
        "print".to_string()
    } else {
        clean
    }
}

// The stand-in printers are shared with the window's tests.
#[cfg(test)]
pub(crate) mod tests;
