//! A small web server that hands print files to a printer that fetches
//! them itself, as SDCP 1 boards do.

use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Downloads served at once. A printer fetches one file; this leaves room
/// for retries while a peer on the network that opens connections without
/// end cannot use up the threads.
const MOST_AT_ONCE: usize = 16;

#[derive(Clone)]
struct Offer {
    path: PathBuf,
    md5: String,
    sent: Arc<AtomicU64>,
}

pub struct Server {
    port: u16,
    offers: Arc<Mutex<HashMap<String, Offer>>>,
    stop: Arc<AtomicBool>,
}

impl Server {
    /// Listens on a free port of this computer's address `at`.
    pub fn start(at: IpAddr) -> Result<Server, String> {
        let listener = TcpListener::bind((at, 0))
            .map_err(|err| format!("Cannot serve files to the printer: {err}"))?;
        let port = listener.local_addr().map_err(|err| err.to_string())?.port();
        listener
            .set_nonblocking(true)
            .map_err(|err| err.to_string())?;
        let offers: Arc<Mutex<HashMap<String, Offer>>> = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let (shared, quit) = (Arc::clone(&offers), Arc::clone(&stop));
        let busy = Arc::new(AtomicUsize::new(0));
        std::thread::Builder::new()
            .name("file server".into())
            .spawn(move || {
                while !quit.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            if busy.fetch_add(1, Ordering::AcqRel) >= MOST_AT_ONCE {
                                busy.fetch_sub(1, Ordering::AcqRel);
                                drop(stream);
                                continue;
                            }
                            let (shared, busy) = (Arc::clone(&shared), Arc::clone(&busy));
                            std::thread::spawn(move || {
                                let _ = answer(stream, &shared);
                                busy.fetch_sub(1, Ordering::AcqRel);
                            });
                        }
                        Err(err) if err.kind() == ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(25));
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(100)),
                    }
                }
            })
            .map_err(|err| err.to_string())?;
        Ok(Server { port, offers, stop })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Serves `path` at `/name`; the count is the bytes sent so far.
    pub fn offer(&self, name: &str, path: &Path, md5: &str) -> Arc<AtomicU64> {
        let sent = Arc::new(AtomicU64::new(0));
        if let Ok(mut offers) = self.offers.lock() {
            offers.insert(
                name.to_string(),
                Offer {
                    path: path.to_path_buf(),
                    md5: md5.to_string(),
                    sent: Arc::clone(&sent),
                },
            );
        }
        sent
    }

    pub fn withdraw(&self, name: &str) {
        if let Ok(mut offers) = self.offers.lock() {
            offers.remove(name);
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn answer(mut stream: TcpStream, offers: &Mutex<HashMap<String, Offer>>) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(15)))?;
    stream.set_write_timeout(Some(Duration::from_secs(60)))?;
    let mut head = Vec::new();
    let mut byte = [0u8; 1024];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut byte)?;
        if n == 0 || head.len() > 16384 {
            return Ok(());
        }
        head.extend_from_slice(&byte[..n]);
    }
    let text = String::from_utf8_lossy(&head);
    let mut first = text.lines().next().unwrap_or("").split_whitespace();
    let (method, target) = (first.next().unwrap_or(""), first.next().unwrap_or("/"));
    let name = target
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_start_matches('/')
        .to_string();
    let offer = offers.lock().ok().and_then(|o| o.get(&name).cloned());
    let Some(offer) = offer.filter(|_| method == "GET" || method == "HEAD") else {
        let body = b"File not found";
        write!(
            stream,
            "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )?;
        stream.write_all(body)?;
        return Ok(());
    };
    let mut file = std::fs::File::open(&offer.path)?;
    let len = file.metadata()?.len();
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nEtag: {}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n",
        offer.md5
    )?;
    if method == "HEAD" {
        return Ok(());
    }
    // A printer that fetches the file again starts its count again.
    offer.sent.store(0, Ordering::Relaxed);
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        stream.write_all(&buf[..n])?;
        offer.sent.fetch_add(n as u64, Ordering::Relaxed);
    }
    stream.flush()
}
