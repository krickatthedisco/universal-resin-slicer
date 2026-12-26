//! Anycubic's WiFi boards (Photon Mono X, Mono X 6K, Mono SE): text
//! commands on TCP port 6000, one to a connection, answered with fields
//! separated by commas and ending in `,end`. They print files already on
//! their USB stick, named by the number the board gives each one.

use super::{Link, Printer, RemoteFile, Snapshot, State, in_command, resolve, unreachable};
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

/// More than this is no answer, not even a long list of files.
const MOST_REPLY: usize = 1 << 20;

pub(super) struct Anycubic {
    addr: SocketAddr,
    host: String,
    about: Vec<(String, String)>,
    /// How far the print was at the last look.
    last: Option<f32>,
    /// The print was stopped from here, so its end is no finish.
    stopped: bool,
    /// The print that was on at the last look.
    file: Option<String>,
}

impl Anycubic {
    pub fn open(printer: &Printer) -> Result<Self, String> {
        let (host, port) = printer.address();
        let addr = resolve(&host, port)?;
        let mut link = Self {
            addr,
            host,
            about: Vec::new(),
            last: None,
            stopped: false,
            file: None,
        };
        let fields = link.ask("sysinfo")?;
        for (at, label) in [(1, "Model"), (2, "Firmware"), (4, "WiFi")] {
            if let Some(value) = fields.get(at).filter(|v| !v.is_empty()) {
                link.about.push((label.to_string(), value.clone()));
            }
        }
        Ok(link)
    }

    /// Sends one command on a connection of its own; the answer's fields,
    /// the command's name first.
    fn ask(&self, command: &str) -> Result<Vec<String>, String> {
        let mut stream = TcpStream::connect_timeout(&self.addr, Duration::from_secs(3))
            .map_err(|err| unreachable(&self.host, &err))?;
        let _ = stream.set_nodelay(true);
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .and_then(|()| stream.set_read_timeout(Some(Duration::from_millis(300))))
            .map_err(|err| err.to_string())?;
        let request = format!("{},end", command.trim_end_matches(",end"));
        stream
            .write_all(request.as_bytes())
            .map_err(|err| format!("Lost the printer: {err}"))?;
        let name = command.split(',').next().unwrap_or(command);
        let end = Instant::now() + Duration::from_secs(10);
        let mut reply = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    reply.extend_from_slice(&buf[..n]);
                    if answer(&reply, name).is_some() || reply.len() > MOST_REPLY {
                        break;
                    }
                }
                Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(err) => return Err(format!("Lost the printer: {err}")),
            }
            if Instant::now() >= end {
                break;
            }
        }
        answer(&reply, name).ok_or_else(|| {
            if reply.is_empty() {
                format!("The printer at {} did not answer", self.host)
            } else {
                format!(
                    "The printer's answer was not understood: {}",
                    String::from_utf8_lossy(&reply[..reply.len().min(120)])
                )
            }
        })
    }

    /// A command answered `OK` or `ERROR…`.
    fn order(&self, command: &str, not_now: &str) -> Result<(), String> {
        let fields = self.ask(command)?;
        let word = fields.get(1).map(String::as_str).unwrap_or("");
        if word.eq_ignore_ascii_case("ok") {
            Ok(())
        } else if word.eq_ignore_ascii_case("error1") {
            Err(not_now.to_string())
        } else {
            Err(format!("The printer turned it down ({word})"))
        }
    }
}

/// The fields of the answer to `name` in what has come so far, once it is
/// whole.
fn answer(reply: &[u8], name: &str) -> Option<Vec<String>> {
    let text = String::from_utf8_lossy(reply);
    let mut pieces: Vec<&str> = text.split(",end").collect();
    // What follows the last `,end` is not whole yet.
    pieces.pop();
    let fields = |piece: &str| -> Vec<String> {
        piece
            .trim_start_matches([',', '\r', '\n', ' '])
            .split(',')
            .map(|f| f.trim().to_string())
            .collect()
    };
    let all: Vec<Vec<String>> = pieces.into_iter().map(fields).collect();
    let found = all
        .iter()
        .find(|f| f.first().is_some_and(|c| c.eq_ignore_ascii_case(name)))
        .or_else(|| all.first())?;
    Some(found.clone())
}

fn number(fields: &[String], at: usize) -> Option<f64> {
    fields
        .get(at)?
        .trim_start_matches('~')
        .trim_end_matches(|c: char| c.is_ascii_alphabetic())
        .trim()
        .parse()
        .ok()
}

/// `getstatus,print,Part.pwmb/46.pwmb,2338,88,2062,51744,6844,~178mL,UV,39.38,0.05,0`:
/// state, file shown/as known, layers in all, percent, layer, seconds
/// gone, seconds left, resin, light, …, layer height.
pub(super) fn status(fields: &[String]) -> Snapshot {
    let word = fields
        .get(1)
        .map(|w| w.to_ascii_lowercase())
        .unwrap_or_default();
    let mut s = Snapshot {
        state: match word.as_str() {
            "print" | "printing" => State::Printing,
            "pause" | "paused" => State::Paused,
            "stop" | "stopped" | "free" | "idle" | "" => State::Idle,
            "finish" | "finished" | "complete" | "done" => State::Finished,
            _ => State::Busy,
        },
        ..Snapshot::default()
    };
    if s.state == State::Busy {
        s.doing = Some(word.clone());
    }
    if let Some(file) = fields.get(2).filter(|f| !f.is_empty()) {
        let shown = file
            .rsplit_once('/')
            .map_or(file.as_str(), |(shown, _)| shown);
        s.file = Some(shown.to_string());
    }
    if let (Some(all), Some(at)) = (number(fields, 3), number(fields, 5))
        && all > 0.0
    {
        s.layer = Some((at.max(0.0) as u32, all as u32));
    }
    if let Some(percent) = number(fields, 4) {
        s.progress = Some((percent as f32 / 100.0).clamp(0.0, 1.0));
    }
    if let Some(gone) = number(fields, 6).filter(|t| *t > 0.0) {
        s.elapsed = Some(Duration::from_secs_f64(gone));
    }
    if let Some(left) = number(fields, 7).filter(|t| *t > 0.0)
        && s.state.active()
    {
        s.remaining = Some(Duration::from_secs_f64(left));
    }
    if let Some(resin) = fields.get(8).filter(|r| !r.is_empty()) {
        s.details
            .push(("Resin".into(), resin.trim_start_matches('~').to_string()));
    }
    if let Some(height) = number(fields, 11).filter(|h| *h > 0.0) {
        s.details
            .push(("Layer height".into(), format!("{height} mm")));
    }
    s
}

/// `getfile,Part.pwmb/0.pwmb,Other.pwmb/1.pwmb`.
pub(super) fn file_list(fields: &[String]) -> Vec<RemoteFile> {
    fields
        .iter()
        .skip(1)
        .filter(|f| !f.is_empty())
        .map(|entry| {
            let (shown, known) = entry.rsplit_once('/').unwrap_or((entry, entry));
            RemoteFile {
                name: shown.to_string(),
                id: known.to_string(),
                size: None,
            }
        })
        .collect()
}

impl Link for Anycubic {
    fn poll(&mut self) -> Result<Snapshot, String> {
        let mut s = status(&self.ask("getstatus")?);
        if s.state.active() {
            self.last = s.fraction();
            self.file = s.file.clone();
        } else if s.state == State::Idle {
            // The board says nothing of a finish: a print that was nearly
            // done and was not stopped has finished.
            if self.last.is_some_and(|p| p > 0.97) && !self.stopped {
                s.state = State::Finished;
                s.file = self.file.clone();
            }
            self.last = None;
            self.stopped = false;
        }
        s.details.extend(self.about.iter().cloned());
        Ok(s)
    }

    fn start(&mut self, file: &str) -> Result<(), String> {
        self.order(
            &format!("goprint,{}", in_command(file, &[','])?),
            "The printer is printing already",
        )?;
        self.stopped = false;
        Ok(())
    }

    fn pause(&mut self) -> Result<(), String> {
        self.order("gopause", "The printer is not printing")
    }

    fn resume(&mut self) -> Result<(), String> {
        self.order("goresume", "The printer is not paused")
    }

    fn stop(&mut self) -> Result<(), String> {
        self.order("gostop", "The printer is not printing")?;
        self.stopped = true;
        Ok(())
    }

    fn files(&mut self) -> Result<Vec<RemoteFile>, String> {
        Ok(file_list(&self.ask("getfile")?))
    }

    fn delete(&mut self, file: &RemoteFile) -> Result<(), String> {
        self.order(
            &format!("delfile,{}", in_command(&file.id, &[','])?),
            "The printer cannot delete that now",
        )
    }

    fn raw_command(&mut self, command: &str) -> Result<String, String> {
        let fields = self.ask(command.trim())?;
        Ok(fields.join(","))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(text: &str) -> Vec<String> {
        answer(text.as_bytes(), text.split(',').next().unwrap()).unwrap()
    }

    #[test]
    fn a_status_line_reads_as_a_print_under_way() {
        let s = status(&split(
            "getstatus,print,Widget.pwmb/46.pwmb,2338,88,2062,51744,6844,~178mL,UV,39.38,0.05,0,end",
        ));
        assert_eq!(s.state, State::Printing);
        assert_eq!(s.file.as_deref(), Some("Widget.pwmb"));
        assert_eq!(s.layer, Some((2062, 2338)));
        assert_eq!(s.progress, Some(0.88));
        assert_eq!(s.elapsed, Some(Duration::from_secs(51744)));
        assert_eq!(s.remaining, Some(Duration::from_secs(6844)));
        assert!(s.details.iter().any(|(k, v)| k == "Resin" && v == "178mL"));
    }

    #[test]
    fn an_idle_board_says_stop() {
        let s = status(&split("getstatus,stop\r\n,end"));
        assert_eq!(s.state, State::Idle);
        assert!(s.layer.is_none());
    }

    #[test]
    fn files_are_named_as_shown_and_as_known() {
        let files = file_list(&split(
            "getfile,2 stands.pwmb/0.pwmb,Puller.pwmb/1.pwmb,end",
        ));
        assert_eq!(files.len(), 2);
        assert_eq!(
            (files[0].name.as_str(), files[0].id.as_str()),
            ("2 stands.pwmb", "0.pwmb")
        );
    }

    #[test]
    fn an_answer_is_whole_only_once_it_ends() {
        assert!(answer(b"getstatus,print,Wid", "getstatus").is_none());
        assert!(answer(b"getmode,0,end", "getmode").is_some());
    }
}
