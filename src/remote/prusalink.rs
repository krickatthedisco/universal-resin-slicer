//! PrusaLink, on the Prusa SL1 and SL1S: HTTP with a digest login (user
//! `maker` and the password the printer shows), or an API key on older
//! firmware.
//!
//! Firmware with PrusaLink's version 1 API takes files by
//! `PUT /api/v1/files/<storage>/<name>` and reports on `/api/v1/status`;
//! older firmware speaks the OctoPrint-style API (`/api/files/local`,
//! `/api/job`).

use super::http::{Auth, Body, Counting, Form, Http, Reply, escape, open_file};
use super::{Link, Printer, RemoteFile, Snapshot, State};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

pub(super) struct PrusaLink {
    http: Http,
    /// The version 1 API is there.
    v1: bool,
    /// Where files go: `local` or `usb`.
    storage: String,
    about: Vec<(String, String)>,
    /// The job under way, and its file.
    job: Option<(u64, Option<String>)>,
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

/// Turns an unhappy answer into words.
fn check(reply: &Reply) -> Result<(), String> {
    let words = || {
        let t = reply.text();
        let t = t.trim();
        if t.is_empty() || t.starts_with('<') {
            String::new()
        } else {
            format!(": {}", &t[..t.len().min(160)])
        }
    };
    match reply.status {
        200..=299 => Ok(()),
        401 => Err(
            "The printer turned down the login: check the user name and password (or the API key)."
                .into(),
        ),
        403 => Err(format!("The printer does not allow that{}", words())),
        404 => Err(format!("The printer does not know that request{}", words())),
        409 => Err(format!(
            "The printer is busy with that file or printing{}",
            words()
        )),
        s => Err(format!("The printer answered {s}{}", words())),
    }
}

/// A file's path for the version 1 API.
fn v1_path(storage: &str, name: &str) -> String {
    let path: Vec<String> = name
        .split('/')
        .filter(|p| !p.is_empty())
        .map(escape)
        .collect();
    format!("/api/v1/files/{}/{}", escape(storage), path.join("/"))
}

/// Names for telemetry, as the printer gives it.
fn telemetry(key: &str, value: &Value) -> Option<(String, String)> {
    let label = match key {
        "state" | "status_printer" | "status_connect" => return None,
        "temp_uv_led" | "temp_led" => "UV LED",
        "temp_ambient" | "temp_amb" => "Inside",
        "temp_cpu" => "CPU",
        "axis_z" => "Plate height",
        "cover_closed" => "Cover",
        "fan_uv_led" | "speed_fan_uv_led" => "UV LED fan",
        "fan_blower" | "speed_fan_blower" => "Blower fan",
        "fan_rear" | "speed_fan_rear" => "Rear fan",
        "resin_remaining_ml" | "resin_remaining" => "Resin left",
        other => {
            // Anything else the printer reports, readably.
            let mut words = other.replace('_', " ");
            if let Some(first) = words.get(..1) {
                let upper = first.to_ascii_uppercase();
                words.replace_range(..1, &upper);
            }
            return match value {
                Value::Number(n) => Some((words, n.to_string())),
                Value::Bool(b) => Some((words, if *b { "yes" } else { "no" }.into())),
                Value::String(s) if !s.is_empty() && s.len() < 40 => Some((words, s.clone())),
                _ => None,
            };
        }
    };
    let shown = match (key, value) {
        ("cover_closed", Value::Bool(closed)) => {
            if *closed { "closed" } else { "open" }.to_string()
        }
        (k, Value::Number(n)) if k.starts_with("temp") => {
            format!("{:.0} °C", n.as_f64().unwrap_or(0.0))
        }
        ("axis_z", Value::Number(n)) => format!("{:.2} mm", n.as_f64().unwrap_or(0.0)),
        (k, Value::Number(n)) if k.contains("fan") => format!("{} rpm", n),
        (k, Value::Number(n)) if k.contains("resin") => {
            format!("{:.0} ml", n.as_f64().unwrap_or(0.0))
        }
        (_, v) => {
            let t = text(v);
            if t.is_empty() {
                return None;
            }
            t
        }
    };
    Some((label.to_string(), shown))
}

impl PrusaLink {
    pub fn open(printer: &Printer) -> Result<Self, String> {
        let (host, port) = printer.address();
        let auth = if printer.password.is_empty() {
            Auth::None
        } else if printer.user.trim().is_empty() {
            Auth::ApiKey(printer.password.clone())
        } else {
            Auth::Digest {
                user: printer.user.trim().to_string(),
                password: printer.password.clone(),
            }
        };
        let http = Http::new(&host, port, auth);
        let reply = http.get("/api/version")?;
        check(&reply)?;
        let version = reply.json()?;
        if version.get("api").is_none()
            && version.get("server").is_none()
            && version.get("text").is_none()
        {
            return Err("This is not PrusaLink.".into());
        }
        let v1 = version["capabilities"]["upload-by-put"].as_bool() == Some(true);
        let mut about = Vec::new();
        let server = [text(&version["text"]), text(&version["server"])]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if !server.is_empty() {
            about.push(("Server".to_string(), server));
        }
        let hostname = text(&version["hostname"]);
        if !hostname.is_empty() {
            about.push(("Host name".to_string(), hostname));
        }
        let mut link = Self {
            http,
            v1,
            storage: "local".into(),
            about,
            job: None,
        };
        if v1 && let Some(storage) = link.pick_storage() {
            link.storage = storage;
        }
        Ok(link)
    }

    /// The storage to send files to: the printer's own if it has one, else
    /// a stick.
    fn pick_storage(&self) -> Option<String> {
        let reply = self.http.get("/api/v1/storage").ok()?;
        if !reply.ok() {
            return None;
        }
        let v = reply.json().ok()?;
        let list = v["storage_list"].as_array()?;
        let usable: Vec<String> = list
            .iter()
            .filter(|s| {
                s["available"].as_bool() != Some(false) && s["read_only"].as_bool() != Some(true)
            })
            .map(|s| {
                let path = text(&s["path"]);
                let path = path.trim_matches('/');
                if path.is_empty() {
                    text(&s["name"])
                } else {
                    path.to_string()
                }
            })
            .filter(|s| !s.is_empty())
            .collect();
        usable
            .iter()
            .find(|s| s.as_str() == "local")
            .or_else(|| usable.first())
            .cloned()
    }

    fn poll_v1(&mut self) -> Result<Snapshot, String> {
        let reply = self.http.get("/api/v1/status")?;
        check(&reply)?;
        let v = reply.json()?;
        let printer = &v["printer"];
        let word = text(&printer["state"]).to_ascii_uppercase();
        let job = &v["job"];
        let job_id = job["id"].as_u64();
        let mut s = Snapshot {
            state: match word.as_str() {
                "IDLE" | "READY" => State::Idle,
                "BUSY" => State::Busy,
                "PRINTING" => State::Printing,
                "PAUSED" => State::Paused,
                "FINISHED" => State::Finished,
                "STOPPED" => State::Stopped,
                "ERROR" => State::Error,
                "ATTENTION" if job_id.is_some() => State::Paused,
                "ATTENTION" => State::Busy,
                _ => State::Unknown,
            },
            ..Snapshot::default()
        };
        if word == "ATTENTION" {
            s.doing = Some("Waiting for you at the printer".into());
        }
        if let Some(p) = job["progress"].as_f64() {
            s.progress = Some((p as f32 / 100.0).clamp(0.0, 1.0));
        }
        if let Some(t) = job["time_printing"].as_f64().filter(|t| *t > 0.0) {
            s.elapsed = Some(Duration::from_secs_f64(t));
        }
        if let Some(t) = job["time_remaining"].as_f64().filter(|t| *t > 0.0)
            && s.state.active()
        {
            s.remaining = Some(Duration::from_secs_f64(t));
        }
        // The file of a new job.
        match job_id {
            Some(id) => {
                if self.job.as_ref().is_none_or(|(known, _)| *known != id) {
                    let file = self
                        .http
                        .get("/api/v1/job")
                        .ok()
                        .filter(Reply::ok)
                        .and_then(|r| {
                            let j = r.json().ok()?;
                            let f = &j["file"];
                            [text(&f["display_name"]), text(&f["name"])]
                                .into_iter()
                                .find(|n| !n.is_empty())
                        });
                    self.job = Some((id, file));
                }
                s.file = self.job.as_ref().and_then(|(_, f)| f.clone());
            }
            None => {
                if s.state == State::Finished || s.state == State::Stopped {
                    s.file = self.job.as_ref().and_then(|(_, f)| f.clone());
                }
            }
        }
        if let Some(map) = printer.as_object() {
            s.details
                .extend(map.iter().filter_map(|(k, v)| telemetry(k, v)));
        }
        if s.state == State::Error {
            let why = text(&printer["status_printer"]["message"]);
            s.problem = Some(if why.is_empty() {
                "The printer reports an error; see its screen.".into()
            } else {
                why
            });
        }
        Ok(s)
    }

    fn poll_old(&mut self) -> Result<Snapshot, String> {
        let reply = self.http.get("/api/job")?;
        if reply.status == 404 {
            return Ok(Snapshot {
                doing: Some("This firmware only takes files; update it to see prints".into()),
                ..Snapshot::default()
            });
        }
        check(&reply)?;
        let v = reply.json()?;
        let word = text(&v["state"]).to_ascii_lowercase();
        let mut s = Snapshot {
            state: if word.contains("pausing") {
                State::Pausing
            } else if word.contains("paused") {
                State::Paused
            } else if word.contains("cancel") {
                State::Stopping
            } else if word.contains("printing") {
                State::Printing
            } else if word.contains("error") {
                State::Error
            } else if word.contains("finish") {
                State::Finished
            } else if word.contains("operational")
                || word.contains("ready")
                || word.contains("idle")
            {
                State::Idle
            } else {
                State::Busy
            },
            ..Snapshot::default()
        };
        let file = &v["job"]["file"];
        let name = [text(&file["display"]), text(&file["name"])]
            .into_iter()
            .find(|n| !n.is_empty());
        s.file = name;
        let progress = &v["progress"];
        if let Some(c) = progress["completion"].as_f64() {
            let c = if c > 1.0 { c / 100.0 } else { c };
            s.progress = Some((c as f32).clamp(0.0, 1.0));
        }
        if let Some(t) = progress["printTime"].as_f64().filter(|t| *t > 0.0) {
            s.elapsed = Some(Duration::from_secs_f64(t));
        }
        if let Some(t) = progress["printTimeLeft"].as_f64().filter(|t| *t > 0.0)
            && s.state.active()
        {
            s.remaining = Some(Duration::from_secs_f64(t));
        }
        if s.state == State::Busy {
            s.doing = Some(text(&v["state"]));
        }
        Ok(s)
    }

    fn job_id(&mut self) -> Result<u64, String> {
        if let Some((id, _)) = &self.job {
            return Ok(*id);
        }
        let reply = self.http.get("/api/v1/status")?;
        check(&reply)?;
        reply.json()?["job"]["id"]
            .as_u64()
            .ok_or_else(|| "The printer is not printing.".to_string())
    }

    fn job_order(&mut self, action: &str) -> Result<(), String> {
        if self.v1 {
            let id = self.job_id()?;
            let reply = if action == "stop" {
                self.http.delete(&format!("/api/v1/job/{id}"))?
            } else {
                self.http.request(
                    "PUT",
                    &format!("/api/v1/job/{id}/{action}"),
                    &[],
                    Body::Empty,
                )?
            };
            if reply.status == 404 {
                // That job is over; the next look finds the new one.
                self.job = None;
            }
            check(&reply)
        } else {
            let body = match action {
                "pause" => json!({"command": "pause", "action": "pause"}),
                "resume" => json!({"command": "pause", "action": "resume"}),
                _ => json!({"command": "cancel"}),
            };
            check(&self.http.post_json("/api/job", &body)?)
        }
    }
}

impl Link for PrusaLink {
    fn poll(&mut self) -> Result<Snapshot, String> {
        let mut s = if self.v1 {
            self.poll_v1()?
        } else {
            self.poll_old()?
        };
        s.details.extend(self.about.iter().cloned());
        Ok(s)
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
        let reply = if self.v1 {
            self.http.request(
                "PUT",
                &v1_path(&self.storage, name),
                &[("Overwrite", "?1"), ("Print-After-Upload", "?0")],
                Body::Stream(&mut counting, total, "application/octet-stream"),
            )
        } else {
            let form = Form::new(&[("print", "false")], "file", name);
            let kind = form.content_type();
            let (mut reader, length) = form.stream(&mut counting, total);
            self.http.request(
                "POST",
                "/api/files/local",
                &[],
                Body::Stream(&mut reader, length, &kind),
            )
        };
        match reply {
            Ok(reply) => check(&reply),
            Err(err) if err.contains("stopped") => Err("Stopped sending.".into()),
            Err(err) => Err(err),
        }
    }

    fn start(&mut self, file: &str) -> Result<(), String> {
        let reply = if self.v1 {
            self.http
                .request("POST", &v1_path(&self.storage, file), &[], Body::Empty)?
        } else {
            self.http.post_json(
                &format!("/api/files/local/{}", escape(file)),
                &json!({"command": "select", "print": true}),
            )?
        };
        self.job = None;
        check(&reply)
    }

    fn pause(&mut self) -> Result<(), String> {
        self.job_order("pause")
    }

    fn resume(&mut self) -> Result<(), String> {
        self.job_order("resume")
    }

    fn stop(&mut self) -> Result<(), String> {
        self.job_order("stop")
    }

    fn files(&mut self) -> Result<Vec<RemoteFile>, String> {
        let mut files = Vec::new();
        if self.v1 {
            let mut reply = self
                .http
                .get(&format!("/api/v1/files/{}", escape(&self.storage)))?;
            if reply.status == 404 {
                reply = self
                    .http
                    .get(&format!("/api/v1/files/{}/", escape(&self.storage)))?;
            }
            check(&reply)?;
            let v = reply.json()?;
            for f in v["children"].as_array().into_iter().flatten() {
                let kind = text(&f["type"]).to_ascii_uppercase();
                if kind == "FOLDER" {
                    continue;
                }
                let id = text(&f["name"]);
                if id.is_empty() {
                    continue;
                }
                let shown = text(&f["display_name"]);
                files.push(RemoteFile {
                    name: if shown.is_empty() { id.clone() } else { shown },
                    id,
                    size: f["size"].as_u64(),
                });
            }
        } else {
            let reply = self.http.get("/api/files/local")?;
            check(&reply)?;
            let v = reply.json()?;
            for f in v["files"].as_array().into_iter().flatten() {
                if text(&f["type"]) == "folder" {
                    continue;
                }
                let id = [text(&f["path"]), text(&f["name"])]
                    .into_iter()
                    .find(|n| !n.is_empty());
                let Some(id) = id else { continue };
                let shown = [text(&f["display"]), text(&f["name"])]
                    .into_iter()
                    .find(|n| !n.is_empty())
                    .unwrap_or_else(|| id.clone());
                files.push(RemoteFile {
                    name: shown,
                    id,
                    size: f["size"].as_u64(),
                });
            }
        }
        files.sort_by_key(|a| a.name.to_lowercase());
        Ok(files)
    }

    fn delete(&mut self, file: &RemoteFile) -> Result<(), String> {
        let path = if self.v1 {
            v1_path(&self.storage, &file.id)
        } else {
            format!("/api/files/local/{}", escape(&file.id))
        };
        check(&self.http.delete(&path)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_escaped_piece_by_piece() {
        assert_eq!(
            v1_path("local", "my part.sl1s"),
            "/api/v1/files/local/my%20part.sl1s"
        );
        assert_eq!(v1_path("usb", "a/b c.sl1"), "/api/v1/files/usb/a/b%20c.sl1");
    }

    #[test]
    fn telemetry_reads_as_words() {
        assert_eq!(
            telemetry("temp_uv_led", &json!(41.6)),
            Some(("UV LED".to_string(), "42 °C".to_string()))
        );
        assert_eq!(
            telemetry("cover_closed", &json!(true)),
            Some(("Cover".to_string(), "closed".to_string()))
        );
        assert_eq!(telemetry("state", &json!("PRINTING")), None);
        assert_eq!(
            telemetry("speed_print", &json!(100)),
            Some(("Speed print".to_string(), "100".to_string()))
        );
    }
}
