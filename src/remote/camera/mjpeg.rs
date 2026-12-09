//! Cameras over plain HTTP: a Motion JPEG stream (`multipart/x-mixed-replace`,
//! as mjpg-streamer, ustreamer, ESP32 cameras and go2rtc send it), or an
//! address that gives one picture each time, asked again every second.

use super::{Login, Target, Timing, Trouble, Unit};
use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The most a single picture may take.
const LARGEST: usize = 32 << 20;

/// A connection read a line or a block at a time, that gives up when told to
/// quit or when the camera goes quiet.
struct Wire<'a> {
    stream: TcpStream,
    buf: Vec<u8>,
    quit: &'a AtomicBool,
    stall: Duration,
}

impl Wire<'_> {
    /// Reads more; an empty error means "told to quit".
    fn more(&mut self) -> Result<(), String> {
        let since = Instant::now();
        let mut chunk = [0u8; 32 << 10];
        loop {
            if self.quit.load(Ordering::Relaxed) {
                return Err(String::new());
            }
            match self.stream.read(&mut chunk) {
                Ok(0) => return Err("The camera closed the connection.".into()),
                Ok(n) => {
                    self.buf.extend_from_slice(&chunk[..n]);
                    return Ok(());
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) =>
                {
                    if since.elapsed() > self.stall {
                        return Err("The camera stopped sending pictures.".into());
                    }
                }
                Err(err) => return Err(format!("Lost the camera: {err}")),
            }
        }
    }

    fn line(&mut self) -> Result<String, String> {
        loop {
            if let Some(i) = self.buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=i).collect();
                return Ok(String::from_utf8_lossy(&line)
                    .trim_end_matches(['\r', '\n'])
                    .to_string());
            }
            if self.buf.len() > 16 << 10 {
                return Err("The camera sent something Amber cannot follow.".into());
            }
            self.more()?;
        }
    }

    fn block(&mut self, len: usize) -> Result<Vec<u8>, String> {
        while self.buf.len() < len {
            self.more()?;
        }
        Ok(self.buf.drain(..len).collect())
    }

    /// Everything before `marker`, which is left to read.
    fn until(&mut self, marker: &[u8]) -> Result<Vec<u8>, String> {
        let mut from = 0;
        loop {
            if let Some(i) = self.buf[from..]
                .windows(marker.len())
                .position(|w| w == marker)
            {
                return Ok(self.buf.drain(..from + i).collect());
            }
            from = self.buf.len().saturating_sub(marker.len());
            if self.buf.len() > LARGEST {
                return Err("A picture from the camera is too big.".into());
            }
            self.more()?;
        }
    }

    /// Everything up to the end of the connection.
    fn rest(&mut self) -> Result<Vec<u8>, String> {
        loop {
            match self.more() {
                Ok(()) if self.buf.len() <= LARGEST => {}
                Ok(()) => return Err("A picture from the camera is too big.".into()),
                Err(problem) if problem.is_empty() => return Err(problem),
                Err(_) => return Ok(std::mem::take(&mut self.buf)),
            }
        }
    }

    /// The status and headers of a reply.
    fn head(&mut self) -> Result<(u16, Vec<(String, String)>), String> {
        let first = self.line()?;
        let status = first
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .filter(|_| first.starts_with("HTTP/"))
            .ok_or("The camera's answer is not HTTP.")?;
        let mut headers = Vec::new();
        loop {
            let line = self.line()?;
            if line.is_empty() {
                return Ok((status, headers));
            }
            if let Some((k, v)) = line.split_once(':') {
                headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
            }
            if headers.len() > 200 {
                return Err("The camera sent something Amber cannot follow.".into());
            }
        }
    }
}

fn header<'h>(headers: &'h [(String, String)], name: &str) -> Option<&'h str> {
    headers
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

/// The boundary a multipart stream names, without quotes or leading dashes.
fn boundary(content_type: &str) -> Option<String> {
    content_type.split(';').find_map(|part| {
        let (k, v) = part.split_once('=')?;
        k.trim().eq_ignore_ascii_case("boundary").then(|| {
            v.trim()
                .trim_matches('"')
                .trim_start_matches("--")
                .to_string()
        })
    })
}

/// Reads pictures from the camera until told to quit or something fails.
/// `out` takes each picture; `playing` hears how they come.
pub(super) fn session(
    target: &Target,
    out: &mut dyn FnMut(Unit) -> Result<(), String>,
    playing: &mut dyn FnMut(&'static str),
    quit: &AtomicBool,
    timing: &Timing,
) -> Result<(), Trouble> {
    let mut target = target.clone();
    let mut login = Login::from_target(&target);
    let mut tried = false;
    let mut moved = 0;
    loop {
        if quit.load(Ordering::Relaxed) {
            return Ok(());
        }
        let addr = crate::remote::resolve(&target.host, target.port)?;
        let stream = TcpStream::connect_timeout(&addr, timing.connect).map_err(|err| {
            crate::remote::unreachable(format!("the camera at {}", target.shown()), &err)
        })?;
        let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
        let mut request = format!(
            "GET {} HTTP/1.0\r\nHost: {}\r\nUser-Agent: Amber resin slicer\r\nAccept: multipart/x-mixed-replace, image/jpeg, image/*;q=0.9\r\n",
            target.path,
            target.authority()
        );
        if let Some(login) = &mut login
            && let Some(answer) = login.header("GET", &target.path)
        {
            request.push_str(&format!("Authorization: {answer}\r\n"));
        }
        request.push_str("\r\n");
        (&stream)
            .write_all(request.as_bytes())
            .map_err(|err| format!("Lost the camera: {err}"))?;
        let mut wire = Wire {
            stream,
            buf: Vec::new(),
            quit,
            stall: timing.stall,
        };
        let (status, headers) = match wire.head() {
            Ok(head) => head,
            Err(_) if quit.load(Ordering::Relaxed) => return Ok(()),
            Err(problem) => return Err(Trouble::Again(problem)),
        };
        match status {
            200 => tried = false,
            401 => {
                let offered: Vec<&str> = headers
                    .iter()
                    .filter(|(k, _)| k == "www-authenticate")
                    .map(|(_, v)| v.as_str())
                    .collect();
                let Some(login) = &mut login else {
                    return Err(Trouble::Fatal("The camera wants a user name and password: put them in its address, like http://user:password@camera/stream.".into()));
                };
                if tried || !login.challenge(&offered) {
                    return Err(Trouble::Fatal(
                        "The camera turned down the user name and password.".into(),
                    ));
                }
                tried = true;
                continue;
            }
            301 | 302 | 303 | 307 | 308 if moved < 3 => {
                let location = header(&headers, "location").unwrap_or_default();
                moved += 1;
                if location.starts_with('/') {
                    target.path = location.to_string();
                } else {
                    let keep = (target.user.clone(), target.password.clone());
                    target = Target::parse(location).map_err(Trouble::Fatal)?;
                    if target.user.is_empty() {
                        (target.user, target.password) = keep;
                    }
                }
                continue;
            }
            404 => {
                return Err(Trouble::Fatal(
                    "The camera has nothing at that address.".into(),
                ));
            }
            status => return Err(Trouble::Again(format!("The camera answered {status}."))),
        }
        let kind = header(&headers, "content-type")
            .unwrap_or_default()
            .to_ascii_lowercase();
        if kind.starts_with("multipart/") {
            playing("Motion JPEG over HTTP");
            let mark = boundary(&kind).unwrap_or_default();
            return match parts(&mut wire, &mark, out) {
                Err(_) if quit.load(Ordering::Relaxed) => Ok(()),
                Err(problem) => Err(Trouble::Again(problem)),
                Ok(()) => Ok(()),
            };
        }
        if kind.starts_with("image/") || kind.is_empty() {
            let length = header(&headers, "content-length").and_then(|v| v.parse::<usize>().ok());
            let picture = match length {
                Some(n) if n <= LARGEST => wire.block(n),
                Some(_) => Err("A picture from the camera is too big.".into()),
                None => wire.rest(),
            };
            let picture = match picture {
                Ok(p) => p,
                Err(_) if quit.load(Ordering::Relaxed) => return Ok(()),
                Err(problem) => return Err(Trouble::Again(problem)),
            };
            playing("Pictures over HTTP");
            out(Unit::Picture(picture))?;
            let next = Instant::now() + timing.snapshot;
            while Instant::now() < next && !quit.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(20));
            }
            continue;
        }
        if kind.contains("html") {
            return Err(Trouble::Fatal("That address gives a web page, not pictures. Use the camera's stream or snapshot address, which often ends in /stream or /snapshot.jpg.".into()));
        }
        return Err(Trouble::Fatal(format!(
            "The camera sends {kind}, not pictures Amber can show."
        )));
    }
}

/// The pictures of a multipart stream, one part at a time.
fn parts(
    wire: &mut Wire,
    mark: &str,
    out: &mut dyn FnMut(Unit) -> Result<(), String>,
) -> Result<(), String> {
    // The first boundary line, after any preamble.
    while !wire.line()?.starts_with("--") {}
    loop {
        let mut length = None;
        let mut kind = String::new();
        loop {
            let line = wire.line()?;
            if line.is_empty() {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                match k.trim().to_ascii_lowercase().as_str() {
                    "content-length" => length = v.trim().parse::<usize>().ok(),
                    "content-type" => kind = v.trim().to_ascii_lowercase(),
                    _ => {}
                }
            }
        }
        let picture = match length {
            Some(n) if n <= LARGEST => {
                let picture = wire.block(n)?;
                // On to the next boundary line.
                while !wire.line()?.starts_with("--") {}
                picture
            }
            Some(_) => return Err("A picture from the camera is too big.".into()),
            None if !mark.is_empty() => {
                let mut picture = wire.until(mark.as_bytes())?;
                // The rest of the boundary line.
                wire.line()?;
                // What came before the boundary: dashes and a line break.
                while picture
                    .last()
                    .is_some_and(|b| matches!(b, b'-' | b'\r' | b'\n'))
                {
                    picture.pop();
                }
                picture
            }
            None => return Err("The camera's stream does not say where its pictures end.".into()),
        };
        if kind.is_empty() || kind.starts_with("image/") {
            out(Unit::Picture(picture))?;
        }
    }
}
