//! Watching a printer's camera inside Amber.
//!
//! Elegoo's SDCP 3 printers with a camera (Saturn 4 Ultra, Mars 5 Ultra)
//! hand out an RTSP address for H.264 video when asked. Any printer can
//! also be given a camera of its own: an RTSP camera sending H.264, or an
//! HTTP one sending Motion JPEG or one picture at a time (mjpg-streamer,
//! ustreamer, ESP32 cameras, go2rtc and the like).
//!
//! A viewer reads the video on one thread and decodes it on another, and
//! keeps the newest picture for the window. Printers allow only a couple of
//! viewers and hold a viewer's place until it says goodbye, so a stream is
//! always ended with a TEARDOWN, and a camera that will not answer is tried
//! a few times, slowly, then given up on.

mod h264;
mod mjpeg;
mod rtp;
mod rtsp;
#[cfg(test)]
mod tests;

use rtp::{AccessUnit, Depacketizer};
use rtsp::{Carrier, Ended, Rtsp, SetupError, Track};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A picture from the camera.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub width: usize,
    pub height: usize,
    /// Row by row, four bytes a pixel.
    pub rgba: Vec<u8>,
}

/// What a viewer is doing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Seeing {
    #[default]
    Connecting,
    Playing,
    /// Something went wrong; trying again soon.
    Retrying(String),
    /// Given up, for this reason.
    Failed(String),
    Stopped,
}

/// How a viewer is doing, to show.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Watching {
    pub seeing: Seeing,
    /// How the pictures come: "RTSP over UDP", "Motion JPEG over HTTP".
    pub way: Option<&'static str>,
    pub size: Option<(usize, usize)>,
    /// Pictures a second, lately.
    pub fps: f32,
    pub shown: u64,
    /// Pictures that could not be shown, from loss or damage.
    pub skipped: u64,
}

/// How long to wait for things. Tests shorten them.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    pub connect: Duration,
    /// For an answer to a request.
    pub answer: Duration,
    /// For the first picture packet, before trying another way.
    pub first_packet: Duration,
    /// Between packets, before calling the stream stalled.
    pub stall: Duration,
    /// Before trying again: after the first failure, and after the rest.
    pub retry: [Duration; 2],
    /// Tries in a row before giving up.
    pub attempts: u32,
    /// A stream that showed pictures this long clears the failures.
    pub healthy: Duration,
    /// Between requests to a camera that gives one picture at a time.
    pub snapshot: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            connect: Duration::from_secs(5),
            answer: Duration::from_secs(8),
            first_packet: Duration::from_secs(5),
            stall: Duration::from_secs(10),
            retry: [Duration::from_secs(5), Duration::from_secs(20)],
            attempts: 3,
            healthy: Duration::from_secs(60),
            snapshot: Duration::from_secs(1),
        }
    }
}

/// Shows the pictures of one camera, until stopped or given up on.
pub struct Viewer {
    shared: Arc<Mutex<Shared>>,
    quit: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    pub url: String,
}

#[derive(Default)]
struct Shared {
    watching: Watching,
    frame: Option<Frame>,
    times: VecDeque<Instant>,
    /// Why the pictures cannot be decoded at all.
    undecodable: Option<String>,
}

/// The camera's address without the user name and password in it, to show.
pub fn shown_address(url: &str) -> String {
    Target::parse(url).map_or_else(|_| url.to_string(), |t| t.uri())
}

/// Why Amber cannot watch the camera at `url`, when it cannot.
pub fn address_problem(url: &str) -> Option<String> {
    Target::parse(url).err()
}

/// Called whenever there is something new to show.
type Wake = Arc<dyn Fn() + Send + Sync>;
/// Hears every picture, for tests and the command line.
pub type Sink = Box<dyn FnMut(&Frame) + Send>;

impl Viewer {
    /// Starts watching the camera at `url`. `wake` is called with news;
    /// `on_end` once the stream is over and the camera told so.
    pub fn start(
        url: &str,
        wake: impl Fn() + Send + Sync + 'static,
        on_end: Option<Box<dyn FnOnce() + Send>>,
    ) -> Viewer {
        Viewer::start_with(url, Arc::new(wake), on_end, None, Timing::default())
    }

    pub fn start_with(
        url: &str,
        wake: Wake,
        on_end: Option<Box<dyn FnOnce() + Send>>,
        sink: Option<Sink>,
        timing: Timing,
    ) -> Viewer {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let quit = Arc::new(AtomicBool::new(false));
        let thread = {
            let (url, shared, quit) = (url.to_string(), Arc::clone(&shared), Arc::clone(&quit));
            std::thread::Builder::new()
                .name("camera".into())
                .spawn(move || run(&url, &shared, &quit, &wake, sink, timing, on_end))
                .ok()
        };
        Viewer {
            shared,
            quit,
            thread,
            url: url.to_string(),
        }
    }

    pub fn watching(&self) -> Watching {
        self.shared
            .lock()
            .map(|s| s.watching.clone())
            .unwrap_or_default()
    }

    /// The newest picture not taken yet.
    pub fn take_frame(&self) -> Option<Frame> {
        self.shared.lock().ok().and_then(|mut s| s.frame.take())
    }

    /// Asks the viewer to end the stream and stop.
    pub fn stop(&self) {
        self.quit.store(true, Ordering::Relaxed);
    }

    /// The stream is over and the camera has been told.
    pub fn finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }

    /// Stops, waiting up to `wait` for the camera to be told; true when it
    /// was.
    pub fn stop_and_wait(&mut self, wait: Duration) -> bool {
        self.stop();
        let end = Instant::now() + wait;
        while !self.finished() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        if self.finished()
            && let Some(thread) = self.thread.take()
        {
            let _ = thread.join();
            return true;
        }
        false
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn update(shared: &Mutex<Shared>, change: impl FnOnce(&mut Watching)) {
    if let Ok(mut s) = shared.lock() {
        change(&mut s.watching);
    }
}

/// What goes from the reading thread to the decoding one.
enum Unit {
    /// A new H.264 stream, with the SPS and PPS its description gave.
    Start(Vec<Vec<u8>>),
    H264(AccessUnit),
    /// A whole picture: JPEG or PNG.
    Picture(Vec<u8>),
}

/// Why a try at the camera ended.
#[derive(Debug, PartialEq, Eq)]
enum Trouble {
    /// Worth another try, later.
    Again(String),
    /// No use trying again.
    Fatal(String),
    /// Not one picture packet came.
    Silent,
}

impl From<String> for Trouble {
    fn from(problem: String) -> Self {
        Trouble::Again(problem)
    }
}

fn run(
    url: &str,
    shared: &Arc<Mutex<Shared>>,
    quit: &AtomicBool,
    wake: &Wake,
    sink: Option<Sink>,
    timing: Timing,
    on_end: Option<Box<dyn FnOnce() + Send>>,
) {
    let (tx, rx) = mpsc::sync_channel::<Unit>(32);
    let broken = Arc::new(AtomicBool::new(false));
    let decoder = {
        let (shared, wake, broken) = (Arc::clone(shared), Arc::clone(wake), Arc::clone(&broken));
        std::thread::Builder::new()
            .name("camera pictures".into())
            .spawn(move || decode(&rx, &shared, &wake, sink, &broken))
            .ok()
    };
    let target = Target::parse(url);
    let mut failures = 0;
    let mut prefer_tcp = false;
    let given_up: Option<String> = loop {
        if quit.load(Ordering::Relaxed) {
            break None;
        }
        update(shared, |w| {
            w.seeing = Seeing::Connecting;
            w.way = None;
        });
        wake();
        let began = Instant::now();
        let shown_before = shared.lock().map(|s| s.watching.shown).unwrap_or(0);
        let result = match &target {
            Err(problem) => Err(Trouble::Fatal(problem.clone())),
            Ok(target) => {
                let mut ctx = Session {
                    out: &tx,
                    shared,
                    wake,
                    quit,
                    broken: &broken,
                    timing: &timing,
                };
                match target.scheme {
                    Scheme::Rtsp => ctx.rtsp(target, &mut prefer_tcp),
                    Scheme::Http => ctx.http(target),
                }
            }
        };
        if quit.load(Ordering::Relaxed) {
            break None;
        }
        let problem = match result {
            Ok(()) => "The camera ended the stream.".to_string(),
            Err(Trouble::Fatal(problem)) => break Some(problem),
            Err(Trouble::Again(problem)) => problem,
            Err(Trouble::Silent) => "The camera sent no pictures.".to_string(),
        };
        let shown = shared.lock().map(|s| s.watching.shown).unwrap_or(0);
        if began.elapsed() >= timing.healthy && shown > shown_before {
            failures = 0;
        }
        failures += 1;
        if failures >= timing.attempts {
            break Some(problem);
        }
        let delay = timing.retry[(failures as usize - 1).min(1)];
        update(shared, |w| {
            w.seeing = Seeing::Retrying(format!(
                "{problem} Trying again in {}.",
                crate::remote::seconds_words(delay)
            ));
        });
        wake();
        let end = Instant::now() + delay;
        while Instant::now() < end && !quit.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(25));
        }
    };
    drop(tx);
    if let Some(decoder) = decoder {
        let _ = decoder.join();
    }
    update(shared, |w| {
        w.seeing = match given_up {
            Some(problem) => Seeing::Failed(problem),
            None => Seeing::Stopped,
        };
    });
    wake();
    if let Some(end) = on_end {
        end();
    }
}

/// One try at the camera.
struct Session<'a> {
    out: &'a SyncSender<Unit>,
    shared: &'a Mutex<Shared>,
    wake: &'a Wake,
    quit: &'a AtomicBool,
    broken: &'a AtomicBool,
    timing: &'a Timing,
}

impl Session<'_> {
    fn playing(&self, way: &'static str) {
        update(self.shared, |w| {
            w.seeing = Seeing::Playing;
            w.way = Some(way);
        });
        (self.wake)();
    }

    /// Why the pictures cannot be decoded, once the decoder has said so.
    fn undecodable(&self) -> Option<String> {
        if !self.broken.load(Ordering::Relaxed) {
            return None;
        }
        self.shared.lock().ok().and_then(|s| s.undecodable.clone())
    }

    fn rtsp(&mut self, target: &Target, prefer_tcp: &mut bool) -> Result<(), Trouble> {
        let timing = self.timing;
        let mut rtsp = Rtsp::connect(target, timing)?;
        rtsp.options(timing).map_err(login_trouble)?;
        let (sdp, base) = rtsp.describe(timing).map_err(login_trouble)?;
        let (tracks, aggregate) = rtsp::tracks(&sdp, &base);
        let track = pick(&tracks)?;
        let carrier = carry(&mut rtsp, &track, timing, prefer_tcp)?;
        // A session is open from here: always end it.
        let result = self.watch_rtsp(&mut rtsp, &carrier, &track, &aggregate);
        rtsp.teardown(&aggregate, timing);
        match result {
            Err(Trouble::Silent) if matches!(carrier, Carrier::Udp { .. }) => {
                *prefer_tcp = true;
                Err(Trouble::Again(
                    "No pictures came over UDP, so the next try is over TCP.".into(),
                ))
            }
            other => other,
        }
    }

    fn watch_rtsp(
        &mut self,
        rtsp: &mut Rtsp,
        carrier: &Carrier,
        track: &Track,
        aggregate: &str,
    ) -> Result<(), Trouble> {
        let timing = self.timing;
        rtsp.play(aggregate, track, timing)?;
        self.send(Unit::Start(track.parameter_sets.clone()))?;
        self.playing(carrier.name());
        let mut depacketizer = Depacketizer::default();
        let mut units = Vec::new();
        let mut gap = false;
        let mut fatal = None;
        let out = self.out;
        let ended = rtsp.receive(carrier, aggregate, self.quit, timing, &mut |packet| {
            if let Some(problem) = self.undecodable() {
                fatal = Some(problem);
                return Err(String::new());
            }
            let Some((header, payload)) = rtp::parse(packet) else {
                return Ok(());
            };
            if header.payload_type != track.payload_type {
                return Ok(());
            }
            depacketizer.push(header, payload, &mut units);
            for mut au in units.drain(..) {
                au.gap_before = gap;
                match out.try_send(Unit::H264(au)) {
                    Ok(()) => gap = false,
                    // The decoder is behind: drop pictures until it catches up.
                    Err(TrySendError::Full(_)) => gap = true,
                    Err(TrySendError::Disconnected(_)) => return Err("The decoder stopped.".into()),
                }
            }
            Ok(())
        });
        if let Some(problem) = fatal {
            return Err(Trouble::Fatal(problem));
        }
        match ended? {
            Ended::Quit => Ok(()),
            Ended::NoPackets => Err(Trouble::Silent),
            Ended::Stalled => Err(Trouble::Again(
                "The camera stopped sending pictures.".into(),
            )),
        }
    }

    fn http(&mut self, target: &Target) -> Result<(), Trouble> {
        let out = self.out;
        let mut send = |unit: Unit| match out.try_send(unit) {
            Ok(()) | Err(TrySendError::Full(_)) => Ok(()),
            Err(TrySendError::Disconnected(_)) => Err("The decoder stopped.".to_string()),
        };
        let shared = self.shared;
        let wake = self.wake;
        let mut playing = |way: &'static str| {
            update(shared, |w| {
                w.seeing = Seeing::Playing;
                w.way = Some(way);
            });
            wake();
        };
        mjpeg::session(target, &mut send, &mut playing, self.quit, self.timing)
    }

    fn send(&self, unit: Unit) -> Result<(), Trouble> {
        self.out
            .send(unit)
            .map_err(|_| Trouble::Again("The decoder stopped.".into()))
    }
}

/// A refused login will be refused again: no use retrying.
fn login_trouble(problem: String) -> Trouble {
    if problem.contains("user name and password") {
        Trouble::Fatal(problem)
    } else {
        Trouble::Again(problem)
    }
}

/// The H.264 video track, or why there is none Amber can show.
fn pick(tracks: &[Track]) -> Result<Track, Trouble> {
    if let Some(track) = tracks.iter().find(|t| t.codec == "H264") {
        return Ok(track.clone());
    }
    let codec = tracks.first().map(|t| t.codec.as_str());
    Err(Trouble::Fatal(match codec {
        None => "The camera's stream has no video in it.".into(),
        Some("H265" | "HEVC") => "This camera sends H.265 video. Amber shows H.264: switch the camera to H.264 in its settings.".into(),
        Some("JPEG" | "MJPEG") => "This camera sends Motion JPEG over RTSP, which Amber does not read. Use the camera's HTTP stream address instead, or switch it to H.264.".into(),
        Some(other) => format!("This camera sends {} video. Amber shows H.264.", if other.is_empty() { "unnamed" } else { other }),
    }))
}

/// Sets the stream up over UDP, falling back to TCP; or over TCP first
/// when UDP brought nothing last time.
fn carry(
    rtsp: &mut Rtsp,
    track: &Track,
    timing: &Timing,
    prefer_tcp: &mut bool,
) -> Result<Carrier, Trouble> {
    if *prefer_tcp {
        return match rtsp.setup_tcp(track, timing) {
            Ok(carrier) => Ok(carrier),
            Err(SetupError::Refused | SetupError::NoChannels) => {
                *prefer_tcp = false;
                Err(Trouble::Again("No pictures came over UDP, and the camera does not stream over TCP. If the system asked whether Amber may use the network, allow it.".into()))
            }
            Err(SetupError::Failed(problem)) => Err(Trouble::Again(problem)),
        };
    }
    match rtsp.setup_udp(track, timing) {
        Ok(carrier) => return Ok(carrier),
        Err(SetupError::Refused | SetupError::NoChannels) => {}
        Err(SetupError::Failed(problem)) => return Err(Trouble::Again(problem)),
    }
    match rtsp.setup_tcp(track, timing) {
        Ok(carrier) => Ok(carrier),
        Err(SetupError::Refused | SetupError::NoChannels) => Err(Trouble::Fatal(
            "The camera would not stream over UDP or TCP.".into(),
        )),
        Err(SetupError::Failed(problem)) => Err(Trouble::Again(problem)),
    }
}

/// Decodes what comes and hands the pictures on.
fn decode(
    rx: &Receiver<Unit>,
    shared: &Mutex<Shared>,
    wake: &Wake,
    mut sink: Option<Sink>,
    broken: &AtomicBool,
) {
    let mut pictures: Option<h264::Pictures> = None;
    let mut frames = Vec::new();
    let mut skipped = 0;
    while let Ok(unit) = rx.recv() {
        match unit {
            Unit::Start(sets) => pictures = Some(h264::Pictures::new(&sets)),
            Unit::H264(au) => {
                if let Some(p) = &mut pictures {
                    if let Err(problem) = p.push(&au, &mut frames)
                        && let Ok(mut s) = shared.lock()
                    {
                        s.undecodable = Some(problem);
                        broken.store(true, Ordering::Relaxed);
                    }
                    skipped = p.skipped;
                }
            }
            Unit::Picture(bytes) => match image::load_from_memory(&bytes) {
                Ok(picture) => {
                    let rgba = picture.to_rgba8();
                    let (width, height) = (rgba.width() as usize, rgba.height() as usize);
                    frames.push(Frame {
                        width,
                        height,
                        rgba: rgba.into_raw(),
                    });
                }
                Err(_) => skipped += 1,
            },
        }
        if frames.is_empty() {
            continue;
        }
        for frame in frames.drain(..) {
            if let Some(sink) = &mut sink {
                sink(&frame);
            }
            if let Ok(mut s) = shared.lock() {
                let now = Instant::now();
                s.times.push_back(now);
                while s
                    .times
                    .front()
                    .is_some_and(|t| now.duration_since(*t) > Duration::from_secs(2))
                {
                    s.times.pop_front();
                }
                let span = s
                    .times
                    .front()
                    .map_or(0.0, |t| now.duration_since(*t).as_secs_f32());
                let count = s.times.len();
                s.watching.fps = if span > 0.2 {
                    (count - 1) as f32 / span
                } else {
                    0.0
                };
                s.watching.size = Some((frame.width, frame.height));
                s.watching.shown += 1;
                s.watching.skipped = skipped;
                s.frame = Some(frame);
            }
        }
        wake();
    }
}

// ---------------------------------------------------------------------------
// Addresses and logins

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Scheme {
    Rtsp,
    Http,
}

/// A camera's address, taken apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Target {
    pub scheme: Scheme,
    pub host: String,
    pub port: u16,
    /// Host and port as given, for requests.
    authority: String,
    /// Path and query, starting with `/`.
    pub path: String,
    pub user: String,
    pub password: String,
}

impl Target {
    pub fn parse(text: &str) -> Result<Target, String> {
        let text = text.trim();
        let Some((scheme, rest)) = text.split_once("://") else {
            return Err("A camera address starts with rtsp:// or http://.".into());
        };
        let (scheme, default_port) = match scheme.to_ascii_lowercase().as_str() {
            "rtsp" => (Scheme::Rtsp, 554),
            "http" => (Scheme::Http, 80),
            "https" | "rtsps" => {
                return Err("Amber reaches cameras over plain rtsp:// or http:// only.".into());
            }
            other => {
                return Err(format!(
                    "Amber cannot watch {other}:// cameras: give an rtsp:// or http:// address."
                ));
            }
        };
        let split = rest.find(['/', '?']).unwrap_or(rest.len());
        let (authority, path) = rest.split_at(split);
        let path = if path.is_empty() {
            "/".to_string()
        } else if path.starts_with('?') {
            format!("/{path}")
        } else {
            path.to_string()
        };
        let (login, authority) = match authority.rsplit_once('@') {
            Some((login, authority)) => (Some(login), authority),
            None => (None, authority),
        };
        let (user, password) = login
            .map(|l| match l.split_once(':') {
                Some((u, p)) => (percent_decode(u), percent_decode(p)),
                None => (percent_decode(l), String::new()),
            })
            .unwrap_or_default();
        let (host, port) = crate::remote::split_host(authority, default_port);
        if host.is_empty() {
            return Err("The camera address has no host in it.".into());
        }
        Ok(Target {
            scheme,
            host,
            port,
            authority: authority.to_string(),
            path,
            user,
            password,
        })
    }

    pub fn authority(&self) -> &str {
        &self.authority
    }

    /// The address, without the login.
    pub fn uri(&self) -> String {
        let scheme = match self.scheme {
            Scheme::Rtsp => "rtsp",
            Scheme::Http => "http",
        };
        format!("{scheme}://{}{}", self.authority, self.path)
    }

    /// The address to show people: without the login.
    pub fn shown(&self) -> String {
        self.uri()
    }
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(v) = text
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Standard or URL-safe base64, padded or not; `None` when it is not base64.
pub(super) fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for c in text.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            b' ' | b'\t' | b'\r' | b'\n' => continue,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// A login for a camera that asks for one, answered the way it asks.
#[derive(Clone, Debug)]
pub(super) struct Login {
    user: String,
    password: String,
    way: Option<Way>,
}

#[derive(Clone, Debug)]
enum Way {
    Basic,
    Digest {
        realm: String,
        nonce: String,
        qop: Option<String>,
        opaque: Option<String>,
        algorithm: Option<String>,
        count: u32,
    },
}

impl Login {
    pub fn from_target(target: &Target) -> Option<Login> {
        (!target.user.is_empty()).then(|| Login {
            user: target.user.clone(),
            password: target.password.clone(),
            way: None,
        })
    }

    /// Takes the challenges a refusal gave, digest before basic; false when
    /// none of them can be answered.
    pub fn challenge(&mut self, offered: &[&str]) -> bool {
        let scheme = |h: &&str, name: &str| {
            h.trim()
                .get(..name.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(name))
        };
        // A camera may offer the same login worked out in several ways.
        let known = |h: &&&str| {
            scheme(h, "digest")
                && crate::remote::http::answers(
                    crate::remote::http::params(&h.trim()[6..])
                        .iter()
                        .find(|(key, _)| key.eq_ignore_ascii_case("algorithm"))
                        .map(|(_, value)| value.as_str()),
                )
        };
        if let Some(digest) = offered.iter().find(known) {
            let mut way = Way::Digest {
                realm: String::new(),
                nonce: String::new(),
                qop: None,
                opaque: None,
                algorithm: None,
                count: 0,
            };
            if let Way::Digest {
                realm,
                nonce,
                qop,
                opaque,
                algorithm,
                ..
            } = &mut way
            {
                for (key, value) in crate::remote::http::params(&digest.trim()[6..]) {
                    match key.to_ascii_lowercase().as_str() {
                        "realm" => *realm = value,
                        "nonce" => *nonce = value,
                        "qop" => *qop = Some(value),
                        "opaque" => *opaque = Some(value),
                        "algorithm" => *algorithm = Some(value),
                        _ => {}
                    }
                }
                if nonce.is_empty() {
                    return false;
                }
            }
            self.way = Some(way);
            return true;
        }
        if offered.iter().any(|h| scheme(h, "basic")) {
            self.way = Some(Way::Basic);
            return true;
        }
        false
    }

    /// The `Authorization` value for a request, once challenged.
    pub fn header(&mut self, method: &str, uri: &str) -> Option<String> {
        use crate::remote::{base64, md5_hex, random_hex};
        let (user, password) = (&self.user, &self.password);
        match self.way.as_mut()? {
            Way::Basic => Some(format!(
                "Basic {}",
                base64(format!("{user}:{password}").as_bytes())
            )),
            Way::Digest {
                realm,
                nonce,
                qop,
                opaque,
                algorithm,
                count,
            } => {
                *count += 1;
                let ha1 = md5_hex(format!("{user}:{realm}:{password}").as_bytes());
                let ha2 = md5_hex(format!("{method}:{uri}").as_bytes());
                let auth = qop
                    .as_deref()
                    .and_then(|q| q.split(',').map(str::trim).find(|q| *q == "auth"));
                let nc = format!("{count:08x}");
                let cnonce = random_hex(8);
                let response = match auth {
                    Some(q) => md5_hex(format!("{ha1}:{nonce}:{nc}:{cnonce}:{q}:{ha2}").as_bytes()),
                    None => md5_hex(format!("{ha1}:{nonce}:{ha2}").as_bytes()),
                };
                let shown = crate::remote::quoted(user);
                let (realm, nonce) = (crate::remote::quoted(realm), crate::remote::quoted(nonce));
                let mut value = format!(
                    "Digest username=\"{shown}\", realm=\"{realm}\", nonce=\"{nonce}\", uri=\"{uri}\", response=\"{response}\""
                );
                if let Some(algorithm) = algorithm {
                    value.push_str(&format!(", algorithm={algorithm}"));
                }
                if let Some(q) = auth {
                    value.push_str(&format!(", qop={q}, nc={nc}, cnonce=\"{cnonce}\""));
                }
                if let Some(opaque) = opaque {
                    let opaque = crate::remote::quoted(opaque);
                    value.push_str(&format!(", opaque=\"{opaque}\""));
                }
                Some(value)
            }
        }
    }
}
