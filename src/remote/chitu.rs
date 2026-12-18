//! Early Chitu WiFi boards (the original Anycubic Photon and Photon S,
//! Phrozen Shuffle, Wanhao D7 Plus and others of their time): G-code lines
//! over UDP port 3000, one command to a packet, answered in text lines
//! that end with `ok`.
//!
//! A file goes up with `M28 name`, then in pieces of at most 1280 bytes,
//! each followed by its offset in the file (four bytes, little-endian), an
//! XOR check of the piece and the offset, and the byte 0x83. The board
//! answers each piece with `ok`, or `resend <offset>` to have it again.
//! `M29` closes the file.

use super::http::open_file;
use super::{Link, Printer, RemoteFile, Snapshot, State, resolve, unreachable};
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::net::UdpSocket;
use std::path::Path;
use std::time::{Duration, Instant};

/// The most file a packet carries.
const PIECE: usize = 1280;

pub(super) struct ChituUdp {
    socket: UdpSocket,
    host: String,
    firmware: Option<String>,
    /// The board does not say it is paused, so remember asking.
    paused: bool,
    /// What Amber started, since the board does not say.
    printing: Option<String>,
    /// How far the print was at the last look.
    last: Option<f32>,
    /// The print was stopped from here, so its end is no finish.
    stopped: bool,
}

/// What ends the answer to each command.
fn ends_with_ok(line: &str) -> bool {
    line.starts_with("ok") || line.starts_with("Error") || line.starts_with("error")
}

impl ChituUdp {
    pub fn open(printer: &Printer) -> Result<Self, String> {
        let (host, port) = printer.address();
        let addr = resolve(&host, port)?;
        let local = if addr.is_ipv6() {
            "[::]:0"
        } else {
            "0.0.0.0:0"
        };
        let socket = UdpSocket::bind(local).map_err(|err| err.to_string())?;
        socket
            .connect(addr)
            .map_err(|err| unreachable(&host, &err))?;
        let mut link = Self {
            socket,
            host,
            firmware: None,
            paused: false,
            printing: None,
            last: None,
            stopped: false,
        };
        let lines = link.ask("M4002", Duration::from_secs(2), ends_with_ok)?;
        link.firmware = lines
            .iter()
            .find_map(|l| l.strip_prefix("ok"))
            .map(|v| v.trim().trim_start_matches(':').trim().to_string())
            .filter(|v| !v.is_empty() && v.chars().any(|c| c.is_ascii_digit()));
        Ok(link)
    }

    /// Throws away anything left over from an earlier answer.
    fn drain(&mut self) {
        let mut buf = [0u8; 2048];
        if self.socket.set_nonblocking(true).is_ok() {
            while self.socket.recv(&mut buf).is_ok() {}
            let _ = self.socket.set_nonblocking(false);
        }
    }

    /// Sends `command` and gathers the lines that come back.
    fn ask(
        &mut self,
        command: &str,
        wait: Duration,
        last: impl Fn(&str) -> bool,
    ) -> Result<Vec<String>, String> {
        self.drain();
        self.socket
            .send(command.as_bytes())
            .map_err(|err| unreachable(&self.host, &err))?;
        self.gather(wait, last)
    }

    /// Lines until one that `last` says ends the answer (and a moment more
    /// for any that trail it), or until `wait` runs out.
    fn gather(
        &mut self,
        wait: Duration,
        last: impl Fn(&str) -> bool,
    ) -> Result<Vec<String>, String> {
        let mut lines = Vec::new();
        let mut end = Instant::now() + wait;
        let mut done = false;
        let mut buf = [0u8; 4096];
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            self.socket
                .set_read_timeout(Some(left))
                .map_err(|err| err.to_string())?;
            match self.socket.recv(&mut buf) {
                Ok(n) => {
                    let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                    for line in text.lines() {
                        let line = line.trim_matches(|c: char| c.is_whitespace() || c == '\0');
                        if line.is_empty() {
                            continue;
                        }
                        if !done && last(line) {
                            done = true;
                            end = end.min(Instant::now() + Duration::from_millis(40));
                        }
                        lines.push(line.to_string());
                    }
                }
                Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    break;
                }
                Err(err) if err.kind() == ErrorKind::ConnectionRefused => {
                    return Err(format!("Nothing answers on {} at that port", self.host));
                }
                Err(err) => return Err(format!("Lost the printer at {}: {err}", self.host)),
            }
        }
        if lines.is_empty() {
            return Err(format!("The printer at {} did not answer", self.host));
        }
        Ok(lines)
    }

    /// A command that is answered `ok` or an error.
    fn order(&mut self, command: &str) -> Result<(), String> {
        let lines = self.ask(command, Duration::from_secs(3), ends_with_ok)?;
        if lines.iter().any(|l| l.starts_with("ok")) {
            Ok(())
        } else {
            Err(format!("The printer said: {}", lines.join(" ")))
        }
    }
}

/// `SD printing byte 1234/56789`.
fn bytes_printed(line: &str) -> Option<(u64, u64)> {
    let rest = &line[line.find("byte")? + 4..];
    let (done, all) = rest.trim().split_once('/')?;
    let all: String = all.chars().take_while(char::is_ascii_digit).collect();
    Some((done.trim().parse().ok()?, all.parse().ok()?))
}

/// The plate's height in an `M114` answer: `… Z:12.500 …`.
fn height(line: &str) -> Option<f32> {
    let rest = &line[line.find("Z:")? + 2..];
    let number: String = rest
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit() || matches!(c, '.' | '-'))
        .collect();
    number.parse().ok()
}

/// A file list line: `name.photon 123456`.
fn file_entry(line: &str) -> Option<RemoteFile> {
    let line = line.trim();
    if line.is_empty()
        || line.starts_with("ok")
        || line.starts_with("Begin file list")
        || line.starts_with("End file list")
    {
        return None;
    }
    let (name, size) = match line.rsplit_once(' ') {
        Some((name, size))
            if size.chars().all(|c| c.is_ascii_digit()) && !name.trim().is_empty() =>
        {
            (name.trim().to_string(), size.parse().ok())
        }
        _ => (line.to_string(), None),
    };
    Some(RemoteFile {
        id: name.clone(),
        name,
        size,
    })
}

/// One piece of a file as the board takes it.
fn piece(data: &[u8], offset: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 6);
    out.extend_from_slice(data);
    out.extend_from_slice(&offset.to_le_bytes());
    let check = out.iter().fold(0u8, |x, b| x ^ b);
    out.push(check);
    out.push(0x83);
    out
}

impl Link for ChituUdp {
    fn poll(&mut self) -> Result<Snapshot, String> {
        let lines = self.ask("M27", Duration::from_millis(1500), |l| {
            l.contains("printing") || l.contains("Printing") || ends_with_ok(l)
        })?;
        let mut s = Snapshot::default();
        match lines.iter().find_map(|l| bytes_printed(l)) {
            Some((done, all)) => {
                s.state = if self.paused {
                    State::Paused
                } else {
                    State::Printing
                };
                if all > 0 {
                    let p = (done as f32 / all as f32).clamp(0.0, 1.0);
                    s.progress = Some(p);
                    self.last = Some(p);
                }
                s.file = self.printing.clone();
            }
            None => {
                // The board says nothing of a finish: a print that was
                // nearly done and was not stopped has finished.
                let nearly = self.last.is_some_and(|p| p > 0.97);
                s.state = if nearly && !self.stopped {
                    s.file = self.printing.clone();
                    State::Finished
                } else {
                    State::Idle
                };
                self.paused = false;
                self.last = None;
                self.stopped = false;
            }
        }
        if let Ok(lines) = self.ask("M114", Duration::from_millis(800), |l| l.contains("Z:"))
            && let Some(z) = lines.iter().find_map(|l| height(l))
        {
            s.details
                .push(("Plate height".into(), format!("{z:.2} mm")));
        }
        if let Some(firmware) = &self.firmware {
            s.details.push(("Firmware".into(), firmware.clone()));
        }
        Ok(s)
    }

    fn send(
        &mut self,
        path: &Path,
        name: &str,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<(), String> {
        let (mut file, total) = open_file(path)?;
        if total > u64::from(u32::MAX) {
            return Err("The file is too big for this printer to take over the network".into());
        }
        let opened = self.ask(&format!("M28 {name}"), Duration::from_secs(5), ends_with_ok)?;
        if !opened.iter().any(|l| l.starts_with("ok")) {
            return Err(format!(
                "The printer would not make {name}: {}",
                opened.join(" ")
            ));
        }
        let mut offset = 0u64;
        let mut misses = 0;
        let mut buf = vec![0u8; PIECE];
        let result = loop {
            if offset >= total {
                break Ok(());
            }
            if let Err(err) = file.seek(SeekFrom::Start(offset)) {
                break Err(err.to_string());
            }
            let mut n = 0;
            while n < PIECE {
                match file.read(&mut buf[n..]) {
                    Ok(0) => break,
                    Ok(got) => n += got,
                    Err(err) => return Err(err.to_string()),
                }
            }
            if n == 0 {
                break Err("The file got shorter while it was being sent".into());
            }
            self.drain();
            if let Err(err) = self.socket.send(&piece(&buf[..n], offset as u32)) {
                break Err(format!("Lost the printer: {err}"));
            }
            let answer = self.gather(Duration::from_secs(1), |l| {
                l.starts_with("ok") || l.starts_with("resend") || l.starts_with("Error")
            });
            let lines = answer.unwrap_or_default();
            if lines.iter().any(|l| l.starts_with("ok")) {
                offset += n as u64;
                misses = 0;
                if !progress(offset, total) {
                    break Err("Stopped sending".into());
                }
                continue;
            }
            misses += 1;
            if let Some(at) = lines
                .iter()
                .find_map(|l| l.strip_prefix("resend"))
                .and_then(|v| v.trim().trim_start_matches(':').trim().parse::<u64>().ok())
            {
                offset = at.min(total);
            }
            if misses > 5 {
                break Err("The printer stopped taking the file".into());
            }
        };
        let closed = self.order("M29");
        match result {
            Ok(()) => closed,
            Err(err) => {
                // Leave no half file behind.
                let _ = self.order(&format!("M30 {name}"));
                Err(err)
            }
        }
    }

    fn start(&mut self, file: &str) -> Result<(), String> {
        self.order(&format!("M6030 ':{file}'"))?;
        self.printing = Some(file.to_string());
        self.paused = false;
        self.stopped = false;
        self.last = None;
        Ok(())
    }

    fn pause(&mut self) -> Result<(), String> {
        self.order("M25")?;
        self.paused = true;
        Ok(())
    }

    fn resume(&mut self) -> Result<(), String> {
        self.order("M24")?;
        self.paused = false;
        Ok(())
    }

    fn stop(&mut self) -> Result<(), String> {
        self.order("M33 I5")?;
        self.paused = false;
        self.stopped = true;
        Ok(())
    }

    fn files(&mut self) -> Result<Vec<RemoteFile>, String> {
        let lines = self.ask("M20", Duration::from_secs(4), |l| {
            l.starts_with("End file list")
        })?;
        let mut files: Vec<RemoteFile> = lines.iter().filter_map(|l| file_entry(l)).collect();
        files.sort_by_key(|a| a.name.to_lowercase());
        files.dedup_by(|a, b| a.id == b.id);
        Ok(files)
    }

    fn delete(&mut self, file: &RemoteFile) -> Result<(), String> {
        self.order(&format!("M30 {}", file.id))
    }

    fn jog_z(&mut self, delta_mm: f32) -> Result<(), String> {
        self.order("G91")?;
        let res = self.order(&format!("G0 Z{delta_mm:.2} F200"));
        let _ = self.order("G90");
        res
    }

    fn home_z(&mut self) -> Result<(), String> {
        self.order("G28 Z0")
    }

    fn exposure_test(&mut self, seconds: u32) -> Result<(), String> {
        let secs = seconds.clamp(1, 60);
        self.order("M106 S255")?;
        std::thread::sleep(Duration::from_secs(secs as u64));
        self.order("M106 S0")
    }

    fn vat_clean(&mut self, seconds: u32) -> Result<(), String> {
        let secs = seconds.clamp(3, 120);
        self.order("M106 S255")?;
        std::thread::sleep(Duration::from_secs(secs as u64));
        self.order("M106 S0")
    }

    fn raw_command(&mut self, command: &str) -> Result<String, String> {
        let lines = self.ask(command.trim(), Duration::from_secs(3), ends_with_ok)?;
        Ok(lines.join(
            "
",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_and_height_are_read_from_their_lines() {
        assert_eq!(
            bytes_printed("SD printing byte 1200/48000"),
            Some((1200, 48000))
        );
        assert_eq!(bytes_printed("Not SD printing."), None);
        assert_eq!(
            height("ok C: X:0.000000 Y:0.000000 Z:12.500000 E:0.000000"),
            Some(12.5)
        );
    }

    #[test]
    fn a_piece_carries_its_offset_and_check() {
        let p = piece(&[1, 2, 3], 0x0102_0304);
        assert_eq!(&p[..7], &[1, 2, 3, 4, 3, 2, 1]);
        assert_eq!(p[7], 4 ^ 3 ^ 2 ^ 1);
        assert_eq!(p[8], 0x83);
    }

    #[test]
    fn file_lines_keep_spaces_in_names() {
        let f = file_entry("my part.photon 12345").unwrap();
        assert_eq!((f.name.as_str(), f.size), ("my part.photon", Some(12345)));
        assert!(file_entry("Begin file list").is_none());
        assert!(file_entry("ok L:2").is_none());
    }
}
