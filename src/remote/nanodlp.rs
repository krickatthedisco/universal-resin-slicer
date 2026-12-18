//! NanoDLP, the printer host many DIY and some factory printers run on a
//! Raspberry Pi: HTTP, with an API token where one is set. Files become
//! plates, which are printed by their number.

use super::http::{Auth, Body, Counting, Form, Http, Reply, open_file};
use super::{Link, Printer, RemoteFile, Snapshot, State, now_ms};
use serde_json::Value;
use std::path::Path;
use std::time::Duration;

pub(super) struct NanoDlp {
    http: Http,
    /// Plates sent from here: name and plate number.
    sent: Vec<(String, String)>,
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

fn truth(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().unwrap_or(0.0) != 0.0,
        Value::String(s) => matches!(s.trim(), "true" | "1" | "yes"),
        _ => false,
    }
}

/// The first of `keys` the object has.
fn field<'a>(v: &'a Value, keys: &[&str]) -> &'a Value {
    keys.iter()
        .map(|k| &v[*k])
        .find(|f| !f.is_null())
        .unwrap_or(&Value::Null)
}

fn check(reply: &Reply) -> Result<(), String> {
    match reply.status {
        200..=399 => Ok(()),
        401 | 403 => Err("NanoDLP turned the request down · check the API token".into()),
        404 => Err("NanoDLP does not know that request".into()),
        s => Err(format!("NanoDLP answered {s}.")),
    }
}

/// A plate's name without the file's extension, as NanoDLP shows it.
fn plate_name(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

/// The `/status` answer.
pub(super) fn status(v: &Value, now_s: f64) -> Snapshot {
    let printing = truth(field(v, &["Printing", "printing"]));
    let paused = truth(field(v, &["Paused", "paused"]));
    let mut s = Snapshot {
        state: match (printing, paused) {
            (true, true) => State::Paused,
            (true, false) => State::Printing,
            _ => State::Idle,
        },
        ..Snapshot::default()
    };
    let at = number(field(v, &["LayerID", "layerID", "Layer"]))
        .unwrap_or(0.0)
        .max(0.0);
    let all = number(field(v, &["LayersCount", "layersCount", "TotalLayers"]))
        .unwrap_or(0.0)
        .max(0.0);
    if all > 0.0 && printing {
        s.layer = Some(((at as u32).min(all as u32), all as u32));
    }
    let path = text(field(v, &["Path", "path", "PlateName"]));
    if !path.is_empty() && printing {
        s.file = Some(path);
    }
    let start = number(field(v, &["Start", "start"])).unwrap_or(0.0);
    if printing && start > 1.0e9 && now_s > start {
        let gone = now_s - start;
        s.elapsed = Some(Duration::from_secs_f64(gone));
        if at >= 1.0 && all > at {
            s.remaining = Some(Duration::from_secs_f64(gone / at * (all - at)));
        }
    }
    let version = text(field(v, &["Version", "version"]));
    if !version.is_empty() {
        s.details.push(("NanoDLP".into(), version));
    }
    if let Some(t) = number(field(v, &["temp", "Temp"])).filter(|t| *t > 0.0) {
        s.details.push(("Board".into(), format!("{t:.0} °C")));
    }
    s
}

/// Plates as `/plates/list/json` lists them.
pub(super) fn plates(v: &Value) -> Vec<RemoteFile> {
    let list = v
        .as_array()
        .or_else(|| v["plates"].as_array())
        .or_else(|| v["Plates"].as_array());
    let mut files: Vec<RemoteFile> = list
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let id = text(field(p, &["PlateID", "plateID", "ID", "id"]));
            if id.is_empty() {
                return None;
            }
            let name = text(field(p, &["Path", "path", "Name", "name"]));
            Some(RemoteFile {
                name: if name.is_empty() {
                    format!("Plate {id}")
                } else {
                    name
                },
                id,
                size: None,
            })
        })
        .collect();
    files.sort_by_key(|a| a.name.to_lowercase());
    files
}

impl NanoDlp {
    pub fn open(printer: &Printer) -> Result<Self, String> {
        let (host, port) = printer.address();
        let auth = if printer.password.trim().is_empty() {
            Auth::None
        } else {
            Auth::Bearer(printer.password.trim().to_string())
        };
        Ok(Self {
            http: Http::new(&host, port, auth),
            sent: Vec::new(),
        })
    }

    fn plates(&self) -> Result<Vec<RemoteFile>, String> {
        let reply = self.http.get("/plates/list/json")?;
        check(&reply)?;
        Ok(plates(&reply.json()?))
    }

    /// The plate number for a file name, the newest when there are more.
    fn find(&self, name: &str) -> Result<Option<String>, String> {
        let wanted = plate_name(name);
        Ok(self
            .plates()?
            .into_iter()
            .filter(|p| p.name == name || p.name == wanted)
            .max_by_key(|p| p.id.parse::<u64>().unwrap_or(0))
            .map(|p| p.id))
    }

    fn get(&self, path: &str) -> Result<(), String> {
        check(&self.http.get(path)?)
    }
}

impl Link for NanoDlp {
    fn poll(&mut self) -> Result<Snapshot, String> {
        let reply = self.http.get("/status")?;
        check(&reply)?;
        let v = reply.json()?;
        if !v.is_object() {
            return Err("This is not NanoDLP.".into());
        }
        Ok(status(&v, now_ms() as f64 / 1000.0))
    }

    fn send(
        &mut self,
        path: &Path,
        name: &str,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<(), String> {
        let (file, total) = open_file(path)?;
        let mut counting = Counting {
            inner: file,
            done: 0,
            total,
            progress,
        };
        let form = Form::new(&[("name", plate_name(name))], "file", name);
        let kind = form.content_type();
        let (mut reader, length) = form.stream(&mut counting, total);
        let reply = self
            .http
            .request(
                "POST",
                "/plate/add",
                &[],
                Body::Stream(&mut reader, length, &kind),
            )
            .map_err(|err| {
                if err.contains("stopped") {
                    "Stopped sending".to_string()
                } else {
                    err
                }
            })?;
        check(&reply)?;
        // The answer may name the new plate; if not, find it.
        let id = reply
            .json()
            .ok()
            .map(|v| text(field(&v, &["PlateID", "plateID", "id", "ID"])))
            .filter(|id| !id.is_empty());
        let id = match id {
            Some(id) => Some(id),
            None => self.find(name)?,
        };
        if let Some(id) = id {
            self.sent.retain(|(n, _)| n != name);
            self.sent.push((name.to_string(), id));
        }
        Ok(())
    }

    fn sent_as(&self, name: &str) -> String {
        self.sent
            .iter()
            .rev()
            .find(|(n, _)| n == name)
            .map(|(_, id)| id.clone())
            .unwrap_or_else(|| name.to_string())
    }

    fn start(&mut self, file: &str) -> Result<(), String> {
        let id = if file.chars().all(|c| c.is_ascii_digit()) && !file.is_empty() {
            file.to_string()
        } else {
            self.find(file)?
                .ok_or_else(|| format!("NanoDLP has no plate called {file}."))?
        };
        self.get(&format!("/printer/start/{id}"))
    }

    fn pause(&mut self) -> Result<(), String> {
        self.get("/printer/pause")
    }

    fn resume(&mut self) -> Result<(), String> {
        let reply = self.http.get("/printer/unpause")?;
        if reply.status == 404 {
            return self.get("/printer/resume");
        }
        check(&reply)
    }

    fn stop(&mut self) -> Result<(), String> {
        self.get("/printer/stop")
    }

    fn files(&mut self) -> Result<Vec<RemoteFile>, String> {
        self.plates()
    }

    fn delete(&mut self, file: &RemoteFile) -> Result<(), String> {
        self.get(&format!("/plate/delete/{}", file.id))
    }

    fn jog_z(&mut self, delta_mm: f32) -> Result<(), String> {
        let dir = if delta_mm >= 0.0 { "up" } else { "down" };
        let dist = delta_mm.abs();
        self.get(&format!("/z-axis/move/{dir}/mm/{dist:.2}"))
    }

    fn home_z(&mut self) -> Result<(), String> {
        self.get("/z-axis/bottom")
    }

    fn exposure_test(&mut self, seconds: u32) -> Result<(), String> {
        let secs = seconds.clamp(1, 60);
        self.get("/projector/display/white")?;
        std::thread::sleep(Duration::from_secs(secs as u64));
        self.get("/projector/blank")
    }

    fn vat_clean(&mut self, seconds: u32) -> Result<(), String> {
        let secs = seconds.clamp(3, 120);
        self.get("/projector/display/white")?;
        std::thread::sleep(Duration::from_secs(secs as u64));
        self.get("/projector/blank")
    }

    fn raw_command(&mut self, command: &str) -> Result<String, String> {
        let body = format!("gcode={}", super::http::escape(command.trim()));
        let reply = self.http.request(
            "POST",
            "/term-io",
            &[],
            Body::Bytes(body.as_bytes(), "application/x-www-form-urlencoded"),
        )?;
        check(&reply)?;
        let out = reply.text();
        Ok(if out.trim().is_empty() {
            "ok".into()
        } else {
            out.trim().to_string()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn status_reads_layers_and_time_left() {
        let s = status(
            &json!({"Printing": true, "Paused": false, "LayerID": 50, "LayersCount": 200,
                    "Path": "ring", "Start": 1_700_000_000, "Version": "2.5"}),
            1_700_000_100.0,
        );
        assert_eq!(s.state, State::Printing);
        assert_eq!(s.layer, Some((50, 200)));
        assert_eq!(s.elapsed, Some(Duration::from_secs(100)));
        assert_eq!(s.remaining, Some(Duration::from_secs(300)));
        assert_eq!(s.file.as_deref(), Some("ring"));
    }

    #[test]
    fn plates_are_listed_by_name_with_their_numbers() {
        let files = plates(&json!([{"PlateID": 7, "Path": "b"}, {"PlateID": 3, "Path": "a"}]));
        assert_eq!(files[0].name, "a");
        assert_eq!(files[0].id, "3");
        assert_eq!(plate_name("ring.nanodlp"), "ring");
    }
}
