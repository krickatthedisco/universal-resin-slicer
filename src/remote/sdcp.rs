//! Chitu's Smart Device Control Protocol (SDCP), as Elegoo's printers
//! speak it.
//!
//! Version 3 (Saturn 4 Ultra, Mars 5 Ultra and later): JSON over a
//! WebSocket at `ws://printer:3030/websocket`; files go up in 1 MB pieces
//! to `http://printer:3030/uploadFile/upload`.
//!
//! Version 1 (Saturn 3 Ultra and other Chitu WiFi boards of its time): the
//! printer is told `M66666 <port>` over UDP and connects back to an MQTT
//! server Amber runs, subscribing to `/sdcp/request/<board>` and
//! publishing its status; to take a file it downloads it from a web
//! server Amber runs, at an address it is given.
//!
//! Both answer `M99999` on UDP port 3000 with who they are.

use super::http::{Auth, Body, Form, Http, open_file};
use super::mqtt::Broker;
use super::serve::Server;
use super::{
    Found, Kind, Link, Printer, RemoteFile, Snapshot, State, md5_file, now_ms, random_hex, resolve,
    unreachable, uuid4,
};
use serde_json::{Value, json};
use std::io::Read;
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::path::Path;
use std::time::{Duration, Instant};
use tungstenite::{Message, WebSocket};

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn number(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64))
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

/// Reads an answer to `M99999`: SDCP boards answer in JSON, early Chitu
/// boards with `NAME:` and friends in text.
pub(super) fn parse_answer(bytes: &[u8], from: SocketAddr) -> Option<Found> {
    let words = String::from_utf8_lossy(bytes);
    if let Ok(v) = serde_json::from_str::<Value>(words.trim()) {
        let data = &v["Data"];
        let (a, kind) = if data.get("Attributes").is_some() {
            (&data["Attributes"], Kind::Sdcp1)
        } else if data.get("MainboardID").is_some() {
            let version = text(&data["ProtocolVersion"]);
            let kind = if version.starts_with("V1") {
                Kind::Sdcp1
            } else {
                Kind::Sdcp3
            };
            (data, kind)
        } else {
            return None;
        };
        let ip = text(&a["MainboardIP"]);
        let host = if ip.is_empty() || ip == "0.0.0.0" {
            from.ip().to_string()
        } else {
            ip
        };
        let machine = text(&a["MachineName"]);
        let name = [text(&a["Name"]), machine.clone()]
            .into_iter()
            .find(|s| !s.is_empty())
            .unwrap_or_else(|| host.clone());
        let mut about = vec![kind.short().to_string()];
        if !machine.is_empty() {
            about.insert(0, machine);
        }
        let firmware = text(&a["FirmwareVersion"]);
        if !firmware.is_empty() {
            about.push(format!("firmware {firmware}"));
        }
        return Some(Found {
            name,
            kind,
            host,
            id: text(&a["MainboardID"]),
            about: about.join(" · "),
        });
    }
    // Early Chitu boards: `ok MAC:… IP:… VER:… NAME:…`.
    let field = |key: &str| {
        let at = words.find(key)? + key.len();
        let value: String = words[at..]
            .chars()
            .take_while(|c| !c.is_whitespace() && *c != ',' && *c != ';')
            .collect();
        (!value.is_empty()).then_some(value)
    };
    let name = field("NAME:")?;
    let mut about = vec![Kind::ChituUdp.short().to_string()];
    if let Some(version) = field("VER:") {
        about.push(format!("firmware {version}"));
    }
    Some(Found {
        name,
        kind: Kind::ChituUdp,
        host: from.ip().to_string(),
        id: field("ID:").unwrap_or_default(),
        about: about.join(" · "),
    })
}

/// Asks one board who it is, by UDP.
fn hello(addr: SocketAddr, wait: Duration) -> Result<Value, String> {
    let socket = UdpSocket::bind("0.0.0.0:0").map_err(|err| err.to_string())?;
    let end = Instant::now() + wait;
    let mut buf = [0u8; 8192];
    for _ in 0..3 {
        socket
            .send_to(b"M99999", addr)
            .map_err(|err| unreachable(addr, &err))?;
        let left = end.saturating_duration_since(Instant::now()) / 2;
        socket
            .set_read_timeout(Some(left.max(Duration::from_millis(100))))
            .map_err(|err| err.to_string())?;
        if let Ok((n, _)) = socket.recv_from(&mut buf)
            && let Ok(v) = serde_json::from_slice::<Value>(&buf[..n])
        {
            return Ok(v);
        }
        if Instant::now() >= end {
            break;
        }
    }
    Err(format!("The printer at {} did not answer", addr.ip()))
}

fn print_problem(code: u64, v1: bool) -> Option<String> {
    let text = match (code, v1) {
        (0, _) => return None,
        (1, false) => "The file failed its MD5 check · send it again",
        (2, false) => "The printer could not read the file",
        (3, false) => "The file was sliced for a different screen resolution",
        (4, false) => "The printer does not know this file format",
        (5, false) => "The file was sliced for a different printer model",
        (1, true) => "The file is not one the printer can print",
        (2, true) => "The print failed",
        (3, true) => "The file was sliced for a different screen resolution",
        (4, true) => "The printer does not take this kind of file",
        _ => return Some(format!("The printer reported error {code}.")),
    };
    Some(text.into())
}

fn ack_problem(cmd: u32, ack: u64) -> String {
    match (cmd, ack) {
        (128, 1) => "The printer is busy".into(),
        (128, 2) => "The printer cannot find that file".into(),
        (128, 3) => "The file did not pass its MD5 check".into(),
        (128, 4) => "The printer could not read the file".into(),
        (128, 5) => "The file was sliced for a different screen resolution".into(),
        (128, 6) => "The printer does not know this file format".into(),
        (128, 7) => "The file was sliced for a different printer model".into(),
        (386, 1) => {
            "Camera viewer limit reached · close it in other apps, or restart the printer".into()
        }
        (386, 2) => "This printer has no camera".into(),
        _ => format!("The printer turned the request down (code {ack})"),
    }
}

/// Details both versions report.
fn details(status: &Value, out: &mut Vec<(String, String)>) {
    for (key, label) in [("TempOfUVLED", "UV LED"), ("TempOfBox", "Inside")] {
        if let Some(t) = status[key].as_f64().filter(|t| *t > 0.0) {
            let target = status["TempTargetBox"].as_f64().filter(|t| *t > 0.0);
            let value = match (key, target) {
                ("TempOfBox", Some(goal)) => format!("{t:.0} °C (heating to {goal:.0} °C)"),
                _ => format!("{t:.0} °C"),
            };
            out.push((label.into(), value));
        }
    }
    if let Some(n) = number(&status["ReleaseFilm"]).filter(|n| *n > 0) {
        out.push(("Film releases".into(), n.to_string()));
    }
    if let Some(s) = number(&status["PrintScreen"]).filter(|s| *s > 0) {
        out.push(("Screen use".into(), format!("{:.0} h", s as f64 / 3600.0)));
    }
}

fn layers_and_time(print: &Value, out: &mut Snapshot) {
    let (at, all) = (
        number(&print["CurrentLayer"]).unwrap_or(0) as u32,
        number(&print["TotalLayer"]).unwrap_or(0) as u32,
    );
    if all > 0 {
        out.layer = Some((at.min(all), all));
    }
    let (now, total) = (
        number(&print["CurrentTicks"]).unwrap_or(0),
        number(&print["TotalTicks"]).unwrap_or(0),
    );
    if now > 0 {
        out.elapsed = Some(Duration::from_millis(now));
    }
    if total > now && out.state.active() {
        out.remaining = Some(Duration::from_millis(total - now));
    }
    let file = text(&print["Filename"]);
    if !file.is_empty() {
        out.file = Some(file);
    }
}

/// A version 3 status message.
pub(super) fn snapshot_v3(status: &Value) -> Snapshot {
    let current: Vec<u64> = match &status["CurrentStatus"] {
        Value::Array(a) => a.iter().filter_map(number).collect(),
        v => number(v).into_iter().collect(),
    };
    let print = &status["PrintInfo"];
    let p = number(&print["Status"]).unwrap_or(0);
    let mut s = Snapshot {
        state: match p {
            1..=4 => State::Printing,
            5 => State::Pausing,
            6 => State::Paused,
            7 => State::Stopping,
            8 => State::Stopped,
            9 => State::Finished,
            10 => State::Busy,
            _ => State::Idle,
        },
        ..Snapshot::default()
    };
    s.doing = match p {
        1 => Some("Homing".into()),
        2 => Some("Lowering".into()),
        3 => Some("Exposing".into()),
        4 => Some("Lifting".into()),
        10 => Some("Checking the file".into()),
        _ => None,
    };
    if matches!(s.state, State::Idle | State::Finished | State::Stopped) {
        if current.contains(&2) {
            s.state = State::Busy;
            s.doing = Some("Taking in a file".into());
        } else if current.contains(&3) {
            s.state = State::Busy;
            s.doing = Some("Running an exposure test".into());
        } else if current.contains(&4) {
            s.state = State::Busy;
            s.doing = Some("Testing its parts".into());
        } else if current.contains(&1) && s.state == State::Idle {
            s.state = State::Printing;
            s.doing = Some("Starting".into());
        }
    }
    layers_and_time(print, &mut s);
    if let Some(problem) = print_problem(number(&print["ErrorNumber"]).unwrap_or(0), false) {
        if !s.state.active() {
            s.state = State::Error;
        }
        s.problem = Some(problem);
    }
    details(status, &mut s.details);
    s
}

/// A version 1 status message, and where a file transfer stands:
/// (status, bytes so far, bytes in all, file name).
pub(super) fn snapshot_v1(status: &Value) -> (Snapshot, Option<(u64, u64, u64, String)>) {
    let current = number(&status["CurrentStatus"]).unwrap_or(0);
    let print = &status["PrintInfo"];
    let p = number(&print["Status"]).unwrap_or(0);
    let mut s = Snapshot {
        state: match p {
            1..=4 | 12 => State::Printing,
            5 | 6 => State::Pausing,
            7 | 8 => State::Paused,
            9 | 10 => State::Stopping,
            13 | 14 => State::Stopped,
            15 => State::Error,
            16 => State::Finished,
            _ => State::Idle,
        },
        ..Snapshot::default()
    };
    s.doing = match p {
        1 => Some("Starting".into()),
        2..=4 => Some("Exposing and lifting".into()),
        12 => Some("Finishing".into()),
        _ => None,
    };
    layers_and_time(print, &mut s);
    if let Some(problem) = print_problem(number(&print["ErrorNumber"]).unwrap_or(0), true) {
        if !s.state.active() {
            s.state = State::Error;
        }
        s.problem = Some(problem);
    }
    let info = &status["FileTransferInfo"];
    let transfer = info.is_object().then(|| {
        (
            number(&info["Status"]).unwrap_or(0),
            number(&info["DownloadOffset"]).unwrap_or(0),
            number(&info["FileTotalSize"]).unwrap_or(0),
            text(&info["Filename"]),
        )
    });
    if current == 2 {
        if let Some((_, done, all, _)) = &transfer {
            s.receiving = Some((*done, *all));
        }
        if !s.state.active() {
            s.state = State::Busy;
            s.doing = Some("Taking in a file".into());
        }
    }
    details(status, &mut s.details);
    (s, transfer)
}

fn file_list(answer: &Value) -> Vec<RemoteFile> {
    let mut files: Vec<RemoteFile> = answer["FileList"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter(|f| number(&f["type"]).unwrap_or(1) != 0)
                .filter_map(|f| {
                    let id = text(&f["name"]);
                    let name = id.rsplit('/').next().unwrap_or(&id).to_string();
                    (!name.is_empty()).then(|| RemoteFile {
                        name,
                        size: number(&f["usedSize"]).or_else(|| number(&f["size"])),
                        id,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    files.sort_by_key(|a| a.name.to_lowercase());
    files
}

// ---------------------------------------------------------------------------
// Version 3

pub(super) struct V3 {
    host: String,
    port: u16,
    id: String,
    ws: WebSocket<TcpStream>,
    last: Snapshot,
    asked: Option<Instant>,
    pinged: Instant,
    heard: Instant,
}

impl V3 {
    pub fn open(printer: &Printer) -> Result<Self, String> {
        let (host, port) = printer.address();
        let mut id = printer.id.clone();
        if id.is_empty()
            && let Ok(v) = resolve(&host, 3000).and_then(|a| hello(a, Duration::from_millis(1500)))
        {
            id = text(&v["Data"]["MainboardID"]);
        }
        let addr = resolve(&host, port)?;
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
            .map_err(|err| unreachable(format!("{host}:{port}"), &err))?;
        let _ = stream.set_nodelay(true);
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .and_then(|()| stream.set_write_timeout(Some(Duration::from_secs(10))))
            .map_err(|err| err.to_string())?;
        let url = if host.contains(':') {
            format!("ws://[{host}]:{port}/websocket")
        } else {
            format!("ws://{host}:{port}/websocket")
        };
        let (ws, _) = super::web_socket(&url, stream)
            .map_err(|err| format!("{host} did not open its WebSocket: {err}"))?;
        ws.get_ref()
            .set_read_timeout(Some(Duration::from_millis(150)))
            .map_err(|err| err.to_string())?;
        let mut link = V3 {
            host,
            port,
            id,
            ws,
            last: Snapshot::default(),
            asked: None,
            pinged: Instant::now(),
            heard: Instant::now(),
        };
        if link.id.is_empty() {
            // The board names itself in what it sends.
            let _ = link.request(1, json!({}));
            link.pump(Duration::from_secs(3), None)?;
            if link.id.is_empty() {
                return Err("The printer did not say which board it is".into());
            }
        }
        let _ = link.request(1, json!({}));
        Ok(link)
    }

    fn request(&mut self, cmd: u32, data: Value) -> Result<String, String> {
        let request_id = random_hex(16);
        let message = json!({
            "Id": self.id,
            "Data": {
                "Cmd": cmd,
                "Data": data,
                "RequestID": request_id,
                "MainboardID": self.id,
                "TimeStamp": now_ms() / 1000,
                "From": 0,
            },
            "Topic": format!("sdcp/request/{}", self.id),
        });
        self.ws
            .send(Message::text(message.to_string()))
            .map_err(|err| format!("Lost the printer: {err}"))?;
        Ok(request_id)
    }

    /// Sends a command and waits for its answer.
    fn ask(&mut self, cmd: u32, data: Value) -> Result<Value, String> {
        let request = self.request(cmd, data)?;
        let answer = self
            .pump(Duration::from_secs(10), Some(&request))?
            .ok_or("The printer did not answer")?;
        match number(&answer["Ack"]) {
            Some(0) | None => Ok(answer),
            Some(ack) => Err(ack_problem(cmd, ack)),
        }
    }

    /// Reads what the board sends for up to `wait`, keeping the status up
    /// to date; returns the answer to request `want` when it comes.
    fn pump(&mut self, wait: Duration, want: Option<&str>) -> Result<Option<Value>, String> {
        let end = Instant::now() + wait;
        loop {
            match self.ws.read() {
                Ok(Message::Text(t)) => {
                    self.heard = Instant::now();
                    if let Some(answer) = self.handle(t.as_str(), want) {
                        return Ok(Some(answer));
                    }
                }
                Ok(Message::Close(_)) => return Err("The printer closed the connection".into()),
                Ok(_) => self.heard = Instant::now(),
                Err(tungstenite::Error::Io(err))
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(err) => return Err(format!("Lost the printer: {err}")),
            }
            if Instant::now() >= end {
                return Ok(None);
            }
        }
    }

    fn handle(&mut self, message: &str, want: Option<&str>) -> Option<Value> {
        if message.trim() == "pong" {
            return None;
        }
        let v: Value = serde_json::from_str(message).ok()?;
        let topic = text(&v["Topic"]);
        if self.id.is_empty() {
            let board = [text(&v["MainboardID"]), text(&v["Data"]["MainboardID"])]
                .into_iter()
                .find(|s| !s.is_empty());
            if let Some(board) = board {
                self.id = board;
            }
        }
        if topic.starts_with("sdcp/status/") || v.get("Status").is_some_and(Value::is_object) {
            self.last = snapshot_v3(&v["Status"]);
        } else if topic.starts_with("sdcp/attributes/") {
            let a = &v["Attributes"];
            let mut about = Vec::new();
            for (key, label) in [
                ("MachineName", "Model"),
                ("FirmwareVersion", "Firmware"),
                ("Resolution", "Screen"),
            ] {
                let value = text(&a[key]);
                if !value.is_empty() {
                    about.push((label.to_string(), value));
                }
            }
            if let (Some(watching), Some(most)) = (
                number(&a["NumberOfVideoStreamConnected"]),
                number(&a["MaximumVideoStreamAllowed"]),
            ) {
                about.push(("Camera viewers".into(), format!("{watching} of {most}")));
            }
            if !about.is_empty() {
                self.last
                    .details
                    .retain(|(k, _)| !about.iter().any(|(l, _)| l == k));
                self.last.details.extend(about);
            }
        } else if topic.starts_with("sdcp/response/") {
            let data = &v["Data"];
            if want.is_some_and(|w| text(&data["RequestID"]) == w) {
                return Some(data["Data"].clone());
            }
        } else if topic.starts_with("sdcp/error/") {
            let code = number(&v["Data"]["Data"]["ErrorCode"]).unwrap_or(0);
            self.last.problem = Some(match code {
                1 => "The file did not pass its MD5 check".into(),
                2 => "The file is not in a format the printer reads".into(),
                _ => format!("The printer reported error {code}."),
            });
        } else if topic.starts_with("sdcp/notice/") {
            let words = text(&v["Data"]["Data"]["Message"]);
            if !words.is_empty() {
                self.last.problem = Some(words);
            }
        }
        None
    }

    /// Keeps the connection alive: the board drops it after a minute of
    /// silence.
    fn tend(&mut self) -> Result<(), String> {
        if self.pinged.elapsed() > Duration::from_secs(20) {
            self.ws
                .send(Message::text("ping"))
                .map_err(|err| format!("Lost the printer: {err}"))?;
            self.pinged = Instant::now();
        }
        Ok(())
    }
}

impl Link for V3 {
    fn poll(&mut self) -> Result<Snapshot, String> {
        self.tend()?;
        if self
            .asked
            .is_none_or(|t| t.elapsed() > Duration::from_secs(4))
        {
            self.request(0, json!({}))?;
            self.asked = Some(Instant::now());
        }
        self.pump(Duration::from_millis(700), None)?;
        if self.heard.elapsed() > Duration::from_secs(60) {
            return Err("The printer has stopped answering".into());
        }
        Ok(self.last.clone())
    }

    fn send(
        &mut self,
        path: &Path,
        name: &str,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<(), String> {
        let md5 = md5_file(path)?;
        let (mut file, total) = open_file(path)?;
        let uuid = uuid4();
        let http = Http::new(&self.host, self.port, Auth::None);
        let mut buf = vec![0u8; 1 << 20];
        let mut offset = 0u64;
        loop {
            let mut n = 0;
            while n < buf.len() {
                let got = file.read(&mut buf[n..]).map_err(|err| err.to_string())?;
                if got == 0 {
                    break;
                }
                n += got;
            }
            if n == 0 && offset >= total && offset > 0 {
                break;
            }
            let (offset_text, total_text) = (offset.to_string(), total.to_string());
            let form = Form::new(
                &[
                    ("S-File-MD5", &md5),
                    ("Check", "1"),
                    ("Offset", &offset_text),
                    ("Uuid", &uuid),
                    ("TotalSize", &total_text),
                ],
                "File",
                name,
            );
            let body = form.around(&buf[..n]);
            let kind = form.content_type();
            let reply =
                http.request("POST", "/uploadFile/upload", &[], Body::Bytes(&body, &kind))?;
            let answer = reply.json().unwrap_or(Value::Null);
            if !reply.ok() || answer["success"].as_bool() == Some(false) {
                let why = answer["messages"]
                    .as_array()
                    .and_then(|m| m.first())
                    .map(|m| text(&m["message"]))
                    .filter(|m| !m.is_empty())
                    .unwrap_or_else(|| format!("status {}", reply.status));
                return Err(format!("The printer turned the file down: {why}."));
            }
            offset += n as u64;
            if !progress(offset, total) {
                return Err("Stopped sending".into());
            }
            self.tend()?;
            let _ = self.pump(Duration::ZERO, None);
            if offset >= total {
                break;
            }
        }
        Ok(())
    }

    fn start(&mut self, file: &str) -> Result<(), String> {
        self.ask(128, json!({"Filename": file, "StartLayer": 0}))
            .map(|_| ())
    }

    fn pause(&mut self) -> Result<(), String> {
        self.ask(129, json!({})).map(|_| ())
    }

    fn resume(&mut self) -> Result<(), String> {
        self.ask(131, json!({})).map(|_| ())
    }

    fn stop(&mut self) -> Result<(), String> {
        self.ask(130, json!({})).map(|_| ())
    }

    fn files(&mut self) -> Result<Vec<RemoteFile>, String> {
        let answer = self.ask(258, json!({"Url": "/local/"}))?;
        Ok(file_list(&answer))
    }

    fn delete(&mut self, file: &RemoteFile) -> Result<(), String> {
        self.ask(259, json!({"FileList": [file.id], "FolderList": []}))
            .map(|_| ())
    }

    fn camera(&mut self) -> Result<String, String> {
        let answer = self.ask(386, json!({"Enable": 1}))?;
        camera_address(&text(&answer["VideoUrl"]))
    }

    fn camera_off(&mut self) -> Result<(), String> {
        self.ask(386, json!({"Enable": 0})).map(|_| ())
    }

    fn raw_command(&mut self, command: &str) -> Result<String, String> {
        let (cmd, data) = parse_sdcp_console(command)?;
        let answer = self.ask(cmd, data)?;
        Ok(serde_json::to_string_pretty(&answer).unwrap_or_else(|_| answer.to_string()))
    }
}

/// Parses an SDCP console command: either `{"Cmd": 0, "Data": {}}` or `0 {}` / `258 {"Url":"/local/"}`.
fn parse_sdcp_console(command: &str) -> Result<(u32, Value), String> {
    let trimmed = command.trim();
    if trimmed.starts_with('{') {
        let v: Value =
            serde_json::from_str(trimmed).map_err(|e| format!("Invalid JSON command: {e}"))?;
        let cmd = number(&v["Cmd"])
            .ok_or_else(|| r#"JSON command must include numeric "Cmd""#.to_string())?
            as u32;
        let data = v.get("Data").cloned().unwrap_or_else(|| json!({}));
        return Ok((cmd, data));
    }
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let head = parts.next().unwrap_or("");
    let cmd: u32 = head
        .trim_start_matches("Cmd:")
        .trim_start_matches("cmd:")
        .parse()
        .map_err(|_| {
            r#"Enter an SDCP command number (e.g. `0`, `1`, `258 {"Url":"/local/"}`) or JSON"#
                .to_string()
        })?;
    let data = match parts.next().map(str::trim).filter(|s| !s.is_empty()) {
        Some(rest) => {
            serde_json::from_str(rest).map_err(|e| format!("Invalid JSON payload: {e}"))?
        }
        None => json!({}),
    };
    Ok((cmd, data))
}

/// The camera address a printer gave, with its scheme: resin printers
/// stream RTSP on port 554 and leave the scheme out, as some boards that
/// stream pictures over HTTP do too.
pub(super) fn camera_address(url: &str) -> Result<String, String> {
    let url = url.trim();
    if url.is_empty() {
        return Err("The printer did not give a camera address".into());
    }
    if url.contains("://") {
        return Ok(url.to_string());
    }
    let authority = url.split('/').next().unwrap_or_default();
    let port = match authority.rsplit_once(':') {
        // An IPv6 address without a port ends in ']'.
        Some((host, port)) if !host.is_empty() && !port.contains(']') => port.parse::<u16>().ok(),
        _ => None,
    };
    let scheme = match port {
        None | Some(554) => "rtsp",
        Some(_) => "http",
    };
    Ok(format!("{scheme}://{url}"))
}

// ---------------------------------------------------------------------------
// Version 1

pub(super) struct V1 {
    id: String,
    /// The `Id` the board gave in its hello, used on every request.
    machine: String,
    broker: Broker,
    files: Server,
    last: Snapshot,
    transfer: Option<(u64, u64, u64, String)>,
    heard: Instant,
}

impl V1 {
    pub fn open(printer: &Printer) -> Result<Self, String> {
        let (host, port) = printer.address();
        let addr = resolve(&host, port)?;
        let v = hello(addr, Duration::from_secs(2))?;
        let data = &v["Data"];
        let attributes = if data.get("Attributes").is_some() {
            &data["Attributes"]
        } else {
            data
        };
        let id = [text(&attributes["MainboardID"]), printer.id.clone()]
            .into_iter()
            .find(|s| !s.is_empty())
            .ok_or("The printer did not say which board it is")?;
        let machine = text(&v["Id"]);
        // Only the network the printer is on can reach what it connects to.
        let at = super::address_facing(addr);
        let mut broker = Broker::bind(at)?;
        let files = Server::start(at)?;
        let socket = UdpSocket::bind((at, 0)).map_err(|err| err.to_string())?;
        socket
            .send_to(format!("M66666 {}", broker.port()).as_bytes(), addr)
            .map_err(|err| unreachable(&host, &err))?;
        broker.accept(&id, Duration::from_secs(10)).map_err(|err| {
            format!(
                "{err} · the printer connects back to this computer on port {} · allow Amber through the firewall",
                broker.port()
            )
        })?;
        let mut link = V1 {
            id,
            machine,
            broker,
            files,
            last: Snapshot::default(),
            transfer: None,
            heard: Instant::now(),
        };
        if let Some(status) = data.get("Status") {
            link.take_status(status);
        }
        for (cmd, payload) in [
            (0, Value::Null),
            (1, Value::Null),
            (512, json!({"TimePeriod": 5000})),
        ] {
            // Older firmware does not answer every one of these.
            let _ = link.ask_for(cmd, payload, Duration::from_secs(4));
        }
        Ok(link)
    }

    fn take_status(&mut self, status: &Value) {
        let (snapshot, transfer) = snapshot_v1(status);
        self.last = snapshot;
        self.transfer = transfer;
    }

    fn request(&mut self, cmd: u32, data: Value) -> Result<String, String> {
        let request_id = random_hex(16);
        let message = json!({
            "Id": self.machine,
            "Data": {
                "Cmd": cmd,
                "Data": data,
                "From": 0,
                "MainboardID": self.id,
                "RequestID": request_id,
                "TimeStamp": now_ms(),
            },
        });
        let topic = format!("/sdcp/request/{}", self.id);
        self.broker
            .publish(&topic, message.to_string().as_bytes())?;
        Ok(request_id)
    }

    fn ask_for(&mut self, cmd: u32, data: Value, wait: Duration) -> Result<Value, String> {
        let request = self.request(cmd, data)?;
        let answer = self
            .pump(wait, Some(&request))?
            .ok_or("The printer did not answer")?;
        match number(&answer["Ack"]) {
            Some(0) | None => Ok(answer),
            Some(ack) => Err(ack_problem(cmd, ack)),
        }
    }

    fn pump(&mut self, wait: Duration, want: Option<&str>) -> Result<Option<Value>, String> {
        let end = Instant::now() + wait;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let Some((topic, payload)) = self.broker.read(left)? else {
                return Ok(None);
            };
            self.heard = Instant::now();
            let Ok(v) = serde_json::from_slice::<Value>(&payload) else {
                continue;
            };
            if topic.starts_with("/sdcp/status/") {
                let status = v["Data"]["Status"].clone();
                self.take_status(&status);
            } else if topic.starts_with("/sdcp/response/") {
                let data = &v["Data"];
                if want.is_some_and(|w| text(&data["RequestID"]) == w) {
                    return Ok(Some(data["Data"].clone()));
                }
            }
            if Instant::now() >= end {
                return Ok(None);
            }
        }
    }
}

impl Link for V1 {
    fn poll(&mut self) -> Result<Snapshot, String> {
        self.pump(Duration::from_millis(700), None)?;
        if self.heard.elapsed() > Duration::from_secs(20) {
            // Ask outright: the board reports every five seconds when
            // asked, so this long a silence means it is gone.
            self.request(0, Value::Null)?;
            self.pump(Duration::from_secs(3), None)?;
            if self.heard.elapsed() > Duration::from_secs(20) {
                return Err("The printer has stopped answering".into());
            }
        }
        Ok(self.last.clone())
    }

    fn send(
        &mut self,
        path: &Path,
        name: &str,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<(), String> {
        let md5 = md5_file(path)?;
        let total = std::fs::metadata(path)
            .map_err(|err| err.to_string())?
            .len();
        let ext = name
            .rsplit_once('.')
            .map_or("bin", |(_, e)| e)
            .to_ascii_lowercase();
        let served = format!("{}.{ext}", random_hex(16));
        let sent = self.files.offer(&served, path, &md5);
        let url = format!("http://${{ipaddr}}:{}/{served}", self.files.port());
        let result = (|| {
            self.ask_for(
                256,
                json!({
                    "Check": 0,
                    "CleanCache": 1,
                    "Compress": 0,
                    "FileSize": total,
                    "Filename": name,
                    "MD5": md5,
                    "URL": url,
                }),
                Duration::from_secs(10),
            )?;
            let mut moved = Instant::now();
            let mut last = 0u64;
            let mut began = false;
            loop {
                self.pump(Duration::from_millis(400), None)?;
                let served_bytes = sent.load(std::sync::atomic::Ordering::Relaxed);
                let (state, offset, _, file) = self.transfer.clone().unwrap_or_default();
                let ours = file.is_empty() || file == name || file.ends_with(name);
                if ours && matches!(state, 0 | 1) && (offset > 0 || served_bytes > 0) {
                    began = true;
                }
                let done = if ours {
                    offset.max(served_bytes)
                } else {
                    served_bytes
                };
                if !progress(done.min(total), total) {
                    return Err("Stopped sending".to_string());
                }
                // A small file can be fetched before the board first
                // reports on it, so all of it served counts as begun.
                if ours && (began || served_bytes >= total) {
                    match state {
                        2 => return Ok(()),
                        3 => return Err("The printer could not take the file".into()),
                        4 => {
                            return Err("The file did not pass its MD5 check on the printer".into());
                        }
                        5 => return Err("The printer cancelled the transfer".into()),
                        _ => {}
                    }
                }
                if served_bytes >= total && !began && moved.elapsed() > Duration::from_secs(10) {
                    // It took every byte but never said; take it as done.
                    return Ok(());
                }
                if done != last {
                    last = done;
                    moved = Instant::now();
                } else if moved.elapsed() > Duration::from_secs(45) {
                    return Err("The printer stopped taking the file".into());
                }
            }
        })();
        self.files.withdraw(&served);
        result
    }

    fn start(&mut self, file: &str) -> Result<(), String> {
        self.ask_for(
            128,
            json!({"Filename": file, "StartLayer": 0}),
            Duration::from_secs(10),
        )
        .map(|_| ())
    }

    fn pause(&mut self) -> Result<(), String> {
        self.ask_for(129, Value::Null, Duration::from_secs(10))
            .map(|_| ())
    }

    fn resume(&mut self) -> Result<(), String> {
        self.ask_for(131, Value::Null, Duration::from_secs(10))
            .map(|_| ())
    }

    fn stop(&mut self) -> Result<(), String> {
        self.ask_for(130, Value::Null, Duration::from_secs(10))
            .map(|_| ())
    }

    fn raw_command(&mut self, command: &str) -> Result<String, String> {
        let (cmd, data) = parse_sdcp_console(command)?;
        let answer = self.ask_for(cmd, data, Duration::from_secs(6))?;
        Ok(serde_json::to_string_pretty(&answer).unwrap_or_else(|_| answer.to_string()))
    }
}

impl Drop for V1 {
    fn drop(&mut self) {
        // Let the board go, so it can be reached from elsewhere.
        let _ = self.request(64, Value::Null);
    }
}
