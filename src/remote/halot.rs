//! Creality HALOT printers: JSON over a WebSocket on port 18188. Every
//! request carries a token made from the printer's network password
//! (DES with a fixed key, then base64). Amber opens a connection for each
//! request, as Creality's own tools do.

use super::{Link, Printer, Snapshot, State, base64, resolve, unreachable};
use des::Des;
use des::cipher::{Array, BlockCipherEncrypt, KeyInit};
use serde_json::{Value, json};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};
use tungstenite::Message;

const KEY: [u8; 8] = *b"a85e9d68";

/// The token for `password`: DES-ECB with PKCS#7 padding, in base64.
pub(super) fn token(password: &str) -> String {
    let cipher = Des::new(&Array::from(KEY));
    let mut data = password.as_bytes().to_vec();
    let pad = 8 - data.len() % 8;
    data.extend(std::iter::repeat_n(pad as u8, pad));
    for chunk in data.chunks_exact_mut(8) {
        let mut block = [0u8; 8];
        block.copy_from_slice(chunk);
        let mut block = Array::from(block);
        cipher.encrypt_block(&mut block);
        chunk.copy_from_slice(&block);
    }
    base64(&data)
}

pub(super) struct Halot {
    addr: SocketAddr,
    url: String,
    token: String,
    /// How far the print was at the last look.
    last: Option<f32>,
    stopped: bool,
    file: Option<String>,
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

impl Halot {
    pub fn open(printer: &Printer) -> Result<Self, String> {
        let (host, port) = printer.address();
        let addr = resolve(&host, port)?;
        let url = if host.contains(':') {
            format!("ws://[{host}]:{port}/")
        } else {
            format!("ws://{host}:{port}/")
        };
        Ok(Self {
            addr,
            url,
            token: token(&printer.password),
            last: None,
            stopped: false,
            file: None,
        })
    }

    /// Sends `cmd` on a connection of its own and gives back the answer.
    fn ask(&self, cmd: &str) -> Result<Value, String> {
        let stream = TcpStream::connect_timeout(&self.addr, Duration::from_secs(5))
            .map_err(|err| unreachable(self.addr.ip(), &err))?;
        let _ = stream.set_nodelay(true);
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .and_then(|()| stream.set_write_timeout(Some(Duration::from_secs(10))))
            .map_err(|err| err.to_string())?;
        let (mut ws, _) = super::web_socket(&self.url, stream)
            .map_err(|err| format!("The printer did not open its WebSocket: {err}"))?;
        let request = json!({"cmd": cmd, "token": self.token});
        ws.send(Message::text(request.to_string()))
            .map_err(|err| format!("Lost the printer: {err}"))?;
        let end = Instant::now() + Duration::from_secs(10);
        let answer = loop {
            match ws.read() {
                Ok(Message::Text(t)) => {
                    let Ok(v) = serde_json::from_str::<Value>(t.as_str()) else {
                        continue;
                    };
                    if text(&v["printStatus"]) == "TOKEN_ERROR"
                        || text(&v["status"]) == "TOKEN_ERROR"
                    {
                        break Err("The printer turned down the password".to_string());
                    }
                    let about = text(&v["cmd"]);
                    if about.is_empty() || about == cmd {
                        break Ok(v);
                    }
                }
                Ok(Message::Close(_)) => break Err("The printer closed the connection".into()),
                Ok(_) => {}
                Err(tungstenite::Error::Io(err))
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(err) => break Err(format!("Lost the printer: {err}")),
            }
            if Instant::now() >= end {
                break Err("The printer did not answer".into());
            }
        };
        let _ = ws.close(None);
        let _ = ws.flush();
        answer
    }

    fn order(&self, cmd: &str) -> Result<(), String> {
        let answer = self.ask(cmd)?;
        let status = text(&answer["status"]).to_ascii_uppercase();
        if status.contains("ERROR") || status.contains("FAIL") {
            return Err(format!("The printer turned it down ({status})"));
        }
        Ok(())
    }
}

/// A status answer. The printer names its state in words; the words
/// known to mean each state are read, and the layers decide the rest.
pub(super) fn status(v: &Value) -> Snapshot {
    let word = text(&v["printStatus"]);
    let upper = word.to_ascii_uppercase();
    let (at, all) = (
        number(&v["curSliceLayer"]).unwrap_or(0.0).max(0.0) as u32,
        number(&v["sliceLayerCount"]).unwrap_or(0.0).max(0.0) as u32,
    );
    let left = number(&v["printRemainTime"]).unwrap_or(0.0);
    let under_way = all > 0 && at < all && (at > 0 || left > 0.0);
    let state = if upper.contains("PAUS") {
        State::Paused
    } else if upper.contains("STOP") || upper.contains("CANCEL") {
        if under_way {
            State::Stopping
        } else {
            State::Stopped
        }
    } else if upper.contains("COMPLETE") || upper.contains("FINISH") || upper.ends_with("_END") {
        State::Finished
    } else if upper.contains("ERROR") || upper.contains("FAIL") {
        State::Error
    } else if upper.contains("IDLE") || upper.contains("READY") || upper.contains("FREE") {
        State::Idle
    } else if under_way || upper.contains("PRINTING") || upper.contains("EXPOS") {
        State::Printing
    } else {
        State::Idle
    };
    let mut s = Snapshot {
        state,
        ..Snapshot::default()
    };
    let file = text(&v["filename"]);
    if !file.is_empty() {
        s.file = Some(file);
    }
    if all > 0 {
        s.layer = Some((at.min(all), all));
    }
    if left > 0.0 && s.state.active() {
        s.remaining = Some(Duration::from_secs_f64(left));
    }
    if state == State::Error {
        s.problem = Some(format!("The printer reports {word}."));
    }
    for (key, label, unit) in [
        ("layerThickness", "Layer height", " mm"),
        ("printExposure", "Exposure", " s"),
        ("initExposure", "Bottom exposure", " s"),
        ("bottomExposureNum", "Bottom layers", ""),
        ("delayLight", "Light-off delay", " s"),
        ("printHeight", "Lift height", " mm"),
        ("eleSpeed", "Lift speed", " mm/s"),
        ("resin", "Resin", ""),
    ] {
        let value = text(&v[key]);
        if !value.is_empty() && value != "0" {
            s.details.push((label.into(), format!("{value}{unit}")));
        }
    }
    if !word.is_empty() {
        s.details.push(("Printer says".into(), word));
    }
    s
}

impl Link for Halot {
    fn poll(&mut self) -> Result<Snapshot, String> {
        let mut s = status(&self.ask("GET_PRINT_STATUS")?);
        if s.state.active() {
            self.last = s.fraction();
            self.file = s.file.clone().or(self.file.take());
        } else if s.state == State::Idle {
            if self.last.is_some_and(|p| p > 0.97) && !self.stopped {
                s.state = State::Finished;
                s.file = s.file.or(self.file.clone());
            }
            self.last = None;
            self.stopped = false;
        }
        Ok(s)
    }

    /// The printer pauses and resumes with one command, so look first.
    fn pause(&mut self) -> Result<(), String> {
        match self.poll()?.state {
            State::Paused | State::Pausing => Ok(()),
            s if s.active() => self.order("PRINT_PAUSE"),
            _ => Err("The printer is not printing".into()),
        }
    }

    fn resume(&mut self) -> Result<(), String> {
        match self.poll()?.state {
            State::Paused | State::Pausing => self.order("PRINT_PAUSE"),
            s if s.active() => Ok(()),
            _ => Err("The printer is not printing".into()),
        }
    }

    fn stop(&mut self) -> Result<(), String> {
        self.order("PRINT_STOP")?;
        self.stopped = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_token_is_des_of_the_padded_password_in_base64() {
        // One block of padding alone, and a password of one block and a bit.
        let empty = token("");
        assert_eq!(empty.len(), 12);
        assert_eq!(token("12345678").len(), 24);
        // The same password always gives the same token.
        assert_eq!(token("secret"), token("secret"));
        assert_ne!(token("secret"), token("Secret"));
    }

    #[test]
    fn a_print_under_way_is_read_from_its_layers() {
        let s = status(&json!({
            "cmd": "GET_PRINT_STATUS",
            "printStatus": "PRINT_GENERAL",
            "filename": "ring.cxdlp",
            "curSliceLayer": "120",
            "sliceLayerCount": "400",
            "printRemainTime": "3600",
            "layerThickness": "0.05",
        }));
        assert_eq!(s.state, State::Printing);
        assert_eq!(s.layer, Some((120, 400)));
        assert_eq!(s.remaining, Some(Duration::from_secs(3600)));
        assert_eq!(s.file.as_deref(), Some("ring.cxdlp"));
    }

    #[test]
    fn paused_and_idle_printers_say_so() {
        let paused = status(
            &json!({"printStatus": "PRINT_PAUSE", "curSliceLayer": 5, "sliceLayerCount": 9}),
        );
        assert_eq!(paused.state, State::Paused);
        let idle = status(
            &json!({"printStatus": "PRINT_GENERAL", "curSliceLayer": 0, "sliceLayerCount": 0}),
        );
        assert_eq!(idle.state, State::Idle);
    }
}
