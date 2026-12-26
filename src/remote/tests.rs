//! Each protocol against a stand-in printer on this computer, built from
//! the same published descriptions as the code it tests.

use super::mqtt::{frame, get_str, put_str};
use super::*;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Pieces the stand-ins share

pub(crate) fn here(port: u16) -> String {
    format!("127.0.0.1:{port}")
}

/// A print file's worth of bytes that are not all alike.
fn sample(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 7 + i / 251) as u8).collect()
}

fn temp_file(name: &str, data: &[u8]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("amber-remote-{}", random_hex(6)));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, data).unwrap();
    path
}

struct Request {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

fn reply(status: u16, body: &str) -> Response {
    Response {
        status,
        headers: vec![("Content-Type".into(), "application/json".into())],
        body: body.as_bytes().to_vec(),
    }
}

fn read_request(stream: &mut TcpStream) -> Option<Request> {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .ok()?;
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte).ok()? == 0 {
            return None;
        }
        head.push(byte[0]);
    }
    let text = String::from_utf8_lossy(&head).into_owned();
    let mut lines = text.split("\r\n");
    let mut first = lines.next()?.split_whitespace();
    let method = first.next()?.to_string();
    let path = first.next()?.to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    let find = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    };
    let mut body = Vec::new();
    if find("transfer-encoding").is_some_and(|t| t.contains("chunked")) {
        loop {
            let mut size_line = Vec::new();
            while !size_line.ends_with(b"\r\n") {
                stream.read_exact(&mut byte).ok()?;
                size_line.push(byte[0]);
            }
            let size =
                usize::from_str_radix(String::from_utf8_lossy(&size_line).trim(), 16).ok()?;
            let mut chunk = vec![0u8; size + 2];
            stream.read_exact(&mut chunk).ok()?;
            if size == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..size]);
        }
    } else if let Some(len) = find("content-length").and_then(|l| l.parse::<usize>().ok()) {
        body.resize(len, 0);
        stream.read_exact(&mut body).ok()?;
    }
    Some(Request {
        method,
        path,
        headers,
        body,
    })
}

fn write_response(stream: &mut TcpStream, response: Response) {
    let reason = match response.status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "Other",
    };
    let mut head = format!("HTTP/1.1 {} {reason}\r\n", response.status);
    for (k, v) in &response.headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        response.body.len()
    ));
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&response.body);
    let _ = stream.flush();
}

/// A web server answering each request with `handle`; its port.
fn http_server(handle: impl Fn(Request) -> Response + Send + Sync + 'static) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = Arc::new(handle);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let handle = Arc::clone(&handle);
            thread::spawn(move || {
                if let Some(request) = read_request(&mut stream) {
                    write_response(&mut stream, handle(request));
                }
            });
        }
    });
    port
}

/// The parts of a multipart form: name, file name and contents.
fn multipart(body: &[u8], content_type: &str) -> Vec<(String, Option<String>, Vec<u8>)> {
    let boundary = content_type
        .split("boundary=")
        .nth(1)
        .unwrap()
        .trim_matches('"')
        .to_string();
    let marker = format!("--{boundary}").into_bytes();
    let mut parts = Vec::new();
    let mut at = 0;
    let find = |from: usize, what: &[u8]| -> Option<usize> {
        body[from..]
            .windows(what.len())
            .position(|w| w == what)
            .map(|p| p + from)
    };
    while let Some(start) = find(at, &marker) {
        let after = start + marker.len();
        if body[after..].starts_with(b"--") {
            break;
        }
        let head_end = find(after, b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&body[after..head_end]).into_owned();
        let next = find(head_end + 4, &marker).unwrap();
        let content = body[head_end + 4..next - 2].to_vec();
        let attr = |key: &str| {
            let tag = format!("{key}=\"");
            head.find(&tag).map(|p| {
                let rest = &head[p + tag.len()..];
                rest[..rest.find('"').unwrap()].to_string()
            })
        };
        parts.push((attr(" name").unwrap_or_default(), attr("filename"), content));
        at = next;
    }
    parts
}

fn wait_for(what: &str, wait: Duration, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + wait;
    while !done() {
        assert!(Instant::now() < end, "gave up waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

// ---------------------------------------------------------------------------
// Small things

#[test]
fn hosts_split_into_name_and_port() {
    assert_eq!(split_host("192.168.1.40", 80), ("192.168.1.40".into(), 80));
    assert_eq!(
        split_host("printer.local:8080", 80),
        ("printer.local".into(), 8080)
    );
    assert_eq!(
        split_host("http://10.0.0.2:3030/", 80),
        ("10.0.0.2".into(), 3030)
    );
    assert_eq!(split_host("[fe80::1]:3000", 80), ("fe80::1".into(), 3000));
    assert_eq!(split_host("fe80::1", 80), ("fe80::1".into(), 80));
}

#[test]
fn base64_matches_the_standard_examples() {
    for (plain, coded) in [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("foob", "Zm9vYg=="),
        ("foobar", "Zm9vYmFy"),
    ] {
        assert_eq!(base64(plain.as_bytes()), coded);
    }
}

#[test]
fn ids_have_the_right_shape() {
    let id = uuid4();
    let parts: Vec<&str> = id.split('-').collect();
    assert_eq!(
        parts.iter().map(|p| p.len()).collect::<Vec<_>>(),
        [8, 4, 4, 4, 12]
    );
    assert!(parts[2].starts_with('4'));
    assert!(matches!(&parts[3][..1], "8" | "9" | "a" | "b"));
    assert_ne!(uuid4(), uuid4());
    assert_eq!(random_hex(5).len(), 10);
}

#[test]
fn names_and_times_read_well() {
    assert_eq!(
        file_name("C:\\prints\\my ring (v2).ctb"),
        "my_ring__v2_.ctb"
    );
    assert_eq!(file_name("../../.."), "print");
    assert_eq!(duration_words(Duration::from_secs(4512)), "1 h 15 min");
    assert_eq!(duration_words(Duration::from_secs(250)), "4 min 10 s");
    assert_eq!(duration_words(Duration::from_secs(9)), "9 s");
    assert_eq!(seconds_words(Duration::from_millis(430)), "0.4 s");
    assert_eq!(seconds_words(Duration::from_millis(9_940)), "9.9 s");
    assert_eq!(seconds_words(Duration::from_secs(75)), "1 min 15 s");
}

#[test]
fn halot_tokens_match_des_as_openssl_does_it() {
    // `printf secret | openssl enc -des-ecb -K 6138356539643638 | base64`
    assert_eq!(halot::token("secret"), "4KIYoPUDGFs=");
    assert_eq!(halot::token(""), "rEewAogVblw=");
}

#[test]
fn hellos_name_the_protocol() {
    let from: SocketAddr = "10.0.0.9:3000".parse().unwrap();
    let v3 = json!({"Id": "x", "Data": {"Name": "Saturn 4 Ultra", "MachineName": "ELEGOO Saturn 4 Ultra",
        "MainboardIP": "10.0.0.9", "MainboardID": "ABC", "ProtocolVersion": "V3.0.0", "FirmwareVersion": "V1.2"}});
    let f = sdcp::parse_answer(v3.to_string().as_bytes(), from).unwrap();
    assert_eq!(
        (f.kind, f.name.as_str(), f.id.as_str()),
        (Kind::Sdcp3, "Saturn 4 Ultra", "ABC")
    );
    assert!(f.about.contains("firmware V1.2"));
    let v1 = json!({"Id": "y", "Data": {"Attributes": {"Name": "Saturn3Ultra", "MainboardID": "DEF",
        "MainboardIP": "0.0.0.0", "ProtocolVersion": "V1.0.0"}, "Status": {}}});
    let f = sdcp::parse_answer(v1.to_string().as_bytes(), from).unwrap();
    assert_eq!((f.kind, f.host.as_str()), (Kind::Sdcp1, "10.0.0.9"));
    let early = b"ok MAC:00:11:22:33:44:55 IP:10.0.0.9 VER:V4.3.5 ID:12,34 NAME:Photon";
    let f = sdcp::parse_answer(early, from).unwrap();
    assert_eq!((f.kind, f.name.as_str()), (Kind::ChituUdp, "Photon"));
    assert!(sdcp::parse_answer(b"{\"hello\": 1}", from).is_none());
}

#[test]
fn sdcp_states_read_as_words() {
    let s = sdcp::snapshot_v3(
        &json!({"CurrentStatus": [1], "PrintInfo": {"Status": 3, "CurrentLayer": 20,
        "TotalLayer": 80, "CurrentTicks": 60000, "TotalTicks": 240000, "Filename": "ring.goo", "ErrorNumber": 0},
        "TempOfUVLED": 38.4}),
    );
    assert_eq!(s.state, State::Printing);
    assert_eq!(s.layer, Some((20, 80)));
    assert_eq!(s.remaining, Some(Duration::from_secs(180)));
    assert_eq!(s.fraction(), Some(0.25));
    let s = sdcp::snapshot_v3(&json!({"CurrentStatus": [2], "PrintInfo": {"Status": 0}}));
    assert_eq!(
        (s.state, s.doing.as_deref()),
        (State::Busy, Some("Taking in a file"))
    );
    let s = sdcp::snapshot_v3(
        &json!({"CurrentStatus": [0], "PrintInfo": {"Status": 8, "ErrorNumber": 3}}),
    );
    assert_eq!(s.state, State::Error);
    assert!(s.problem.unwrap().contains("resolution"));
    let (s, transfer) = sdcp::snapshot_v1(&json!({"CurrentStatus": 2, "PrintInfo": {"Status": 0},
        "FileTransferInfo": {"Status": 0, "DownloadOffset": 500, "FileTotalSize": 1000, "Filename": "a.ctb"}}));
    assert_eq!((s.state, s.receiving), (State::Busy, Some((500, 1000))));
    assert_eq!(transfer.unwrap().3, "a.ctb");
    let (s, _) = sdcp::snapshot_v1(&json!({"CurrentStatus": 1, "PrintInfo": {"Status": 8}}));
    assert_eq!(s.state, State::Paused);
}

// ---------------------------------------------------------------------------
// SDCP 3: a WebSocket and an upload address on one port

#[derive(Default)]
pub(crate) struct V3Board {
    pub status: u64,
    pub file: String,
    pub layer: u64,
    received: Vec<u8>,
    uuid: String,
    files: HashMap<String, Vec<u8>>,
    pieces: usize,
    /// What the camera was told, in order: on is 1, off 0.
    pub camera: Vec<u64>,
}

pub(crate) fn sdcp3_printer() -> (u16, u16, Arc<Mutex<V3Board>>) {
    let board = Arc::new(Mutex::new(V3Board::default()));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let shared = Arc::clone(&board);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let board = Arc::clone(&shared);
            thread::spawn(move || {
                let mut peek = [0u8; 2048];
                thread::sleep(Duration::from_millis(5));
                let n = stream.peek(&mut peek).unwrap_or(0);
                let head = String::from_utf8_lossy(&peek[..n]).to_ascii_lowercase();
                if head.contains("upgrade: websocket") {
                    sdcp3_socket(stream, &board);
                } else if let Some(request) = read_request(&mut stream) {
                    let response = sdcp3_upload(request, &board);
                    write_response(&mut stream, response);
                }
            });
        }
    });
    // Its hello, on UDP.
    let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    let udp_port = udp.local_addr().unwrap().port();
    thread::spawn(move || {
        let mut buf = [0u8; 64];
        while let Ok((n, from)) = udp.recv_from(&mut buf) {
            if &buf[..n] == b"M99999" {
                let hello = json!({"Id": "f25273b12b094c5a8b9513a30ca60049", "Data": {
                    "Name": "Saturn 4 Ultra", "MachineName": "ELEGOO Saturn 4 Ultra", "BrandName": "ELEGOO",
                    "MainboardIP": "127.0.0.1", "MainboardID": "BOARD3", "ProtocolVersion": "V3.0.0",
                    "FirmwareVersion": "V1.0.0"}});
                let _ = udp.send_to(hello.to_string().as_bytes(), from);
            }
        }
    });
    (port, udp_port, board)
}

fn sdcp3_status(board: &V3Board) -> Value {
    json!({
        "Status": {
            "CurrentStatus": [if (1..=7).contains(&board.status) { 1 } else { 0 }],
            "PrintInfo": {"Status": board.status, "CurrentLayer": board.layer, "TotalLayer": 100,
                "CurrentTicks": 1000, "TotalTicks": 100000, "Filename": board.file, "ErrorNumber": 0},
            "TempOfUVLED": 36.5,
        },
        "MainboardID": "BOARD3",
        "TimeStamp": 1,
        "Topic": "sdcp/status/BOARD3",
    })
}

fn sdcp3_socket(stream: TcpStream, board: &Mutex<V3Board>) {
    let Ok(mut ws) = tungstenite::accept(stream) else {
        return;
    };
    let _ = ws
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(50)));
    loop {
        let message = match ws.read() {
            Ok(tungstenite::Message::Text(t)) => t.to_string(),
            Ok(tungstenite::Message::Close(_)) => return,
            Ok(_) => continue,
            Err(tungstenite::Error::Io(e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(_) => return,
        };
        if message == "ping" {
            let _ = ws.send(tungstenite::Message::text("pong"));
            continue;
        }
        let v: Value = serde_json::from_str(&message).unwrap();
        assert_eq!(v["Topic"], "sdcp/request/BOARD3");
        let data = &v["Data"];
        let cmd = data["Cmd"].as_u64().unwrap();
        let mut b = board.lock().unwrap();
        let mut answer = json!({"Ack": 0});
        match cmd {
            0 | 1 => {}
            128 => {
                let name = data["Data"]["Filename"]
                    .as_str()
                    .unwrap()
                    .trim_start_matches("/local/");
                if b.files.contains_key(name) {
                    b.status = 3;
                    b.layer = 1;
                    b.file = name.to_string();
                } else {
                    answer = json!({"Ack": 2});
                }
            }
            129 => b.status = 6,
            131 => b.status = 3,
            130 => b.status = 8,
            258 => {
                let mut names: Vec<&String> = b.files.keys().collect();
                names.sort();
                let list: Vec<Value> = names
                    .into_iter()
                    .map(|n| json!({"name": format!("/local/{n}"), "usedSize": b.files[n].len(), "type": 1}))
                    .collect();
                answer = json!({"Ack": 0, "FileList": list});
            }
            259 => {
                for name in data["Data"]["FileList"].as_array().unwrap() {
                    let name = name
                        .as_str()
                        .unwrap()
                        .trim_start_matches("/local/")
                        .to_string();
                    b.files.remove(&name);
                }
            }
            386 => {
                let enable = data["Data"]["Enable"].as_u64().unwrap();
                b.camera.push(enable);
                // The board's own address and port, without a scheme.
                answer = if enable == 1 {
                    json!({"Ack": 0, "VideoUrl": "127.0.0.1:554/video"})
                } else {
                    json!({"Ack": 0})
                };
            }
            _ => answer = json!({"Ack": 1}),
        }
        let response = json!({
            "Id": "f25273b12b094c5a8b9513a30ca60049",
            "Data": {"Cmd": cmd, "Data": answer, "RequestID": data["RequestID"], "MainboardID": "BOARD3", "TimeStamp": 1},
            "Topic": "sdcp/response/BOARD3",
        });
        let status = sdcp3_status(&b);
        drop(b);
        let _ = ws.send(tungstenite::Message::text(response.to_string()));
        // Boards report their status after each change, and when asked.
        let _ = ws.send(tungstenite::Message::text(status.to_string()));
    }
}

fn sdcp3_upload(request: Request, board: &Mutex<V3Board>) -> Response {
    assert_eq!(
        (request.method.as_str(), request.path.as_str()),
        ("POST", "/uploadFile/upload")
    );
    let parts = multipart(&request.body, request.header("content-type").unwrap());
    let field = |name: &str| {
        parts
            .iter()
            .find(|(n, _, _)| n == name)
            .map(|(_, _, v)| String::from_utf8_lossy(v).into_owned())
            .unwrap_or_default()
    };
    let (_, file_name, data) = parts.iter().find(|(n, _, _)| n == "File").unwrap();
    let mut b = board.lock().unwrap();
    let offset: usize = field("Offset").parse().unwrap();
    if offset == 0 {
        b.received.clear();
        b.uuid = field("Uuid");
    }
    if offset != b.received.len() || field("Uuid") != b.uuid {
        return reply(
            200,
            r#"{"code":"111111","messages":[{"field":"common_field","message":-2}],"data":null,"success":false}"#,
        );
    }
    assert_eq!(field("Check"), "1");
    b.received.extend_from_slice(data);
    b.pieces += 1;
    let total: usize = field("TotalSize").parse().unwrap();
    if b.received.len() == total {
        assert_eq!(md5_hex(&b.received), field("S-File-MD5"));
        let received = std::mem::take(&mut b.received);
        b.files.insert(file_name.clone().unwrap(), received);
    }
    reply(
        200,
        r#"{"code":"000000","messages":null,"data":{},"success":true}"#,
    )
}

#[test]
fn sdcp3_sends_in_pieces_then_prints_pauses_and_stops() {
    let (port, _, board) = sdcp3_printer();
    let mut printer = Printer::new("Saturn", Kind::Sdcp3, &here(port));
    printer.id = "BOARD3".into();
    let mut link = open(&printer).unwrap();
    assert_eq!(link.poll().unwrap().state, State::Idle);

    let data = sample(2_500_000);
    let path = temp_file("ring.goo", &data);
    let mut heard = Vec::new();
    link.send(&path, "ring.goo", &mut |done, all| {
        heard.push((done, all));
        true
    })
    .unwrap();
    assert_eq!(board.lock().unwrap().pieces, 3, "1 MB pieces");
    assert_eq!(board.lock().unwrap().files["ring.goo"], data);
    assert_eq!(heard.last(), Some(&(2_500_000, 2_500_000)));

    link.start(&link.sent_as("ring.goo")).unwrap();
    let s = link.poll().unwrap();
    assert_eq!(
        (s.state, s.file.as_deref()),
        (State::Printing, Some("ring.goo"))
    );
    link.pause().unwrap();
    assert_eq!(board.lock().unwrap().status, 6);
    link.resume().unwrap();
    link.stop().unwrap();
    assert_eq!(board.lock().unwrap().status, 8);

    let files = link.files().unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(
        (files[0].name.as_str(), files[0].size),
        ("ring.goo", Some(2_500_000))
    );
    assert_eq!(link.camera().unwrap(), "rtsp://127.0.0.1:554/video");
    link.camera_off().unwrap();
    assert_eq!(board.lock().unwrap().camera, [1, 0]);
    link.delete(&files[0]).unwrap();
    assert!(board.lock().unwrap().files.is_empty());
    assert!(link.start("gone.goo").unwrap_err().contains("cannot find"));
}

#[test]
fn a_stopped_upload_says_so() {
    let (port, _, _) = sdcp3_printer();
    let mut printer = Printer::new("Saturn", Kind::Sdcp3, &here(port));
    printer.id = "BOARD3".into();
    let mut link = open(&printer).unwrap();
    let path = temp_file("big.goo", &sample(2_100_000));
    let err = link
        .send(&path, "big.goo", &mut |done, _| done < 1_000_000)
        .unwrap_err();
    assert!(err.contains("Stopped"), "{err}");
}

#[test]
fn a_scan_finds_a_board_that_answers() {
    let (_, udp_port, _) = sdcp3_printer();
    let found = scan(Duration::from_millis(600), &[here(udp_port)]);
    let f = found
        .iter()
        .find(|f| f.id == "BOARD3")
        .expect("the stand-in answers");
    assert_eq!((f.kind, f.host.as_str()), (Kind::Sdcp3, "127.0.0.1"));
    assert!(f.about.contains("ELEGOO Saturn 4 Ultra"));
}

#[test]
fn a_watched_printer_takes_a_file_and_starts_it() {
    let (port, _, board) = sdcp3_printer();
    let mut printer = Printer::new("Saturn", Kind::Sdcp3, &here(port));
    printer.id = "BOARD3".into();
    let wakes = Arc::new(AtomicU64::new(0));
    let counter = Arc::clone(&wakes);
    let watch = Watch::start(printer, move || {
        counter.fetch_add(1, Ordering::Relaxed);
    });
    wait_for("the first look", Duration::from_secs(10), || {
        watch.seen().online
    });
    let data = sample(300_000);
    let path = temp_file("cube.goo", &data);
    watch.order(Order::Send {
        path: path.clone(),
        name: "cube.goo".into(),
        start: true,
        remove: true,
    });
    let mut events = Vec::new();
    wait_for("the send", Duration::from_secs(20), || {
        events.extend(watch.events());
        !events.is_empty()
    });
    match &events[0] {
        Event::Done(message) => assert!(message.contains("printing now"), "{message}"),
        other => panic!("{other:?}"),
    }
    assert!(!path.exists(), "the sent copy is removed");
    assert_eq!(board.lock().unwrap().files["cube.goo"], data);
    wait_for("printing", Duration::from_secs(10), || {
        watch.seen().snapshot.state == State::Printing
    });
    assert!(wakes.load(Ordering::Relaxed) > 0);
    // The print ends; the watch says so.
    board.lock().unwrap().status = 9;
    let mut events = Vec::new();
    wait_for("the finish", Duration::from_secs(10), || {
        events.extend(watch.events());
        !events.is_empty()
    });
    assert!(
        matches!(&events[0], Event::Finished(m) if m.contains("cube.goo")),
        "{events:?}"
    );
}

#[test]
fn the_watch_turns_the_camera_on_and_off() {
    let (port, _, board) = sdcp3_printer();
    let mut printer = Printer::new("Saturn", Kind::Sdcp3, &here(port));
    printer.id = "BOARD3".into();
    let watch = Watch::start(printer, || {});
    assert!(watch.take_camera().is_none());
    watch.order(Order::Camera);
    let mut answer = None;
    wait_for("the camera", Duration::from_secs(10), || {
        answer = watch.take_camera();
        answer.is_some()
    });
    assert_eq!(answer, Some(Ok("rtsp://127.0.0.1:554/video".to_string())));
    // Taken: it is not handed over twice.
    assert!(watch.take_camera().is_none());
    // Turned off from another thread, as the viewer does when it ends.
    let orders = watch.orders();
    thread::spawn(move || orders.send(Order::CameraOff).unwrap())
        .join()
        .unwrap();
    wait_for("the camera off", Duration::from_secs(10), || {
        board.lock().unwrap().camera == [1, 0]
    });
    // Neither went in the log.
    assert!(watch.events().is_empty());
}

#[test]
fn camera_addresses_get_their_scheme() {
    for (given, wanted) in [
        ("192.168.1.20:554/video", "rtsp://192.168.1.20:554/video"),
        ("192.168.1.20/video", "rtsp://192.168.1.20/video"),
        ("192.168.1.20:3031/video", "http://192.168.1.20:3031/video"),
        ("[fe80::1]/video", "rtsp://[fe80::1]/video"),
        ("[fe80::1]:8080/video", "http://[fe80::1]:8080/video"),
        (
            " http://192.168.1.20:3031/video ",
            "http://192.168.1.20:3031/video",
        ),
        ("rtsp://192.168.1.20/video", "rtsp://192.168.1.20/video"),
    ] {
        assert_eq!(sdcp::camera_address(given).unwrap(), wanted, "{given}");
    }
    assert!(sdcp::camera_address("").is_err());
}

#[test]
fn an_unreachable_printer_is_marked_so() {
    // Nothing listens on this port.
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut printer = Printer::new("Gone", Kind::Sdcp3, &here(port));
    printer.id = "X".into();
    let watch = Watch::start(printer, || {});
    wait_for("the failure", Duration::from_secs(10), || {
        watch.seen().unreachable.is_some()
    });
    assert!(!watch.seen().online);
}

// ---------------------------------------------------------------------------
// SDCP 1: the printer connects back to Amber's MQTT server and downloads

#[derive(Default)]
struct V1Board {
    received: Vec<u8>,
    status: u64,
    file: String,
    started: Vec<String>,
}

fn read_packet(stream: &mut TcpStream) -> Option<(u8, Vec<u8>)> {
    let mut first = [0u8; 1];
    match stream.read(&mut first) {
        Ok(1) => {}
        _ => return None,
    }
    let (mut len, mut shift) = (0usize, 0);
    loop {
        let mut b = [0u8; 1];
        stream.read_exact(&mut b).ok()?;
        len |= usize::from(b[0] & 0x7F) << shift;
        if b[0] & 0x80 == 0 {
            break;
        }
        shift += 7;
    }
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body).ok()?;
    Some((first[0], body))
}

fn sdcp1_printer() -> (u16, Arc<Mutex<V1Board>>) {
    let board = Arc::new(Mutex::new(V1Board::default()));
    let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = udp.local_addr().unwrap().port();
    let shared = Arc::clone(&board);
    thread::spawn(move || {
        let mut buf = [0u8; 256];
        while let Ok((n, from)) = udp.recv_from(&mut buf) {
            let words = String::from_utf8_lossy(&buf[..n]).into_owned();
            if words == "M99999" {
                let hello = json!({"Id": "a1b2", "Data": {"Attributes": {"Name": "Saturn3Ultra",
                    "MachineName": "Saturn 3 Ultra", "MainboardID": "V1BOARD", "MainboardIP": "127.0.0.1",
                    "ProtocolVersion": "V1.0.0", "FirmwareVersion": "V1.4.2"},
                    "Status": {"CurrentStatus": 0, "PrintInfo": {"Status": 0}}}});
                let _ = udp.send_to(hello.to_string().as_bytes(), from);
            } else if let Some(port) = words.strip_prefix("M66666 ") {
                let port: u16 = port.trim().parse().unwrap();
                let board = Arc::clone(&shared);
                thread::spawn(move || sdcp1_session(port, &board));
            }
        }
    });
    (port, board)
}

fn sdcp1_session(port: u16, board: &Mutex<V1Board>) {
    let mut mqtt = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let mut body = Vec::new();
    put_str(&mut body, "MQTT");
    body.extend_from_slice(&[4, 0x02, 0, 60]);
    put_str(&mut body, "V1BOARD");
    mqtt.write_all(&frame(0x10, &body)).unwrap();
    let (kind, ack) = read_packet(&mut mqtt).unwrap();
    assert_eq!((kind, ack), (0x20, vec![0, 0]));
    let mut body = vec![0, 1];
    put_str(&mut body, "/sdcp/request/V1BOARD");
    body.push(1);
    mqtt.write_all(&frame(0x82, &body)).unwrap();
    let (kind, granted) = read_packet(&mut mqtt).unwrap();
    assert_eq!((kind, granted), (0x90, vec![0, 1, 1]));
    let mut next_id = 0u16;
    let mut publish = |mqtt: &mut TcpStream, topic: &str, payload: &Value| {
        next_id += 1;
        let mut body = Vec::new();
        put_str(&mut body, topic);
        body.extend_from_slice(&next_id.to_be_bytes());
        body.extend_from_slice(payload.to_string().as_bytes());
        mqtt.write_all(&frame(0x32, &body)).unwrap();
    };
    let status = |b: &V1Board, transfer: Value| {
        json!({"Id": "a1b2", "Data": {"Status": {
            "CurrentStatus": if transfer.is_null() { 0 } else { 2 },
            "PrintInfo": {"Status": b.status, "CurrentLayer": 3, "TotalLayer": 50, "Filename": b.file},
            "FileTransferInfo": transfer,
        }, "MainboardID": "V1BOARD", "TimeStamp": 1}})
    };
    loop {
        let Some((kind, body)) = read_packet(&mut mqtt) else {
            return;
        };
        match kind >> 4 {
            3 => {
                let qos = (kind >> 1) & 3;
                let (topic, mut at) = get_str(&body, 0).unwrap();
                assert_eq!(topic, "/sdcp/request/V1BOARD");
                if qos > 0 {
                    mqtt.write_all(&[0x40, 2, body[at], body[at + 1]]).unwrap();
                    at += 2;
                }
                let v: Value = serde_json::from_slice(&body[at..]).unwrap();
                assert_eq!(v["Id"], "a1b2");
                let data = &v["Data"];
                assert_eq!(data["MainboardID"], "V1BOARD");
                let cmd = data["Cmd"].as_u64().unwrap();
                let respond =
                    |mqtt: &mut TcpStream,
                     publish: &mut dyn FnMut(&mut TcpStream, &str, &Value)| {
                        let answer = json!({"Id": "a1b2", "Data": {"Cmd": cmd, "Data": {"Ack": 0},
                        "RequestID": data["RequestID"], "MainboardID": "V1BOARD", "TimeStamp": 1}});
                        publish(mqtt, "/sdcp/response/V1BOARD", &answer);
                    };
                match cmd {
                    64 => return,
                    256 => {
                        respond(&mut mqtt, &mut publish);
                        let request = &data["Data"];
                        let url = request["URL"]
                            .as_str()
                            .unwrap()
                            .replace("${ipaddr}", "127.0.0.1");
                        let name = request["Filename"].as_str().unwrap().to_string();
                        let total = request["FileSize"].as_u64().unwrap();
                        // Download it, telling Amber how far it has got.
                        let rest = url.strip_prefix("http://").unwrap();
                        let (address, path) = rest.split_once('/').unwrap();
                        let mut web = TcpStream::connect(address).unwrap();
                        write!(web, "GET /{path} HTTP/1.1\r\nHost: {address}\r\n\r\n").unwrap();
                        let mut all = Vec::new();
                        web.read_to_end(&mut all).unwrap();
                        let split = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
                        assert!(String::from_utf8_lossy(&all[..split]).starts_with("HTTP/1.1 200"));
                        let data_bytes = all[split..].to_vec();
                        let half = json!({"Status": 0, "DownloadOffset": total / 2, "FileTotalSize": total, "Filename": name});
                        let b = board.lock().unwrap();
                        let message = status(&b, half);
                        drop(b);
                        publish(&mut mqtt, "/sdcp/status/V1BOARD", &message);
                        thread::sleep(Duration::from_millis(100));
                        let good = md5_hex(&data_bytes) == request["MD5"].as_str().unwrap();
                        let mut b = board.lock().unwrap();
                        b.received = data_bytes;
                        let done = json!({"Status": if good { 2 } else { 4 }, "DownloadOffset": total,
                            "FileTotalSize": total, "Filename": name});
                        let message = status(&b, done);
                        drop(b);
                        publish(&mut mqtt, "/sdcp/status/V1BOARD", &message);
                    }
                    _ => {
                        {
                            let mut b = board.lock().unwrap();
                            match cmd {
                                128 => {
                                    b.status = 3;
                                    b.file = data["Data"]["Filename"].as_str().unwrap().to_string();
                                    let file = b.file.clone();
                                    b.started.push(file);
                                }
                                129 => b.status = 7,
                                131 => b.status = 3,
                                130 => b.status = 13,
                                _ => {}
                            }
                        }
                        respond(&mut mqtt, &mut publish);
                        let message = status(&board.lock().unwrap(), Value::Null);
                        publish(&mut mqtt, "/sdcp/status/V1BOARD", &message);
                    }
                }
            }
            4 => {}
            12 => mqtt.write_all(&[0xD0, 0]).unwrap(),
            _ => {}
        }
    }
}

#[test]
fn sdcp1_printers_connect_back_and_download_from_amber() {
    let (port, board) = sdcp1_printer();
    let printer = Printer::new("Saturn 3", Kind::Sdcp1, &here(port));
    let mut link = open(&printer).unwrap();
    assert_eq!(link.poll().unwrap().state, State::Idle);
    let data = sample(700_000);
    let path = temp_file("part.ctb", &data);
    let mut last = (0, 0);
    link.send(&path, "part.ctb", &mut |done, all| {
        last = (done, all);
        true
    })
    .unwrap();
    assert_eq!(board.lock().unwrap().received, data);
    assert_eq!(last.1, 700_000);
    link.start("part.ctb").unwrap();
    let s = link.poll().unwrap();
    assert_eq!(
        (s.state, s.file.as_deref(), s.layer),
        (State::Printing, Some("part.ctb"), Some((3, 50)))
    );
    link.pause().unwrap();
    assert_eq!(link.poll().unwrap().state, State::Paused);
    link.resume().unwrap();
    link.stop().unwrap();
    assert_eq!(link.poll().unwrap().state, State::Stopped);
    assert_eq!(board.lock().unwrap().started, ["part.ctb"]);
}

// ---------------------------------------------------------------------------
// Early Chitu boards over UDP

#[derive(Default)]
struct ChituBoard {
    files: Vec<(String, Vec<u8>)>,
    printing: Option<String>,
    paused: bool,
    dropped_one: bool,
    /// Its UV light, and how often it was told to go off.
    light: bool,
    offs: u32,
    /// Orders to turn the light off to leave unanswered.
    deaf: u32,
}

fn chitu_printer() -> (u16, Arc<Mutex<ChituBoard>>) {
    let board = Arc::new(Mutex::new(ChituBoard::default()));
    let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = udp.local_addr().unwrap().port();
    let shared = Arc::clone(&board);
    thread::spawn(move || {
        let mut buf = [0u8; 2048];
        let mut upload: Option<(String, Vec<u8>)> = None;
        while let Ok((n, from)) = udp.recv_from(&mut buf) {
            let packet = buf[..n].to_vec();
            let say = |text: &str| {
                let _ = udp.send_to(format!("{text}\r\n").as_bytes(), from);
            };
            let mut b = shared.lock().unwrap();
            if let Some((name, data)) = upload.as_mut() {
                if packet == b"M29" {
                    let file = (name.clone(), std::mem::take(data));
                    b.files.retain(|(n, _)| *n != file.0);
                    b.files.push(file);
                    upload = None;
                    say("ok N:0");
                    continue;
                }
                if packet.len() > 6 && packet[n - 1] == 0x83 {
                    let body = &packet[..n - 2];
                    let check = body.iter().fold(0u8, |x, b| x ^ b);
                    let offset =
                        u32::from_le_bytes(body[body.len() - 4..].try_into().unwrap()) as usize;
                    // Lose the second piece once, to be asked for again.
                    if offset == 1280 && !b.dropped_one {
                        b.dropped_one = true;
                        continue;
                    }
                    if check != packet[n - 2] || offset != data.len() {
                        say(&format!("resend {}", data.len()));
                        continue;
                    }
                    data.extend_from_slice(&body[..body.len() - 4]);
                    say("ok");
                    continue;
                }
            }
            let words = String::from_utf8_lossy(&packet).into_owned();
            if words == "M4002" {
                say("ok V4.3.5_LCDC");
            } else if words == "M27" {
                match &b.printing {
                    Some(_) => say("SD printing byte 1000/4000"),
                    None => say("Not SD printing."),
                }
            } else if words == "M114" {
                say("ok C: X:0.000000 Y:0.000000 Z:12.500000 E:0.000000");
            } else if words == "M20" {
                say("Begin file list");
                for (name, data) in &b.files {
                    say(&format!("{name} {}", data.len()));
                }
                say("End file list");
                say("ok L:1");
            } else if let Some(name) = words.strip_prefix("M28 ") {
                upload = Some((name.to_string(), Vec::new()));
                say("ok N:0");
            } else if let Some(name) = words
                .strip_prefix("M6030 ':")
                .and_then(|w| w.strip_suffix('\''))
            {
                if b.files.iter().any(|(n, _)| n == name) {
                    b.printing = Some(name.to_string());
                    say("ok N:0");
                } else {
                    say("Error:file not found");
                }
            } else if words == "M25" {
                b.paused = true;
                say("ok N:0");
            } else if words == "M24" {
                b.paused = false;
                say("ok N:0");
            } else if words == "M33 I5" {
                b.printing = None;
                say("ok N:0");
            } else if words == "M106 S255" {
                b.light = true;
                say("ok N:0");
            } else if words == "M106 S0" {
                b.offs += 1;
                if b.deaf > 0 {
                    b.deaf -= 1;
                    continue;
                }
                b.light = false;
                say("ok N:0");
            } else if let Some(name) = words.strip_prefix("M30 ") {
                b.files.retain(|(n, _)| n != name);
                say("ok N:0");
            }
        }
    });
    (port, board)
}

#[test]
fn a_uv_light_goes_off_when_told_and_when_amber_closes() {
    let until = |what: &str, test: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(15);
        while !test() {
            assert!(Instant::now() < end, "waited for {what}");
            thread::sleep(Duration::from_millis(10));
        }
    };
    let (port, board) = chitu_printer();
    let lit = || board.lock().unwrap().light;
    let printer = Printer::new("Photon", Kind::ChituUdp, &here(port));
    let watch = Watch::start(printer.clone(), || {});
    // To the end of its time.
    watch.order(Order::ExposureTest(1));
    until("the light", &lit);
    assert!(watch.seen().light);
    until("dark", &|| !lit() && !watch.seen().light);
    // Told to stop long before it.
    watch.order(Order::VatClean(120));
    until("the light", &lit);
    watch.cancel();
    until("dark", &|| !lit() && !watch.seen().light);
    let said: Vec<Event> = watch.events();
    assert!(
        said.iter()
            .any(|e| matches!(e, Event::Done(t) if t.contains("stopped after 0 s"))),
        "{said:?}"
    );
    // Amber closes, and the first order to go off is lost on the way.
    watch.order(Order::VatClean(120));
    until("the light", &lit);
    board.lock().unwrap().deaf = 1;
    let offs = board.lock().unwrap().offs;
    watch.quit();
    watch.wait_dark(Instant::now() + Duration::from_secs(15));
    assert!(!lit());
    assert_eq!(board.lock().unwrap().offs, offs + 2);
}

#[test]
fn file_names_cannot_smuggle_in_commands() {
    let (port, _) = chitu_printer();
    let printer = Printer::new("Photon", Kind::ChituUdp, &here(port));
    let mut link = open(&printer).unwrap();
    assert!(link.start("cube.photon\nM106 S255").is_err());
    assert!(in_command("a,b.pwmb", &[',']).is_err());
    assert_eq!(in_command("a,b.photon", &[]), Ok("a,b.photon"));
}

#[test]
fn chitu_boards_take_files_a_piece_at_a_time() {
    let (port, board) = chitu_printer();
    let printer = Printer::new("Photon", Kind::ChituUdp, &here(port));
    let mut link = open(&printer).unwrap();
    let s = link.poll().unwrap();
    assert_eq!(s.state, State::Idle);
    assert!(
        s.details
            .iter()
            .any(|(k, v)| k == "Plate height" && v == "12.50 mm")
    );
    assert!(
        s.details
            .iter()
            .any(|(k, v)| k == "Firmware" && v == "V4.3.5_LCDC")
    );
    let data = sample(5000);
    let path = temp_file("cube.photon", &data);
    link.send(&path, "cube.photon", &mut |_, _| true).unwrap();
    assert!(
        board.lock().unwrap().dropped_one,
        "a lost piece was sent again"
    );
    assert_eq!(board.lock().unwrap().files[0].1, data);
    let files = link.files().unwrap();
    assert_eq!(
        (files[0].name.as_str(), files[0].size),
        ("cube.photon", Some(5000))
    );
    link.start("cube.photon").unwrap();
    let s = link.poll().unwrap();
    assert_eq!(
        (s.state, s.progress, s.file.as_deref()),
        (State::Printing, Some(0.25), Some("cube.photon"))
    );
    link.pause().unwrap();
    assert_eq!(link.poll().unwrap().state, State::Paused);
    link.resume().unwrap();
    link.stop().unwrap();
    assert_eq!(link.poll().unwrap().state, State::Idle);
    assert!(link.start("missing.photon").is_err());
    link.delete(&files[0]).unwrap();
    assert!(link.files().unwrap().is_empty());
}

// ---------------------------------------------------------------------------
// Anycubic over TCP

fn anycubic_printer() -> (u16, Arc<Mutex<Option<String>>>) {
    let printing: Arc<Mutex<Option<String>>> = Arc::default();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let shared = Arc::clone(&printing);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut got = Vec::new();
            let mut buf = [0u8; 256];
            while !got.ends_with(b",end") {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => got.extend_from_slice(&buf[..n]),
                }
            }
            let words = String::from_utf8_lossy(&got).into_owned();
            let mut p = shared.lock().unwrap();
            let answer = match words.as_str() {
                "sysinfo,end" => "sysinfo,Photon Mono X 6K,V0.2.2,0000170300020034,SkyNet,end".to_string(),
                "getstatus,end" => match p.as_deref() {
                    Some(_) => "getstatus,print,Widget.pwmb/1.pwmb,2338,88,2062,51744,6844,~178mL,UV,39.38,0.05,0,end".into(),
                    None => "getstatus,stop\r\n,end".into(),
                },
                "getfile,end" => "getfile,2 stands.pwmb/0.pwmb,Widget.pwmb/1.pwmb,end".into(),
                "gostop,end" => {
                    if p.take().is_some() { "gostop,OK,end".into() } else { "gostop,ERROR1,end".into() }
                }
                "gopause,end" => "gopause,OK,end".into(),
                "goresume,end" => "goresume,OK,end".into(),
                other => {
                    if let Some(file) = other.strip_prefix("goprint,").and_then(|w| w.strip_suffix(",end")) {
                        if p.is_some() {
                            "goprint,ERROR1,end".into()
                        } else {
                            *p = Some(file.to_string());
                            "goprint,OK,end".into()
                        }
                    } else if other.starts_with("delfile,") {
                        "delfile,OK,end".into()
                    } else {
                        "ERROR2,end".into()
                    }
                }
            };
            let _ = stream.write_all(answer.as_bytes());
        }
    });
    (port, printing)
}

#[test]
fn anycubic_boards_print_their_own_files() {
    let (port, printing) = anycubic_printer();
    let printer = Printer::new("Mono X", Kind::Anycubic, &here(port));
    let mut link = open(&printer).unwrap();
    let s = link.poll().unwrap();
    assert_eq!(s.state, State::Idle);
    assert!(
        s.details
            .iter()
            .any(|(k, v)| k == "Model" && v == "Photon Mono X 6K")
    );
    let files = link.files().unwrap();
    assert_eq!(files[1].name, "Widget.pwmb");
    link.start(&files[1].id).unwrap();
    assert_eq!(printing.lock().unwrap().as_deref(), Some("1.pwmb"));
    assert!(
        link.start(&files[1].id)
            .unwrap_err()
            .contains("printing already")
    );
    let s = link.poll().unwrap();
    assert_eq!((s.state, s.layer), (State::Printing, Some((2062, 2338))));
    link.pause().unwrap();
    link.resume().unwrap();
    link.stop().unwrap();
    assert!(link.stop().unwrap_err().contains("not printing"));
    link.delete(&files[0]).unwrap();
    let path = temp_file("x.pwmb", b"x");
    assert!(link.send(&path, "x.pwmb", &mut |_, _| true).is_err());
}

// ---------------------------------------------------------------------------
// Creality HALOT over a WebSocket

fn halot_printer(password: &str) -> (u16, Arc<Mutex<Vec<String>>>) {
    let heard: Arc<Mutex<Vec<String>>> = Arc::default();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let shared = Arc::clone(&heard);
    let token = halot::token(password);
    thread::spawn(move || {
        let state = Arc::new(Mutex::new(String::from("PRINT_GENERAL")));
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let Ok(mut ws) = tungstenite::accept(stream) else {
                continue;
            };
            let Ok(tungstenite::Message::Text(t)) = ws.read() else {
                continue;
            };
            let v: Value = serde_json::from_str(t.as_str()).unwrap();
            let cmd = v["cmd"].as_str().unwrap().to_string();
            shared.lock().unwrap().push(cmd.clone());
            let mut s = state.lock().unwrap();
            let answer = if v["token"] != token.as_str() {
                json!({"cmd": cmd, "printStatus": "TOKEN_ERROR"})
            } else if cmd == "GET_PRINT_STATUS" {
                json!({"cmd": cmd, "printStatus": *s, "filename": "ring.cxdlp", "curSliceLayer": "120",
                    "sliceLayerCount": "400", "printRemainTime": "3600", "printExposure": "2.5",
                    "layerThickness": "0.05", "resin": "Standard"})
            } else {
                *s = match (cmd.as_str(), s.as_str()) {
                    ("PRINT_PAUSE", "PRINT_PAUSE") => "PRINT_GENERAL".into(),
                    ("PRINT_PAUSE", _) => "PRINT_PAUSE".into(),
                    ("PRINT_STOP", _) => "PRINT_STOP".into(),
                    (_, other) => other.to_string(),
                };
                json!({"cmd": cmd, "status": cmd})
            };
            let _ = ws.send(tungstenite::Message::text(answer.to_string()));
            let _ = ws.close(None);
            while ws.read().is_ok() {}
        }
    });
    (port, heard)
}

#[test]
fn halot_printers_are_watched_paused_and_stopped() {
    let (port, heard) = halot_printer("secret");
    let mut printer = Printer::new("Halot", Kind::Halot, &here(port));
    printer.password = "secret".into();
    let mut link = open(&printer).unwrap();
    let s = link.poll().unwrap();
    assert_eq!((s.state, s.layer), (State::Printing, Some((120, 400))));
    assert!(
        s.details
            .iter()
            .any(|(k, v)| k == "Exposure" && v == "2.5 s")
    );
    link.pause().unwrap();
    assert_eq!(link.poll().unwrap().state, State::Paused);
    // Pausing twice does not resume it.
    link.pause().unwrap();
    assert_eq!(link.poll().unwrap().state, State::Paused);
    link.resume().unwrap();
    assert_eq!(link.poll().unwrap().state, State::Printing);
    link.stop().unwrap();
    let said = heard.lock().unwrap().clone();
    assert_eq!(said.iter().filter(|c| *c == "PRINT_PAUSE").count(), 2);
    assert!(said.contains(&"PRINT_STOP".to_string()));

    printer.password = "wrong".into();
    let mut link = open(&printer).unwrap();
    assert!(link.poll().unwrap_err().contains("password"));
}

// ---------------------------------------------------------------------------
// PrusaLink, with a digest login

#[derive(Default)]
struct Prusa {
    state: String,
    files: HashMap<String, Vec<u8>>,
    job: Option<String>,
    probes: usize,
}

fn digest_ok(header: &str, method: &str, uri: &str) -> bool {
    let Some(rest) = header.strip_prefix("Digest ") else {
        return false;
    };
    let p: HashMap<String, String> = http::params(rest).into_iter().collect();
    let get = |k: &str| p.get(k).cloned().unwrap_or_default();
    if get("username") != "maker"
        || get("realm") != "Printer API"
        || get("nonce") != "n0nce"
        || get("uri") != uri
    {
        return false;
    }
    let ha1 = md5_hex(b"maker:Printer API:secretpw");
    let ha2 = md5_hex(format!("{method}:{uri}").as_bytes());
    let expected = md5_hex(
        format!(
            "{ha1}:n0nce:{}:{}:{}:{ha2}",
            get("nc"),
            get("cnonce"),
            get("qop")
        )
        .as_bytes(),
    );
    get("qop") == "auth" && get("response") == expected
}

fn prusalink_printer() -> (u16, Arc<Mutex<Prusa>>) {
    let board = Arc::new(Mutex::new(Prusa {
        state: "IDLE".into(),
        ..Prusa::default()
    }));
    let shared = Arc::clone(&board);
    let port = http_server(move |r| {
        if !r
            .header("authorization")
            .is_some_and(|h| digest_ok(h, &r.method, &r.path))
        {
            return Response {
                status: 401,
                headers: vec![(
                    "WWW-Authenticate".into(),
                    r#"Digest realm="Printer API", nonce="n0nce", qop="auth""#.into(),
                )],
                body: b"Unauthorized".to_vec(),
            };
        }
        let mut b = shared.lock().unwrap();
        let file_of = |path: &str| {
            path.strip_prefix("/api/v1/files/local/")
                .map(|n| n.replace("%20", " "))
        };
        match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/api/version") => {
                b.probes += 1;
                reply(
                    200,
                    r#"{"api":"2.0.0","server":"2.1.2","text":"PrusaLink","hostname":"prusa-sl1s","capabilities":{"upload-by-put":true}}"#,
                )
            }
            ("GET", "/api/v1/storage") => reply(
                200,
                r#"{"storage_list":[{"name":"usb","path":"/usb","available":false},{"name":"local","path":"/local","read_only":false,"available":true}]}"#,
            ),
            ("GET", "/api/v1/status") => {
                let job = if b.job.is_some() {
                    json!({"id": 7, "progress": 25.0, "time_remaining": 600, "time_printing": 200})
                } else {
                    Value::Null
                };
                let body = json!({"printer": {"state": b.state, "temp_uv_led": 41.6, "cover_closed": true}, "job": job});
                reply(200, &body.to_string())
            }
            ("GET", "/api/v1/job") => {
                let body = json!({"id": 7, "file": {"name": b.job, "display_name": b.job}});
                reply(200, &body.to_string())
            }
            ("GET", "/api/v1/files/local") => {
                let mut names: Vec<&String> = b.files.keys().collect();
                names.sort();
                let children: Vec<Value> = names
                    .into_iter()
                    .map(|n| json!({"name": n, "display_name": n, "type": "PRINT_FILE", "size": b.files[n].len()}))
                    .collect();
                reply(
                    200,
                    &json!({"type": "FOLDER", "children": children}).to_string(),
                )
            }
            ("PUT", "/api/v1/job/7/pause") => {
                b.state = "PAUSED".into();
                reply(204, "")
            }
            ("PUT", "/api/v1/job/7/resume") => {
                b.state = "PRINTING".into();
                reply(204, "")
            }
            ("DELETE", "/api/v1/job/7") => {
                b.state = "STOPPED".into();
                b.job = None;
                reply(204, "")
            }
            ("PUT", path) if file_of(path).is_some() => {
                assert_eq!(r.header("overwrite"), Some("?1"));
                assert_eq!(r.header("print-after-upload"), Some("?0"));
                b.files.insert(file_of(path).unwrap(), r.body);
                reply(201, "")
            }
            ("POST", path) if file_of(path).is_some() => {
                let name = file_of(path).unwrap();
                if !b.files.contains_key(&name) {
                    return reply(404, r#"{"title":"Not Found"}"#);
                }
                b.job = Some(name);
                b.state = "PRINTING".into();
                reply(204, "")
            }
            ("DELETE", path) if file_of(path).is_some() => {
                b.files.remove(&file_of(path).unwrap());
                reply(204, "")
            }
            _ => reply(404, r#"{"title":"Not Found"}"#),
        }
    });
    (port, board)
}

#[test]
fn prusalink_logs_in_and_sends_by_put() {
    let (port, board) = prusalink_printer();
    let mut printer = Printer::new("SL1S", Kind::PrusaLink, &here(port));
    printer.password = "secretpw".into();
    let mut link = open(&printer).unwrap();
    let s = link.poll().unwrap();
    assert_eq!(s.state, State::Idle);
    assert!(s.details.iter().any(|(k, v)| k == "UV LED" && v == "42 °C"));
    assert!(
        s.details
            .iter()
            .any(|(k, v)| k == "Server" && v == "PrusaLink 2.1.2")
    );
    let data = sample(400_000);
    let path = temp_file("my part.sl1s", &data);
    let mut most = 0;
    link.send(&path, "my part.sl1s", &mut |done, _| {
        most = done;
        true
    })
    .unwrap();
    assert_eq!(most, 400_000);
    assert_eq!(board.lock().unwrap().files["my part.sl1s"], data);
    assert!(
        board.lock().unwrap().probes >= 2,
        "the login is fresh before the upload"
    );
    link.start("my part.sl1s").unwrap();
    let s = link.poll().unwrap();
    assert_eq!(
        (s.state, s.file.as_deref(), s.progress),
        (State::Printing, Some("my part.sl1s"), Some(0.25))
    );
    assert_eq!(s.remaining, Some(Duration::from_secs(600)));
    link.pause().unwrap();
    assert_eq!(link.poll().unwrap().state, State::Paused);
    link.resume().unwrap();
    link.stop().unwrap();
    assert_eq!(link.poll().unwrap().state, State::Stopped);
    let files = link.files().unwrap();
    assert_eq!(
        (files[0].name.as_str(), files[0].size),
        ("my part.sl1s", Some(400_000))
    );
    link.delete(&files[0]).unwrap();
    assert!(link.files().unwrap().is_empty());

    printer.password = "wrong".into();
    let err = open(&printer).err().unwrap();
    assert!(err.contains("Login refused"), "{err}");
}

#[test]
fn identify_finds_prusalink_by_trying() {
    let (port, _) = prusalink_printer();
    let found = identify(&here(port), "maker", "secretpw").unwrap();
    assert_eq!(found.kind, Kind::PrusaLink);
    assert!(found.about.contains("PrusaLink"));
}

// ---------------------------------------------------------------------------
// NanoDLP

#[derive(Default)]
struct Nano {
    plates: Vec<(u64, String, Vec<u8>)>,
    printing: Option<u64>,
    paused: bool,
}

fn nanodlp_printer() -> (u16, Arc<Mutex<Nano>>) {
    let board = Arc::new(Mutex::new(Nano::default()));
    let shared = Arc::clone(&board);
    let port = http_server(move |r| {
        if r.header("authorization") != Some("Bearer t0ken") {
            return reply(401, "{}");
        }
        let mut b = shared.lock().unwrap();
        let path = r.path.clone();
        if r.method == "POST" && path == "/plate/add" {
            let parts = multipart(&r.body, r.header("content-type").unwrap());
            let name = parts
                .iter()
                .find(|p| p.0 == "name")
                .map(|p| String::from_utf8_lossy(&p.2).into_owned());
            let file = parts.iter().find(|p| p.0 == "file").unwrap();
            assert_eq!(file.1.as_deref(), Some("ring.nanodlp"));
            let id = b.plates.len() as u64 + 3;
            b.plates.push((id, name.unwrap(), file.2.clone()));
            return Response {
                status: 200,
                headers: vec![("Content-Type".into(), "text/html".into())],
                body: b"<html>added</html>".to_vec(),
            };
        }
        if path == "/status" {
            let (printing, layer) = match b.printing {
                Some(_) => (true, 50),
                None => (false, 0),
            };
            let name = b
                .printing
                .and_then(|id| b.plates.iter().find(|p| p.0 == id))
                .map(|p| p.1.clone());
            return reply(
                200,
                &json!({"Printing": printing, "Paused": b.paused, "LayerID": layer,
                "LayersCount": 200, "Path": name, "Version": "2.5.1"})
                .to_string(),
            );
        }
        if path == "/plates/list/json" {
            let list: Vec<Value> = b
                .plates
                .iter()
                .map(|p| json!({"PlateID": p.0, "Path": p.1}))
                .collect();
            return reply(200, &Value::Array(list).to_string());
        }
        if let Some(id) = path.strip_prefix("/printer/start/") {
            b.printing = Some(id.parse().unwrap());
            return reply(200, "{}");
        }
        if let Some(id) = path.strip_prefix("/plate/delete/") {
            let id: u64 = id.parse().unwrap();
            b.plates.retain(|p| p.0 != id);
            return reply(200, "{}");
        }
        match path.as_str() {
            "/printer/pause" => b.paused = true,
            "/printer/unpause" => b.paused = false,
            "/printer/stop" => b.printing = None,
            _ => return reply(404, "{}"),
        }
        reply(200, "{}")
    });
    (port, board)
}

#[test]
fn nanodlp_makes_plates_and_prints_them_by_number() {
    let (port, board) = nanodlp_printer();
    let mut printer = Printer::new("Pi", Kind::NanoDlp, &here(port));
    printer.password = "t0ken".into();
    let mut link = open(&printer).unwrap();
    assert_eq!(link.poll().unwrap().state, State::Idle);
    let data = sample(90_000);
    let path = temp_file("ring.nanodlp", &data);
    link.send(&path, "ring.nanodlp", &mut |_, _| true).unwrap();
    assert_eq!(board.lock().unwrap().plates[0].2, data);
    assert_eq!(link.sent_as("ring.nanodlp"), "3");
    link.start(&link.sent_as("ring.nanodlp")).unwrap();
    let s = link.poll().unwrap();
    assert_eq!(
        (s.state, s.layer, s.file.as_deref()),
        (State::Printing, Some((50, 200)), Some("ring"))
    );
    link.pause().unwrap();
    assert_eq!(link.poll().unwrap().state, State::Paused);
    link.resume().unwrap();
    link.stop().unwrap();
    // By name, too.
    link.start("ring.nanodlp").unwrap();
    assert_eq!(board.lock().unwrap().printing, Some(3));
    let plates = link.files().unwrap();
    assert_eq!(
        (plates[0].name.as_str(), plates[0].id.as_str()),
        ("ring", "3")
    );
    link.delete(&plates[0]).unwrap();
    assert!(link.files().unwrap().is_empty());

    printer.password = "wrong".into();
    let mut link = open(&printer).unwrap();
    assert!(link.poll().unwrap_err().contains("token"));
}

#[test]
fn identify_finds_nanodlp_after_prusalink_says_no() {
    let (port, _) = nanodlp_printer();
    let found = identify(&here(port), "", "t0ken").unwrap();
    assert_eq!(found.kind, Kind::NanoDlp);
}
