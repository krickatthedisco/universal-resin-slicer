//! A small RTSP client (RFC 2326): enough to play one H.264 stream, over UDP
//! or over the RTSP connection itself, and to end it properly.
//!
//! Printer cameras are not the most careful servers. Some answer PLAY with an
//! empty `RTP-Info`, which is not needed and so not read. Some stream over UDP
//! only and answer a request for TCP without saying which channels to use;
//! that session is ended at once rather than left holding one of the few
//! places the printer has for viewers.

use super::{Login, Target, Timing};
use crate::remote::random_u64;
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// A reply from the camera.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Response {
    pub status: u16,
    pub reason: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn all(&self, name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .collect()
    }

    fn cseq(&self) -> Option<u32> {
        self.header("CSeq").and_then(|v| v.trim().parse().ok())
    }
}

/// What came over the RTSP connection.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Message {
    Response(Response),
    /// Interleaved data on a channel.
    Data(u8, Vec<u8>),
    /// A request from the camera, or bytes that start nothing Amber knows.
    Other,
}

/// The most a message may carry after its head. Session descriptions, the
/// longest there are, run to a few kilobytes.
const MOST_BODY: usize = 1 << 20;

/// The most video kept while an answer is waited for.
const MOST_EARLY: usize = 16 << 20;

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Reads one message from the start of `buf`, with how many bytes it took;
/// `None` until all of it has come.
pub(super) fn parse_message(buf: &[u8]) -> Option<(Message, usize)> {
    let first = *buf.first()?;
    if first == b'$' {
        if buf.len() < 4 {
            return None;
        }
        let len = usize::from(u16::from_be_bytes([buf[2], buf[3]]));
        return (buf.len() >= 4 + len)
            .then(|| (Message::Data(buf[1], buf[4..4 + len].to_vec()), 4 + len));
    }
    if !first.is_ascii_uppercase() {
        // Lost in the stream: skip to what could start a message.
        let skip = buf[1..]
            .iter()
            .position(|&b| b == b'$' || b == b'R')
            .map_or(buf.len(), |p| p + 1);
        return Some((Message::Other, skip));
    }
    let Some(end) = find(buf, b"\r\n\r\n") else {
        // A head this long is not one.
        return (buf.len() > 64 << 10).then_some((Message::Other, buf.len()));
    };
    let head = String::from_utf8_lossy(&buf[..end]);
    let mut lines = head.split("\r\n");
    let start = lines.next().unwrap_or_default().to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    let length = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("Content-Length"))
        .and_then(|(_, v)| v.parse::<usize>().ok())
        .unwrap_or(0);
    if length > MOST_BODY {
        // No camera says that much: whatever this is, it is skipped.
        return Some((Message::Other, buf.len()));
    }
    let total = end + 4 + length;
    if buf.len() < total {
        return None;
    }
    let Some(rest) = start.strip_prefix("RTSP/") else {
        return Some((Message::Other, total));
    };
    let mut parts = rest.splitn(3, ' ');
    let _version = parts.next();
    let status = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let reason = parts.next().unwrap_or_default().to_string();
    let body = buf[end + 4..total].to_vec();
    Some((
        Message::Response(Response {
            status,
            reason,
            headers,
            body,
        }),
        total,
    ))
}

/// A video track in a session description.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Track {
    /// Where to set it up.
    pub control: String,
    pub payload_type: u8,
    /// As the description names it, in capitals: `H264`, `H265`, `JPEG`.
    pub codec: String,
    /// The SPS and PPS, when the description carries them.
    pub parameter_sets: Vec<Vec<u8>>,
}

/// The video tracks a description offers, and the address that plays them
/// all together.
pub(super) fn tracks(sdp: &str, base: &str) -> (Vec<Track>, String) {
    let mut found = Vec::new();
    let mut aggregate = None;
    let mut media = false;
    let mut current: Option<Track> = None;
    for line in sdp.lines().map(str::trim) {
        if let Some(m) = line.strip_prefix("m=") {
            found.extend(current.take());
            media = true;
            let mut parts = m.split_whitespace();
            if parts.next() == Some("video") {
                let types: Vec<u8> = parts.skip(2).filter_map(|p| p.parse().ok()).collect();
                let payload_type = types.first().copied().unwrap_or(96);
                current = Some(Track {
                    control: base.to_string(),
                    payload_type,
                    // Type 26 is JPEG without being named.
                    codec: if payload_type == 26 {
                        "JPEG".into()
                    } else {
                        String::new()
                    },
                    parameter_sets: Vec::new(),
                });
            }
            continue;
        }
        let Some(attribute) = line.strip_prefix("a=") else {
            continue;
        };
        if !media {
            if let Some(control) = attribute.strip_prefix("control:") {
                aggregate = Some(resolve(base, control.trim()));
            }
            continue;
        }
        let Some(track) = current.as_mut() else {
            continue;
        };
        if let Some(control) = attribute.strip_prefix("control:") {
            track.control = resolve(base, control.trim());
        } else if let Some(map) = attribute.strip_prefix("rtpmap:") {
            let mut parts = map.split_whitespace();
            if parts.next().and_then(|p| p.parse::<u8>().ok()) == Some(track.payload_type) {
                let name = parts.next().unwrap_or_default();
                track.codec = name
                    .split('/')
                    .next()
                    .unwrap_or_default()
                    .to_ascii_uppercase();
            }
        } else if let Some(fmtp) = attribute.strip_prefix("fmtp:") {
            let (kind, params) = fmtp.split_once(' ').unwrap_or((fmtp, ""));
            if kind.trim().parse::<u8>().ok() != Some(track.payload_type) {
                continue;
            }
            for param in params.split(';') {
                if let Some((key, value)) = param.trim().split_once('=')
                    && key.trim().eq_ignore_ascii_case("sprop-parameter-sets")
                {
                    track.parameter_sets = value
                        .split(',')
                        .filter_map(|s| super::base64_decode(s.trim()))
                        .filter(|nal| !nal.is_empty())
                        .collect();
                }
            }
        }
    }
    found.extend(current);
    (found, aggregate.unwrap_or_else(|| base.to_string()))
}

/// A control address relative to the base, or the base itself for `*`.
fn resolve(base: &str, control: &str) -> String {
    if control.is_empty() || control == "*" {
        base.to_string()
    } else if control
        .get(..7)
        .is_some_and(|s| s.eq_ignore_ascii_case("rtsp://"))
    {
        control.to_string()
    } else {
        format!(
            "{}/{}",
            base.trim_end_matches('/'),
            control.trim_start_matches('/')
        )
    }
}

/// `key=value` parts of a Transport or Session header.
fn header_params(value: &str) -> Vec<(String, String)> {
    value
        .split(';')
        .map(|part| match part.split_once('=') {
            Some((k, v)) => (k.trim().to_ascii_lowercase(), v.trim().to_string()),
            None => (part.trim().to_ascii_lowercase(), String::new()),
        })
        .collect()
}

fn port_pair(value: &str) -> Option<(u16, u16)> {
    let (a, b) = value.split_once('-').unwrap_or((value, ""));
    let a: u16 = a.trim().parse().ok()?;
    let b = b.trim().parse().unwrap_or(a.saturating_add(1));
    Some((a, b))
}

/// Why a camera said no, in words.
fn refusal(what: &str, response: &Response) -> String {
    match response.status {
        404 => "The camera has no stream at that address".into(),
        453 | 503 => "Camera busy · it may be streaming to as many viewers as it allows".into(),
        status => format!(
            "The camera turned down {what} ({status} {})",
            response.reason.trim()
        ),
    }
}

/// How the pictures travel.
pub(super) enum Carrier {
    Udp {
        rtp: UdpSocket,
        rtcp: UdpSocket,
        /// Where the camera hears receiver reports.
        reports_to: Option<SocketAddr>,
        ssrc: u32,
    },
    /// Interleaved in the RTSP connection, on this channel.
    Tcp { channel: u8 },
}

impl Carrier {
    pub fn name(&self) -> &'static str {
        match self {
            Carrier::Udp { .. } => "RTSP over UDP",
            Carrier::Tcp { .. } => "RTSP over TCP",
        }
    }
}

/// Why a SETUP did not give a stream.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum SetupError {
    /// Not that way: try the other.
    Refused,
    /// TCP was taken on, but with no channels to send on; that session has
    /// been ended.
    NoChannels,
    Failed(String),
}

/// How a stream that played came to an end.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Ended {
    Quit,
    /// Not one packet came.
    NoPackets,
    /// Packets stopped coming.
    Stalled,
}

/// One RTSP connection, and the session on it.
pub(super) struct Rtsp {
    stream: TcpStream,
    buf: Vec<u8>,
    cseq: u32,
    session: Option<String>,
    /// How long the camera keeps a session it hears nothing on.
    timeout: Duration,
    login: Option<Login>,
    keepalive: &'static str,
    pub target: Target,
    /// The camera hung up the RTSP connection.
    closed: bool,
    /// Interleaved packets that came in while an answer was awaited: the
    /// start of the stream can come with the answer to PLAY.
    early: Vec<(u8, Vec<u8>)>,
}

impl Rtsp {
    pub fn connect(target: &Target, timing: &Timing) -> Result<Self, String> {
        let addr = crate::remote::resolve(&target.host, target.port)?;
        let stream = TcpStream::connect_timeout(&addr, timing.connect).map_err(|err| {
            crate::remote::unreachable(format!("the camera at {}", target.shown()), &err)
        })?;
        let _ = stream.set_nodelay(true);
        let _ = stream.set_write_timeout(Some(timing.answer));
        Ok(Rtsp {
            stream,
            buf: Vec::new(),
            cseq: 0,
            session: None,
            timeout: Duration::from_secs(60),
            login: Login::from_target(target),
            keepalive: "OPTIONS",
            target: target.clone(),
            closed: false,
            early: Vec::new(),
        })
    }

    /// An address the camera gave, pointed at the host Amber reached it by:
    /// cameras often name themselves 0.0.0.0 or an address of their own.
    fn rehost(&self, url: &str) -> String {
        let Some(rest) = url
            .get(7..)
            .filter(|_| url[..7].eq_ignore_ascii_case("rtsp://"))
        else {
            return url.to_string();
        };
        let path = rest.find('/').map_or("", |i| &rest[i..]);
        format!("rtsp://{}{path}", self.target.authority())
    }

    fn write_request(
        &mut self,
        method: &str,
        uri: &str,
        extra: &[(&str, String)],
    ) -> Result<u32, String> {
        self.cseq += 1;
        let mut text = format!(
            "{method} {uri} RTSP/1.0\r\nCSeq: {}\r\nUser-Agent: Amber resin slicer\r\n",
            self.cseq
        );
        if let Some(session) = &self.session {
            text.push_str(&format!("Session: {session}\r\n"));
        }
        if let Some(login) = &mut self.login
            && let Some(answer) = login.header(method, uri)
        {
            text.push_str(&format!("Authorization: {answer}\r\n"));
        }
        for (k, v) in extra {
            text.push_str(&format!("{k}: {v}\r\n"));
        }
        text.push_str("\r\n");
        self.stream
            .write_all(text.as_bytes())
            .map_err(|err| format!("Lost the camera: {err}"))?;
        Ok(self.cseq)
    }

    /// Reads what has come, waiting up to `wait`; false when nothing did.
    fn fill(&mut self, wait: Duration) -> Result<bool, String> {
        if self.closed {
            return Err("The camera closed the connection".into());
        }
        let _ = self
            .stream
            .set_read_timeout(Some(wait.max(Duration::from_millis(1))));
        let mut chunk = [0u8; 16 << 10];
        match self.stream.read(&mut chunk) {
            Ok(0) => {
                self.closed = true;
                Err("The camera closed the connection".into())
            }
            Ok(n) => {
                self.buf.extend_from_slice(&chunk[..n]);
                Ok(true)
            }
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                Ok(false)
            }
            Err(err) => {
                self.closed = true;
                Err(format!("Lost the camera: {err}"))
            }
        }
    }

    /// The next whole message, waiting up to `wait` for it.
    fn next(&mut self, wait: Duration) -> Result<Option<Message>, String> {
        let end = Instant::now() + wait;
        loop {
            if let Some((message, used)) = parse_message(&self.buf) {
                self.buf.drain(..used);
                return Ok(Some(message));
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            self.fill(left)?;
        }
    }

    /// The answer to request `cseq`, passing over anything else.
    fn answer(&mut self, cseq: u32, wait: Duration) -> Result<Response, String> {
        let end = Instant::now() + wait;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match self.next(left)? {
                Some(Message::Response(r)) if r.cseq().is_none_or(|c| c == cseq) => return Ok(r),
                Some(Message::Data(channel, data)) => {
                    let held: usize = self.early.iter().map(|(_, d)| d.len()).sum();
                    if self.early.len() < 4096 && held + data.len() <= MOST_EARLY {
                        self.early.push((channel, data));
                    }
                }
                Some(_) => {}
                None => return Err("The camera did not answer".into()),
            }
        }
    }

    /// Sends a request and waits for its answer, logging in when asked.
    pub fn request(
        &mut self,
        method: &str,
        uri: &str,
        extra: &[(&str, String)],
        timing: &Timing,
    ) -> Result<Response, String> {
        let mut tried = false;
        loop {
            let cseq = self.write_request(method, uri, extra)?;
            let response = self.answer(cseq, timing.answer)?;
            if response.status != 401 {
                return Ok(response);
            }
            let challenges = response.all("WWW-Authenticate");
            let Some(login) = &mut self.login else {
                return Err("Camera needs a user name and password · put them in the address: rtsp://user:password@camera/stream".into());
            };
            if tried || !login.challenge(&challenges) {
                return Err("The camera turned down the user name and password".into());
            }
            tried = true;
        }
    }

    /// Asks what the camera can do, to know how to keep the session alive.
    pub fn options(&mut self, timing: &Timing) -> Result<(), String> {
        let uri = self.target.uri();
        let response = self.request("OPTIONS", &uri, &[], timing)?;
        if response
            .header("Public")
            .is_some_and(|p| p.to_ascii_uppercase().contains("GET_PARAMETER"))
        {
            self.keepalive = "GET_PARAMETER";
        }
        Ok(())
    }

    /// The stream's description, and the address the rest is relative to.
    pub fn describe(&mut self, timing: &Timing) -> Result<(String, String), String> {
        let uri = self.target.uri();
        let response = self.request(
            "DESCRIBE",
            &uri,
            &[("Accept", "application/sdp".into())],
            timing,
        )?;
        if response.status != 200 {
            return Err(refusal("DESCRIBE", &response));
        }
        let base = response
            .header("Content-Base")
            .or_else(|| response.header("Content-Location"))
            .map(|b| self.rehost(b))
            .unwrap_or(uri);
        Ok((String::from_utf8_lossy(&response.body).into_owned(), base))
    }

    fn take_session(&mut self, response: &Response) {
        let Some(value) = response.header("Session") else {
            return;
        };
        let mut parts = value.split(';');
        let id = parts.next().unwrap_or_default().trim();
        if !id.is_empty() {
            self.session = Some(id.to_string());
        }
        for part in parts {
            if let Some((k, v)) = part.split_once('=')
                && k.trim().eq_ignore_ascii_case("timeout")
                && let Ok(seconds) = v.trim().parse::<u64>()
            {
                self.timeout = Duration::from_secs(seconds.clamp(2, 600));
            }
        }
    }

    /// Asks for the pictures over UDP, to a pair of ports opened here.
    pub fn setup_udp(&mut self, track: &Track, timing: &Timing) -> Result<Carrier, SetupError> {
        let v6 = self.stream.peer_addr().is_ok_and(|a| a.is_ipv6());
        let (rtp, rtcp, port) = bind_pair(v6).map_err(SetupError::Failed)?;
        let transport = format!("RTP/AVP;unicast;client_port={port}-{}", port + 1);
        let response = self
            .request("SETUP", &track.control, &[("Transport", transport)], timing)
            .map_err(SetupError::Failed)?;
        match response.status {
            200 => {}
            461 => return Err(SetupError::Refused),
            _ => return Err(SetupError::Failed(refusal("SETUP", &response))),
        }
        self.take_session(&response);
        let transport = response.header("Transport").unwrap_or_default().to_string();
        let params = header_params(&transport);
        if params.iter().any(|(k, _)| k == "interleaved") {
            // It went its own way, over TCP.
            self.teardown(&track.control, timing);
            return Err(SetupError::Refused);
        }
        let peer = params
            .iter()
            .find(|(k, _)| k == "source")
            .and_then(|(_, v)| v.parse::<IpAddr>().ok())
            .or_else(|| self.stream.peer_addr().ok().map(|a| a.ip()));
        let server = params
            .iter()
            .find(|(k, _)| k == "server_port")
            .and_then(|(_, v)| port_pair(v));
        let ssrc = random_u64() as u32;
        let mut reports_to = None;
        if let (Some(ip), Some((data, reports))) = (peer, server) {
            // A packet out of each port first, so that a firewall that
            // follows conversations lets the stream in.
            let mut punch = vec![0x80, track.payload_type & 0x7F, 0, 0, 0, 0, 0, 0];
            punch.extend_from_slice(&ssrc.to_be_bytes());
            let _ = rtp.send_to(&punch, SocketAddr::new(ip, data));
            reports_to = Some(SocketAddr::new(ip, reports));
            let _ = rtcp.send_to(&receiver_report(ssrc), SocketAddr::new(ip, reports));
        }
        Ok(Carrier::Udp {
            rtp,
            rtcp,
            reports_to,
            ssrc,
        })
    }

    /// Asks for the pictures over this connection.
    pub fn setup_tcp(&mut self, track: &Track, timing: &Timing) -> Result<Carrier, SetupError> {
        let response = self
            .request(
                "SETUP",
                &track.control,
                &[("Transport", "RTP/AVP/TCP;unicast;interleaved=0-1".into())],
                timing,
            )
            .map_err(SetupError::Failed)?;
        match response.status {
            200 => {}
            461 => return Err(SetupError::Refused),
            _ => return Err(SetupError::Failed(refusal("SETUP", &response))),
        }
        self.take_session(&response);
        let channel = header_params(response.header("Transport").unwrap_or_default())
            .into_iter()
            .find(|(k, _)| k == "interleaved")
            .and_then(|(_, v)| port_pair(&v))
            .and_then(|(a, _)| u8::try_from(a).ok());
        match channel {
            Some(channel) => Ok(Carrier::Tcp { channel }),
            None => {
                self.teardown(&track.control, timing);
                Err(SetupError::NoChannels)
            }
        }
    }

    /// Starts the pictures. The aggregate address is tried first, then the
    /// track's own, as servers differ on which they take.
    pub fn play(&mut self, aggregate: &str, track: &Track, timing: &Timing) -> Result<(), String> {
        let range = [("Range", "npt=0.000-".to_string())];
        let response = self.request("PLAY", aggregate, &range, timing)?;
        if response.status == 200 {
            return Ok(());
        }
        if aggregate != track.control {
            let again = self.request("PLAY", &track.control, &range, timing)?;
            if again.status == 200 {
                return Ok(());
            }
        }
        Err(refusal("PLAY", &response))
    }

    /// Ends the session, so the camera frees the viewer's place. Waits a
    /// little for the answer, and gives up quietly.
    pub fn teardown(&mut self, uri: &str, timing: &Timing) {
        if self.session.is_none() || self.closed {
            self.session = None;
            return;
        }
        if let Ok(cseq) = self.write_request("TEARDOWN", uri, &[]) {
            let _ = self.answer(cseq, timing.answer.min(Duration::from_millis(1500)));
        }
        self.session = None;
    }

    /// Hands each RTP packet to `on_rtp` until told to quit, or until the
    /// packets stop. Keeps the session alive meanwhile.
    pub fn receive(
        &mut self,
        carrier: &Carrier,
        uri: &str,
        quit: &AtomicBool,
        timing: &Timing,
        on_rtp: &mut dyn FnMut(&[u8]) -> Result<(), String>,
    ) -> Result<Ended, String> {
        let started = Instant::now();
        let mut last: Option<Instant> = None;
        let every = (self.timeout / 2).clamp(Duration::from_secs(1), Duration::from_secs(30));
        let mut alive_at = started + every;
        let mut report_at = started + Duration::from_secs(5);
        let mut packet = vec![0u8; 65536];
        loop {
            if quit.load(Ordering::Relaxed) {
                return Ok(Ended::Quit);
            }
            match carrier {
                Carrier::Udp {
                    rtp,
                    rtcp,
                    reports_to,
                    ssrc,
                } => {
                    match rtp.recv_from(&mut packet) {
                        Ok((n, _)) => {
                            last = Some(Instant::now());
                            on_rtp(&packet[..n])?;
                        }
                        Err(err) if passing(&err) => {}
                        Err(err) => return Err(format!("Lost the camera: {err}")),
                    }
                    let mut sink = [0u8; 2048];
                    while rtcp.recv_from(&mut sink).is_ok() {}
                    if Instant::now() >= report_at {
                        if let Some(to) = reports_to {
                            let _ = rtcp.send_to(&receiver_report(*ssrc), to);
                        }
                        report_at = Instant::now() + Duration::from_secs(5);
                    }
                    // Answers to keep-alives come on the RTSP connection.
                    if !self.closed && self.fill(Duration::from_millis(1)).is_ok() {
                        while let Some((_, used)) = parse_message(&self.buf) {
                            self.buf.drain(..used);
                        }
                    }
                }
                Carrier::Tcp { channel } => {
                    for (ch, data) in std::mem::take(&mut self.early) {
                        if ch == *channel {
                            last = Some(Instant::now());
                            on_rtp(&data)?;
                        }
                    }
                    self.fill(Duration::from_millis(100))?;
                    while let Some((message, used)) = parse_message(&self.buf) {
                        self.buf.drain(..used);
                        if let Message::Data(ch, data) = message
                            && ch == *channel
                        {
                            last = Some(Instant::now());
                            on_rtp(&data)?;
                        }
                    }
                }
            }
            if Instant::now() >= alive_at && !self.closed {
                let method = self.keepalive;
                if self.write_request(method, uri, &[]).is_err() {
                    self.closed = true;
                }
                alive_at = Instant::now() + every;
            }
            match last {
                None if started.elapsed() > timing.first_packet => return Ok(Ended::NoPackets),
                Some(t) if t.elapsed() > timing.stall => return Ok(Ended::Stalled),
                _ => {}
            }
        }
    }
}

/// Errors that only mean "nothing yet". Windows also reports a reset on a
/// UDP socket when an earlier packet out of it bounced, which is no reason
/// to stop listening.
fn passing(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        ErrorKind::WouldBlock
            | ErrorKind::TimedOut
            | ErrorKind::Interrupted
            | ErrorKind::ConnectionReset
    )
}

/// An empty RTCP receiver report: enough to say Amber is still watching.
fn receiver_report(ssrc: u32) -> Vec<u8> {
    let mut report = vec![0x80, 201, 0, 1];
    report.extend_from_slice(&ssrc.to_be_bytes());
    report
}

/// Two UDP ports in a row, the first even, as RTP and RTCP use them.
fn bind_pair(v6: bool) -> Result<(UdpSocket, UdpSocket, u16), String> {
    let any: IpAddr = if v6 {
        IpAddr::from([0u16; 8])
    } else {
        IpAddr::from([0u8; 4])
    };
    for _ in 0..64 {
        let port = 50_000 + 2 * (random_u64() % 7_000) as u16;
        let Ok(rtp) = UdpSocket::bind(SocketAddr::new(any, port)) else {
            continue;
        };
        let Ok(rtcp) = UdpSocket::bind(SocketAddr::new(any, port + 1)) else {
            continue;
        };
        rtp.set_read_timeout(Some(Duration::from_millis(100)))
            .map_err(|err| err.to_string())?;
        rtcp.set_nonblocking(true).map_err(|err| err.to_string())?;
        return Ok((rtp, rtcp, port));
    }
    Err("Could not open ports for the camera's pictures".into())
}
