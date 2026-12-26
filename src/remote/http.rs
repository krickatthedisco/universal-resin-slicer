//! Plain HTTP to a printer on the local network: logins, JSON, and file
//! uploads that report how far they have got.

use super::{md5_hex, random_hex};
use std::io::Read;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

/// How the printer wants to be logged in to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Auth {
    None,
    /// HTTP digest, as PrusaLink asks.
    Digest {
        user: String,
        password: String,
    },
    /// `X-Api-Key`, as OctoPrint-style APIs take.
    ApiKey(String),
    /// `Authorization: Bearer`, as NanoDLP takes.
    Bearer(String),
}

/// A reply, whatever its status.
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn json(&self) -> Result<serde_json::Value, String> {
        serde_json::from_slice(&self.body).map_err(|err| {
            format!(
                "The printer's answer is not JSON ({err}): {}",
                String::from_utf8_lossy(&self.body[..self.body.len().min(160)])
            )
        })
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// What goes in a request.
pub enum Body<'a> {
    Empty,
    Bytes(&'a [u8], &'a str),
    /// A stream of known length and type.
    Stream(&'a mut dyn Read, u64, &'a str),
}

/// The digest challenge last given, and how many times it was answered.
#[derive(Clone, Debug, Default)]
struct Challenge {
    realm: String,
    nonce: String,
    qop: Option<String>,
    opaque: Option<String>,
    algorithm: Option<String>,
    count: u32,
}

pub struct Http {
    agent: ureq::Agent,
    base: String,
    auth: Auth,
    challenge: Mutex<Option<Challenge>>,
}

impl Http {
    pub fn new(host: &str, port: u16, auth: Auth) -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(5)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .timeout_recv_body(Some(Duration::from_secs(60)))
            .user_agent("Amber resin slicer")
            .build()
            .into();
        let base = if host.contains(':') && !host.starts_with('[') {
            format!("http://[{host}]:{port}")
        } else {
            format!("http://{host}:{port}")
        };
        Self {
            agent,
            base,
            auth,
            challenge: Mutex::new(None),
        }
    }

    pub fn get(&self, path: &str) -> Result<Reply, String> {
        self.request("GET", path, &[], Body::Empty)
    }

    pub fn delete(&self, path: &str) -> Result<Reply, String> {
        self.request("DELETE", path, &[], Body::Empty)
    }

    pub fn post_json(&self, path: &str, value: &serde_json::Value) -> Result<Reply, String> {
        let text = value.to_string();
        self.request(
            "POST",
            path,
            &[],
            Body::Bytes(text.as_bytes(), "application/json"),
        )
    }

    /// Sends a request, logging in when the printer asks.
    pub fn request(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        mut body: Body,
    ) -> Result<Reply, String> {
        let streaming = matches!(body, Body::Stream(..));
        if streaming && matches!(self.auth, Auth::Digest { .. }) {
            // Log in afresh with a small request first, so a big upload is
            // sent once and not turned down for a stale login.
            let _ = self.request("GET", "/api/version", &[], Body::Empty);
        }
        let authorization = self.authorization(method, path);
        let reply = self.send(method, path, headers, &mut body, authorization)?;
        if reply.status != 401 || streaming {
            return Ok(reply);
        }
        let Auth::Digest { .. } = &self.auth else {
            return Ok(reply);
        };
        let Some(challenge) = reply.header("www-authenticate").and_then(parse_challenge) else {
            return Ok(reply);
        };
        if !answers(challenge.algorithm.as_deref()) {
            return Err(format!(
                "The printer wants a {} login, which Amber does not know",
                challenge.algorithm.unwrap_or_default()
            ));
        }
        if let Ok(mut c) = self.challenge.lock() {
            *c = Some(challenge);
        }
        let authorization = self.answer(method, path);
        self.send(method, path, headers, &mut body, authorization)
    }

    fn authorization(&self, method: &str, path: &str) -> Option<(String, String)> {
        match &self.auth {
            Auth::None => None,
            Auth::ApiKey(key) => Some(("X-Api-Key".into(), key.clone())),
            Auth::Bearer(token) => Some(("Authorization".into(), format!("Bearer {token}"))),
            Auth::Digest { .. } => self.answer(method, path),
        }
    }

    /// The digest answer to the last challenge, for this request.
    fn answer(&self, method: &str, uri: &str) -> Option<(String, String)> {
        let Auth::Digest { user, password } = &self.auth else {
            return None;
        };
        let mut lock = self.challenge.lock().ok()?;
        let c = lock.as_mut()?;
        c.count += 1;
        let ha1 = md5_hex(format!("{user}:{}:{password}", c.realm).as_bytes());
        let ha2 = md5_hex(format!("{method}:{uri}").as_bytes());
        let cnonce = random_hex(8);
        let nc = format!("{:08x}", c.count);
        let qop = c
            .qop
            .as_deref()
            .and_then(|q| q.split(',').map(str::trim).find(|q| *q == "auth"));
        let response = match qop {
            Some(q) => md5_hex(format!("{ha1}:{}:{nc}:{cnonce}:{q}:{ha2}", c.nonce).as_bytes()),
            None => md5_hex(format!("{ha1}:{}:{ha2}", c.nonce).as_bytes()),
        };
        let shown = super::quoted(user);
        let mut value = format!(
            "Digest username=\"{shown}\", realm=\"{}\", nonce=\"{}\", uri=\"{uri}\", response=\"{response}\"",
            super::quoted(&c.realm),
            super::quoted(&c.nonce)
        );
        if let Some(algorithm) = &c.algorithm {
            value.push_str(&format!(", algorithm={algorithm}"));
        }
        if let Some(q) = qop {
            value.push_str(&format!(", qop={q}, nc={nc}, cnonce=\"{cnonce}\""));
        }
        if let Some(opaque) = &c.opaque {
            value.push_str(&format!(", opaque=\"{}\"", super::quoted(opaque)));
        }
        Some(("Authorization".into(), value))
    }

    fn send(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &mut Body,
        authorization: Option<(String, String)>,
    ) -> Result<Reply, String> {
        let url = format!("{}{path}", self.base);
        let mut builder = ureq::http::Request::builder().method(method).uri(&url);
        for (k, v) in headers {
            builder = builder.header(*k, *v);
        }
        if let Some((k, v)) = authorization {
            builder = builder.header(k, v);
        }
        let result = match body {
            Body::Empty => {
                let request = if method == "GET" || method == "DELETE" || method == "HEAD" {
                    builder.body(())
                } else {
                    // Some boards want to see an empty body said out loud.
                    builder.header("content-length", "0").body(())
                }
                .map_err(|err| err.to_string())?;
                self.agent.run(request)
            }
            Body::Bytes(bytes, kind) => {
                let request = builder
                    .header("content-type", *kind)
                    .body(*bytes)
                    .map_err(|err| err.to_string())?;
                self.agent.run(request)
            }
            Body::Stream(reader, length, kind) => {
                let request = builder
                    .header("content-type", *kind)
                    .header("content-length", length.to_string())
                    .body(ureq::SendBody::from_reader(*reader))
                    .map_err(|err| err.to_string())?;
                self.agent.run(request)
            }
        };
        let mut response = result.map_err(|err| describe(&url, err))?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .map(|(k, v)| {
                (
                    k.as_str().to_string(),
                    String::from_utf8_lossy(v.as_bytes()).into_owned(),
                )
            })
            .collect();
        let body = response
            .body_mut()
            .with_config()
            .limit(64 << 20)
            .read_to_vec()
            .map_err(|err| describe(&url, err))?;
        Ok(Reply {
            status,
            headers,
            body,
        })
    }
}

fn describe(url: &str, err: ureq::Error) -> String {
    match err {
        ureq::Error::Io(io) => super::unreachable(url, &io),
        ureq::Error::Timeout(_) => {
            format!("Cannot reach {url}: no answer")
        }
        ureq::Error::HostNotFound => format!("Cannot find the printer at {url}."),
        ureq::Error::ConnectionFailed => format!("Cannot reach the printer at {url}."),
        other => format!("{url}: {other}"),
    }
}

/// True for the digest Amber works out. An answer in it to a printer that
/// asks for another would only look like a wrong password.
pub(super) fn answers(algorithm: Option<&str>) -> bool {
    algorithm.is_none_or(|a| a.eq_ignore_ascii_case("MD5"))
}

/// Reads `Digest realm="…", nonce="…", qop="auth", …`.
fn parse_challenge(header: &str) -> Option<Challenge> {
    let rest = header
        .trim()
        .strip_prefix("Digest")
        .or_else(|| header.trim().strip_prefix("digest"))?;
    let mut c = Challenge::default();
    for (key, value) in params(rest) {
        match key.to_ascii_lowercase().as_str() {
            "realm" => c.realm = value,
            "nonce" => c.nonce = value,
            "qop" => c.qop = Some(value),
            "opaque" => c.opaque = Some(value),
            "algorithm" => c.algorithm = Some(value),
            _ => {}
        }
    }
    (!c.nonce.is_empty()).then_some(c)
}

/// `key="value", key=value` pairs, with commas inside quotes kept.
pub(super) fn params(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    loop {
        while chars.peek().is_some_and(|c| *c == ',' || c.is_whitespace()) {
            chars.next();
        }
        let key: String = chars.by_ref().take_while(|c| *c != '=').collect();
        if key.trim().is_empty() {
            break;
        }
        let mut value = String::new();
        if chars.peek() == Some(&'"') {
            chars.next();
            let mut escaped = false;
            for c in chars.by_ref() {
                if escaped {
                    value.push(c);
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    break;
                } else {
                    value.push(c);
                }
            }
        } else {
            while let Some(&c) = chars.peek() {
                if c == ',' {
                    break;
                }
                value.push(c);
                chars.next();
            }
        }
        out.push((key.trim().to_string(), value.trim().to_string()));
    }
    out
}

/// A multipart form: fields, then one file streamed from disk, built so
/// its length is known before it is sent.
pub struct Form {
    boundary: String,
    head: Vec<u8>,
    tail: Vec<u8>,
}

impl Form {
    pub fn new(fields: &[(&str, &str)], file_field: &str, file_name: &str) -> Self {
        let boundary = format!("----AmberBoundary{}", random_hex(12));
        let mut head = Vec::new();
        for (name, value) in fields {
            head.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
                )
                .as_bytes(),
            );
        }
        head.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{file_field}\"; filename=\"{file_name}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        let tail = format!("\r\n--{boundary}--\r\n").into_bytes();
        Self {
            boundary,
            head,
            tail,
        }
    }

    pub fn content_type(&self) -> String {
        format!("multipart/form-data; boundary={}", self.boundary)
    }

    /// The whole form around `data`, in memory.
    pub fn around(&self, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.head.len() + data.len() + self.tail.len());
        out.extend_from_slice(&self.head);
        out.extend_from_slice(data);
        out.extend_from_slice(&self.tail);
        out
    }

    /// The form around `file`, read as it is sent, and its length.
    pub fn stream<'a>(&'a self, file: &'a mut dyn Read, file_len: u64) -> (impl Read + 'a, u64) {
        let reader = std::io::Cursor::new(&self.head[..])
            .chain(file)
            .chain(std::io::Cursor::new(&self.tail[..]));
        (
            reader,
            self.head.len() as u64 + file_len + self.tail.len() as u64,
        )
    }
}

/// Reads a file, telling `progress` how far it has got; stops with an
/// error when `progress` says so.
pub struct Counting<'a, R: Read> {
    pub inner: R,
    pub done: u64,
    pub total: u64,
    pub progress: &'a mut dyn FnMut(u64, u64) -> bool,
}

impl<R: Read> Read for Counting<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.done += n as u64;
        if !(self.progress)(self.done, self.total) {
            return Err(std::io::Error::other("stopped"));
        }
        Ok(n)
    }
}

/// Opens `path` for sending, with its length.
pub fn open_file(path: &Path) -> Result<(std::fs::File, u64), String> {
    let file = std::fs::File::open(path)
        .map_err(|err| format!("Cannot read {}: {err}", path.display()))?;
    let len = file.metadata().map_err(|err| err.to_string())?.len();
    Ok((file, len))
}

/// Percent-encodes a path segment.
pub fn escape(segment: &str) -> String {
    let mut out = String::new();
    for b in segment.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_challenges_are_read_with_their_quotes() {
        let c = parse_challenge(
            r#"Digest realm="Printer API", nonce="a1b2,c3", qop="auth,auth-int", opaque="xyz", algorithm=MD5"#,
        )
        .unwrap();
        assert_eq!(c.realm, "Printer API");
        assert_eq!(c.nonce, "a1b2,c3");
        assert_eq!(c.qop.as_deref(), Some("auth,auth-int"));
        assert_eq!(c.opaque.as_deref(), Some("xyz"));
        assert_eq!(c.algorithm.as_deref(), Some("MD5"));
    }

    #[test]
    fn a_login_name_with_quotes_in_it_goes_back_as_it_came() {
        let http = Http::new(
            "localhost",
            80,
            Auth::Digest {
                user: "me".into(),
                password: "pw".into(),
            },
        );
        let asked = r#"Digest realm="Jo's \"big\" printer", nonce="a\\b", opaque="x\"y""#;
        *http.challenge.lock().unwrap() = parse_challenge(asked);
        let (_, value) = http.answer("GET", "/").unwrap();
        let back = parse_challenge(&value).unwrap();
        assert_eq!(back.realm, "Jo's \"big\" printer");
        assert_eq!(back.nonce, "a\\b");
        assert_eq!(back.opaque.as_deref(), Some("x\"y"));
        assert!(answers(None) && answers(Some("md5")) && !answers(Some("SHA-256")));
    }

    #[test]
    fn digest_answers_match_the_worked_example_of_rfc_2617() {
        let http = Http::new(
            "localhost",
            80,
            Auth::Digest {
                user: "Mufasa".into(),
                password: "Circle Of Life".into(),
            },
        );
        *http.challenge.lock().unwrap() = Some(Challenge {
            realm: "testrealm@host.com".into(),
            nonce: "dcd98b7102dd2f0e8b11d0f600bfb0c093".into(),
            qop: Some("auth,auth-int".into()),
            opaque: Some("5ccc069c403ebaf9f0171e9517f40e41".into()),
            algorithm: None,
            count: 0,
        });
        let (_, value) = http.answer("GET", "/dir/index.html").unwrap();
        // The cnonce is random, so check the answer against it.
        let cnonce = value
            .split("cnonce=\"")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap();
        let ha1 = md5_hex(b"Mufasa:testrealm@host.com:Circle Of Life");
        assert_eq!(ha1, "939e7578ed9e3c518a452acee763bce9");
        let ha2 = md5_hex(b"GET:/dir/index.html");
        let expect = md5_hex(
            format!("{ha1}:dcd98b7102dd2f0e8b11d0f600bfb0c093:00000001:{cnonce}:auth:{ha2}")
                .as_bytes(),
        );
        assert!(value.contains(&format!("response=\"{expect}\"")), "{value}");
        assert!(value.contains("qop=auth, nc=00000001"), "{value}");
        assert!(value.contains("opaque=\"5ccc069c403ebaf9f0171e9517f40e41\""));
    }

    #[test]
    fn a_form_is_as_long_as_it_says() {
        let form = Form::new(&[("Check", "1"), ("Offset", "0")], "File", "a.goo");
        let data = b"layer data".to_vec();
        let whole = form.around(&data);
        let mut reader: &[u8] = &data;
        let (mut stream, len) = form.stream(&mut reader, data.len() as u64);
        let mut streamed = Vec::new();
        stream.read_to_end(&mut streamed).unwrap();
        assert_eq!(streamed, whole);
        assert_eq!(len, whole.len() as u64);
        let text = String::from_utf8_lossy(&whole);
        assert!(text.contains("name=\"Check\"\r\n\r\n1\r\n"));
        assert!(text.contains("filename=\"a.goo\""));
        assert!(text.ends_with(&format!("--{}--\r\n", form.boundary)));
    }
}
