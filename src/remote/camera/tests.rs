use super::h264::Pictures;
use super::rtp::{self, AccessUnit, Depacketizer};
use super::rtsp::{self, Message};
use super::*;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};

/// A white 24-pixel box moving 6 pixels a frame across blue, 160 by 120,
/// 20 frames, a key frame every 10.
const BASELINE: &[u8] = include_bytes!("testdata/baseline.h264");
/// The same in the High profile, with B-frames.
const HIGH_B: &[u8] = include_bytes!("testdata/high_b.h264");

/// NAL units of an Annex B stream, without start codes.
fn nals(stream: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut start = None;
    let mut i = 0;
    while i + 3 <= stream.len() {
        if stream[i..i + 3] == [0, 0, 1] {
            if let Some(s) = start {
                let mut end = i;
                while end > s && stream[end - 1] == 0 {
                    end -= 1;
                }
                out.push(&stream[s..end]);
            }
            i += 3;
            start = Some(i);
        } else {
            i += 1;
        }
    }
    if let Some(s) = start {
        out.push(&stream[s..]);
    }
    out
}

/// The clip as pictures, each with the SPS, PPS and SEI before it.
fn pictures(stream: &[u8]) -> Vec<Vec<&[u8]>> {
    let mut out = Vec::new();
    let mut current = Vec::new();
    for nal in nals(stream) {
        let kind = nal[0] & 0x1F;
        current.push(nal);
        if kind == 1 || kind == 5 {
            out.push(std::mem::take(&mut current));
        }
    }
    out
}

fn unit(nals: &[&[u8]]) -> AccessUnit {
    AccessUnit {
        nals: nals.iter().map(|n| n.to_vec()).collect(),
        damaged: false,
        gap_before: false,
    }
}

/// Which frame of the clip a picture is, from where the box is.
fn frame_number(frame: &Frame) -> Option<usize> {
    let (mut sum, mut count) = (0.0f32, 0);
    for y in 0..frame.height {
        for x in 0..frame.width {
            let px = &frame.rgba[(y * frame.width + x) * 4..][..3];
            if px.iter().all(|&c| c > 180) {
                sum += x as f32;
                count += 1;
            }
        }
    }
    if count < 300 {
        return None;
    }
    let centre = sum / count as f32;
    // Frame n's box spans x = 6n + 10 to 6n + 33.
    let n = ((centre - 21.5) / 6.0).round();
    ((0.0..20.0).contains(&n) && (centre - (6.0 * n + 21.5)).abs() < 1.5).then_some(n as usize)
}

fn decode_clip(clip: &[u8]) -> Vec<usize> {
    let mut p = Pictures::new(&[]);
    let mut frames = Vec::new();
    for picture in pictures(clip) {
        p.push(&unit(&picture), &mut frames).unwrap();
    }
    p.flush(&mut frames);
    frames
        .iter()
        .map(|f| frame_number(f).expect("a box in every frame"))
        .collect()
}

#[test]
fn clips_decode_in_the_order_they_show() {
    assert_eq!(decode_clip(BASELINE), (0..20).collect::<Vec<_>>());
    // B-frames come out of order. A few are lost while the depth is
    // learnt; every one shown is in order.
    let high = decode_clip(HIGH_B);
    assert!(high.len() >= 17, "{high:?}");
    assert!(high.windows(2).all(|w| w[0] < w[1]), "{high:?}");
}

#[test]
fn colours_come_out_right() {
    // Mid grey and the clip's blue, as BT.601 limited range has them.
    let f = h264::to_rgba(2, 2, &[126; 4], &[128], &[128]);
    assert!(
        f.rgba[..3].iter().all(|&c| (126..=130).contains(&c)),
        "{:?}",
        &f.rgba[..4]
    );
    let blue = h264::to_rgba(2, 2, &[60; 4], &[163], &[108]);
    let (r, g, b) = (blue.rgba[0], blue.rgba[1], blue.rgba[2]);
    assert!(b > g && g > r && b > 100, "{r} {g} {b}");
}

#[test]
fn pictures_wait_for_a_key_frame_after_a_loss() {
    let clip = pictures(BASELINE);
    let mut p = Pictures::new(&[]);
    let mut frames = Vec::new();
    for (i, picture) in clip.iter().enumerate() {
        let mut au = unit(picture);
        au.damaged = i == 3;
        p.push(&au, &mut frames).unwrap();
    }
    let shown: Vec<usize> = frames.iter().filter_map(frame_number).collect();
    // 0 to 2, then nothing until the key frame at 10.
    assert_eq!(shown, [0, 1, 2, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19]);
    assert_eq!(p.skipped, 7);

    // A fresh start at the second key frame, with the parameter sets only
    // in the description, as many cameras do it.
    let sets: Vec<Vec<u8>> = clip[0][..2].iter().map(|n| n.to_vec()).collect();
    assert_eq!(sets[0][0] & 0x1F, 7);
    let mut p = Pictures::new(&sets);
    let mut frames = Vec::new();
    for picture in &clip[10..] {
        let slices: Vec<&[u8]> = picture
            .iter()
            .copied()
            .filter(|n| n[0] & 0x1F != 7 && n[0] & 0x1F != 8)
            .collect();
        p.push(&unit(&slices), &mut frames).unwrap();
    }
    let shown: Vec<usize> = frames.iter().filter_map(frame_number).collect();
    assert_eq!(shown, (10..20).collect::<Vec<_>>());
}

#[test]
fn rtp_headers_are_read_past_their_extras() {
    let mut p = rtp::packet(7, 9000, true, &[0x65, 1, 2, 3]);
    let (h, payload) = rtp::parse(&p).unwrap();
    assert_eq!(
        (h.sequence, h.timestamp, h.marker, h.payload_type),
        (7, 9000, true, 96)
    );
    assert_eq!(payload, [0x65, 1, 2, 3]);
    // One contributing source, a one-word extension, and two bytes of padding.
    p[0] |= 0x20 | 0x10 | 1;
    let mut extra = vec![9, 9, 9, 9, 0xBE, 0xDE, 0, 1, 1, 2, 3, 4];
    extra.extend_from_slice(&p[12..]);
    extra.extend_from_slice(&[0, 2]);
    p.truncate(12);
    p.extend_from_slice(&extra);
    let (_, payload) = rtp::parse(&p).unwrap();
    assert_eq!(payload, [0x65, 1, 2, 3]);
    assert!(rtp::parse(&[0x40; 12]).is_none(), "version 1");
    assert!(rtp::parse(&[0x80; 8]).is_none(), "too short");
}

#[test]
fn nal_units_come_back_whole_from_packets() {
    let clip = pictures(BASELINE);
    let mut d = Depacketizer::default();
    let mut out = Vec::new();
    let mut seq = 100u16;
    for (i, picture) in clip.iter().enumerate() {
        let payloads = rtp::packetize(picture, 40);
        assert!(i > 0 || payloads.len() > 2, "fragments and aggregates both");
        for (k, payload) in payloads.iter().enumerate() {
            let p = rtp::packet(seq, i as u32 * 9000, k + 1 == payloads.len(), payload);
            let (h, body) = rtp::parse(&p).unwrap();
            d.push(h, body, &mut out);
            seq = seq.wrapping_add(1);
        }
    }
    assert_eq!(out.len(), clip.len());
    for (au, picture) in out.iter().zip(&clip) {
        assert!(!au.damaged);
        assert_eq!(
            au.nals,
            picture.iter().map(|n| n.to_vec()).collect::<Vec<_>>()
        );
    }
    assert!(out[0].key() && !out[1].key());
}

#[test]
fn a_lost_packet_spoils_only_its_picture() {
    let clip = pictures(BASELINE);
    let mut d = Depacketizer::default();
    let mut out = Vec::new();
    let mut seq = 0u16;
    for (i, picture) in clip.iter().enumerate().take(6) {
        // P-frames here are 13 to 19 bytes: small packets split them.
        let payloads = rtp::packetize(picture, 6);
        assert!(payloads.len() > 2);
        for (k, payload) in payloads.iter().enumerate() {
            let last = k + 1 == payloads.len();
            seq = seq.wrapping_add(1);
            // Picture 2 loses a middle packet; picture 4 loses its last one,
            // marker and all.
            if (i == 2 && k == 1) || (i == 4 && last) {
                continue;
            }
            let p = rtp::packet(seq, i as u32 * 9000, last, payload);
            let (h, body) = rtp::parse(&p).unwrap();
            d.push(h, body, &mut out);
        }
    }
    let damaged: Vec<bool> = out.iter().map(|au| au.damaged).collect();
    assert_eq!(damaged, [false, false, true, false, true, false]);
    let gaps: Vec<bool> = out.iter().map(|au| au.gap_before).collect();
    assert_eq!(gaps, [false, false, false, false, false, true]);
    assert_eq!(d.lost, 2);
}

#[test]
fn descriptions_name_their_video() {
    let sdp = "v=0\r\no=- 1 1 IN IP4 10.0.0.2\r\ns=Cam\r\nt=0 0\r\na=control:*\r\n\
               m=audio 0 RTP/AVP 0\r\na=control:trackID=1\r\n\
               m=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\n\
               a=fmtp:96 packetization-mode=1;profile-level-id=42e01f;sprop-parameter-sets=Z0LAHtkA,aMuMsg==\r\n\
               a=control:trackID=0\r\n";
    let (tracks, aggregate) = rtsp::tracks(sdp, "rtsp://10.0.0.2:554/video/");
    assert_eq!(aggregate, "rtsp://10.0.0.2:554/video/");
    assert_eq!(tracks.len(), 1);
    let t = &tracks[0];
    assert_eq!(t.codec, "H264");
    assert_eq!(t.payload_type, 96);
    assert_eq!(t.control, "rtsp://10.0.0.2:554/video/trackID=0");
    assert_eq!(
        t.parameter_sets,
        [
            vec![0x67, 0x42, 0xC0, 0x1E, 0xD9, 0x00],
            vec![0x68, 0xCB, 0x8C, 0xB2]
        ]
    );

    let h265 = "m=video 0 RTP/AVP 98\r\na=rtpmap:98 H265/90000\r\na=control:rtsp://0.0.0.0/live/track0\r\n";
    let (tracks, _) = rtsp::tracks(h265, "rtsp://cam/live");
    assert_eq!(tracks[0].control, "rtsp://0.0.0.0/live/track0");
    match pick(&tracks) {
        Err(Trouble::Fatal(why)) => assert!(why.contains("H.265"), "{why}"),
        other => panic!("{other:?}"),
    }
    let jpeg = "m=video 0 RTP/AVP 26\r\n";
    let (tracks, _) = rtsp::tracks(jpeg, "rtsp://cam/");
    assert_eq!(tracks[0].codec, "JPEG");
    assert!(matches!(pick(&[]), Err(Trouble::Fatal(_))));
}

#[test]
fn camera_addresses_are_taken_apart() {
    let t = Target::parse("rtsp://admin:p%40ss@192.168.1.50:8554/live/ch0?x=1").unwrap();
    assert_eq!(
        (t.host.as_str(), t.port, t.path.as_str()),
        ("192.168.1.50", 8554, "/live/ch0?x=1")
    );
    assert_eq!((t.user.as_str(), t.password.as_str()), ("admin", "p@ss"));
    assert_eq!(t.uri(), "rtsp://192.168.1.50:8554/live/ch0?x=1");
    let t = Target::parse("RTSP://10.0.0.3").unwrap();
    assert_eq!(
        (t.port, t.path.as_str(), t.uri().as_str()),
        (554, "/", "rtsp://10.0.0.3/")
    );
    let t = Target::parse("http://[fe80::1]:8080?action=stream").unwrap();
    assert_eq!(
        (t.host.as_str(), t.port, t.path.as_str()),
        ("fe80::1", 8080, "/?action=stream")
    );
    assert_eq!(Target::parse("http://cam.local/snap.jpg").unwrap().port, 80);
    assert!(
        Target::parse("https://cam/stream")
            .unwrap_err()
            .contains("plain")
    );
    assert!(Target::parse("cam/stream").is_err());
    assert!(Target::parse("rtmp://cam/live").is_err());
}

#[test]
fn rtsp_messages_are_split_from_the_stream() {
    let mut buf = b"RTSP/1.0 200 OK\r\nCSeq: 4\r\nContent-Length: 3\r\n\r\nabc".to_vec();
    buf.extend_from_slice(&[b'$', 0, 0, 2, 7, 8, b'$', 1, 0]);
    let (m, used) = rtsp::parse_message(&buf).unwrap();
    match m {
        Message::Response(r) => {
            assert_eq!(
                (r.status, r.body.as_slice(), r.header("cseq")),
                (200, &b"abc"[..], Some("4"))
            );
        }
        other => panic!("{other:?}"),
    }
    let (m, used2) = rtsp::parse_message(&buf[used..]).unwrap();
    assert_eq!(m, Message::Data(0, vec![7, 8]));
    // The rest is not all here yet.
    assert!(rtsp::parse_message(&buf[used + used2..]).is_none());
    // Junk is stepped over up to something that could start a message.
    let (m, used) = rtsp::parse_message(b"\x00\x01junk$").unwrap();
    assert_eq!((m, used), (Message::Other, 6));
    // A length no answer has is not waited for, nor does it add up to a
    // small one.
    for length in ["18446744073709551615", "9999999999", "2000000"] {
        let text = format!("RTSP/1.0 200 OK\r\nContent-Length: {length}\r\n\r\nabc");
        let (m, used) = rtsp::parse_message(text.as_bytes()).unwrap();
        assert_eq!((m, used), (Message::Other, text.len()), "{length}");
    }
}

#[test]
fn a_picture_without_an_end_is_given_up_on() {
    let mut d = Depacketizer::default();
    let mut out = Vec::new();
    let mut sequence = 0u16;
    let mut push = |timestamp, marker, payload: &[u8]| {
        sequence = sequence.wrapping_add(1);
        let header = rtp::Header {
            marker,
            payload_type: 96,
            sequence,
            timestamp,
        };
        d.push(header, payload, &mut out);
    };
    let mut piece = vec![0x7Cu8, 0x85];
    piece.resize(60_000, 0);
    push(1, false, &piece);
    piece[1] = 5;
    for _ in 0..1000 {
        push(1, false, &piece);
    }
    // The next picture is whole again.
    push(2, true, &[0x65, 1, 2]);
    assert_eq!(out.len(), 2);
    assert!(out[0].damaged && out[0].nals.is_empty());
    assert!(!out[1].damaged);
    assert_eq!(out[1].nals, vec![vec![0x65, 1, 2]]);
}

#[test]
fn logins_answer_digest_and_basic() {
    let t = Target::parse("rtsp://ann:secret@cam/live").unwrap();
    let mut login = Login::from_target(&t).unwrap();
    assert!(!login.challenge(&["Bearer realm=\"x\""]));
    assert!(login.challenge(&["Basic realm=\"cam\"", "Digest realm=\"cam\", nonce=\"n0\""]));
    let answer = login.header("DESCRIBE", "rtsp://cam/live").unwrap();
    assert!(digest_ok(&answer, "DESCRIBE", "ann", "secret"), "{answer}");
    assert!(login.challenge(&["Basic realm=\"cam\""]));
    assert_eq!(
        login.header("GET", "/").unwrap(),
        format!("Basic {}", crate::remote::base64(b"ann:secret"))
    );
    assert!(Login::from_target(&Target::parse("rtsp://cam/live").unwrap()).is_none());
}

/// Checks a digest answer the way a camera would.
fn digest_ok(header: &str, method: &str, user: &str, password: &str) -> bool {
    use crate::remote::md5_hex;
    let Some(rest) = header.strip_prefix("Digest ") else {
        return false;
    };
    let p: std::collections::HashMap<String, String> =
        crate::remote::http::params(rest).into_iter().collect();
    let get = |k: &str| p.get(k).cloned().unwrap_or_default();
    if get("username") != user {
        return false;
    }
    let ha1 = md5_hex(format!("{user}:{}:{password}", get("realm")).as_bytes());
    let ha2 = md5_hex(format!("{method}:{}", get("uri")).as_bytes());
    let want = if p.contains_key("qop") {
        md5_hex(
            format!(
                "{ha1}:{}:{}:{}:{}:{ha2}",
                get("nonce"),
                get("nc"),
                get("cnonce"),
                get("qop")
            )
            .as_bytes(),
        )
    } else {
        md5_hex(format!("{ha1}:{}:{ha2}", get("nonce")).as_bytes())
    };
    get("response") == want
}

// ---------------------------------------------------------------------------
// A camera on this machine

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Udp {
    Stream,
    Refuse,
    /// Takes the setup, sends nothing: a firewall in the way, as it looks.
    Silent,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tcp {
    Stream,
    Refuse,
    /// Says yes, but names no channels, as some printers do.
    NoChannels,
}

#[derive(Clone, Copy)]
struct Script {
    udp: Udp,
    tcp: Tcp,
    codec: &'static str,
    /// Wants a digest login with this user and password.
    login: Option<(&'static str, &'static str)>,
    describe: u16,
    timeout: u32,
    clip: &'static [u8],
    mtu: usize,
}

impl Default for Script {
    fn default() -> Self {
        Script {
            udp: Udp::Stream,
            tcp: Tcp::Stream,
            codec: "H264",
            login: None,
            describe: 200,
            timeout: 60,
            clip: BASELINE,
            mtu: 60,
        }
    }
}

#[derive(Default, Debug)]
struct Heard {
    connections: usize,
    requests: Vec<String>,
    sessions: usize,
    teardowns: usize,
    keepalives: usize,
    streams: usize,
}

fn rtsp_camera(script: Script) -> (String, Arc<Mutex<Heard>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let heard = Arc::new(Mutex::new(Heard::default()));
    let h = Arc::clone(&heard);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            h.lock().unwrap().connections += 1;
            let h = Arc::clone(&h);
            std::thread::spawn(move || serve_rtsp(stream, script, port, &h));
        }
    });
    (format!("rtsp://127.0.0.1:{port}/video"), heard)
}

fn read_head(stream: &mut TcpStream, buf: &mut Vec<u8>) -> Option<(String, Vec<(String, String)>)> {
    loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..end]).into_owned();
            buf.drain(..end + 4);
            let mut lines = head.split("\r\n");
            let first = lines.next()?.to_string();
            let headers = lines
                .filter_map(|l| l.split_once(':'))
                .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
                .collect();
            return Some((first, headers));
        }
        let mut chunk = [0u8; 4096];
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return None,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
}

fn serve_rtsp(stream: TcpStream, script: Script, port: u16, heard: &Mutex<Heard>) {
    let writer = Arc::new(Mutex::new(stream.try_clone().unwrap()));
    let mut reader = stream;
    let mut buf = Vec::new();
    let playing = Arc::new(AtomicBool::new(false));
    let mut client_port = None;
    let mut over_tcp = false;
    let sets: Vec<&[u8]> = nals(script.clip)
        .into_iter()
        .filter(|n| matches!(n[0] & 0x1F, 7 | 8))
        .collect();
    while let Some((first, headers)) = read_head(&mut reader, &mut buf) {
        let get = |k: &str| {
            headers
                .iter()
                .find(|(h, _)| h == k)
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        let mut parts = first.split(' ');
        let (method, uri) = (
            parts.next().unwrap_or_default().to_string(),
            parts.next().unwrap_or_default().to_string(),
        );
        heard
            .lock()
            .unwrap()
            .requests
            .push(format!("{method} {uri}"));
        let cseq = get("cseq");
        let reply = |status: &str, extra: &str, body: &str| {
            let text = format!(
                "RTSP/1.0 {status}\r\nCSeq: {cseq}\r\n{extra}Content-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let _ = writer.lock().unwrap().write_all(text.as_bytes());
        };
        if let Some((user, password)) = script.login
            && !digest_ok(&get("authorization"), &method, user, password)
        {
            reply(
                "401 Unauthorized",
                "WWW-Authenticate: Digest realm=\"cam\", nonce=\"5eed\"\r\n",
                "",
            );
            continue;
        }
        let session = format!("Session: 81C0FFEE;timeout={}\r\n", script.timeout);
        match method.as_str() {
            "OPTIONS" | "GET_PARAMETER" => {
                if !get("session").is_empty() {
                    heard.lock().unwrap().keepalives += 1;
                }
                reply(
                    "200 OK",
                    "Public: OPTIONS, DESCRIBE, SETUP, PLAY, TEARDOWN, GET_PARAMETER\r\n",
                    "",
                );
            }
            "DESCRIBE" => {
                if script.describe != 200 {
                    reply(&format!("{} Busy", script.describe), "", "");
                    continue;
                }
                let sprops: Vec<String> = sets.iter().map(|n| crate::remote::base64(n)).collect();
                let sdp = format!(
                    "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=Camera\r\nt=0 0\r\na=control:*\r\nm=video 0 RTP/AVP 96\r\na=rtpmap:96 {}/90000\r\na=fmtp:96 packetization-mode=1;sprop-parameter-sets={}\r\na=control:trackID=0\r\n",
                    script.codec,
                    sprops.join(",")
                );
                reply(
                    "200 OK",
                    &format!(
                        "Content-Type: application/sdp\r\nContent-Base: rtsp://0.0.0.0:{port}/video/\r\n"
                    ),
                    &sdp,
                );
            }
            "SETUP" => {
                let transport = get("transport");
                if transport.contains("TCP") {
                    match script.tcp {
                        Tcp::Refuse => reply("461 Unsupported Transport", "", ""),
                        Tcp::NoChannels => {
                            heard.lock().unwrap().sessions += 1;
                            reply(
                                "200 OK",
                                &format!("{session}Transport: RTP/AVP;unicast\r\n"),
                                "",
                            );
                        }
                        Tcp::Stream => {
                            heard.lock().unwrap().sessions += 1;
                            over_tcp = true;
                            reply(
                                "200 OK",
                                &format!(
                                    "{session}Transport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n"
                                ),
                                "",
                            );
                        }
                    }
                } else if script.udp == Udp::Refuse {
                    reply("461 Unsupported Transport", "", "");
                } else {
                    let ports = transport
                        .split(';')
                        .find_map(|p| p.strip_prefix("client_port="))
                        .unwrap_or_default();
                    client_port = ports.split('-').next().and_then(|p| p.parse::<u16>().ok());
                    heard.lock().unwrap().sessions += 1;
                    reply(
                        "200 OK",
                        &format!(
                            "{session}Transport: RTP/AVP;unicast;client_port={ports};server_port=6970-6971\r\n"
                        ),
                        "",
                    );
                }
            }
            "PLAY" => {
                // An empty RTP-Info, as some printers send.
                reply("200 OK", &format!("{session}RTP-Info:\r\n"), "");
                if over_tcp || (script.udp == Udp::Stream && client_port.is_some()) {
                    heard.lock().unwrap().streams += 1;
                    playing.store(true, Ordering::Relaxed);
                    let (playing, writer) = (Arc::clone(&playing), Arc::clone(&writer));
                    let to = (!over_tcp).then(|| client_port.unwrap());
                    std::thread::spawn(move || stream_clip(script, to, &writer, &playing));
                }
            }
            "TEARDOWN" => {
                heard.lock().unwrap().teardowns += 1;
                playing.store(false, Ordering::Relaxed);
                reply("200 OK", "", "");
            }
            _ => reply("501 Not Implemented", "", ""),
        }
    }
    playing.store(false, Ordering::Relaxed);
}

/// Sends the clip again and again, a picture each 10 ms, to a UDP port or
/// interleaved on the connection.
fn stream_clip(script: Script, port: Option<u16>, writer: &Mutex<TcpStream>, playing: &AtomicBool) {
    let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    let clip = pictures(script.clip);
    let mut seq = 1000u16;
    let mut frame = 0u32;
    while playing.load(Ordering::Relaxed) {
        for picture in &clip {
            let payloads = rtp::packetize(picture, script.mtu);
            for (k, payload) in payloads.iter().enumerate() {
                let p = rtp::packet(seq, frame * 9000, k + 1 == payloads.len(), payload);
                seq = seq.wrapping_add(1);
                let sent = match port {
                    Some(port) => udp.send_to(&p, ("127.0.0.1", port)).is_ok(),
                    None => {
                        let mut framed = vec![b'$', 0];
                        framed.extend_from_slice(&(p.len() as u16).to_be_bytes());
                        framed.extend_from_slice(&p);
                        writer.lock().unwrap().write_all(&framed).is_ok()
                    }
                };
                if !sent {
                    return;
                }
            }
            frame += 1;
            std::thread::sleep(Duration::from_millis(10));
            if !playing.load(Ordering::Relaxed) {
                return;
            }
        }
    }
}

fn quick() -> Timing {
    Timing {
        connect: Duration::from_secs(2),
        answer: Duration::from_secs(2),
        first_packet: Duration::from_millis(800),
        stall: Duration::from_secs(2),
        retry: [Duration::from_millis(150), Duration::from_millis(150)],
        attempts: 3,
        healthy: Duration::from_secs(60),
        snapshot: Duration::from_millis(40),
    }
}

struct Watched {
    viewer: Viewer,
    frames: Arc<Mutex<Vec<Frame>>>,
    ended: Arc<AtomicBool>,
}

fn watch(url: &str, timing: Timing) -> Watched {
    let frames = Arc::new(Mutex::new(Vec::new()));
    let ended = Arc::new(AtomicBool::new(false));
    let (f, e) = (Arc::clone(&frames), Arc::clone(&ended));
    let viewer = Viewer::start_with(
        url,
        Arc::new(|| {}),
        Some(Box::new(move || e.store(true, Ordering::Relaxed))),
        Some(Box::new(move |frame: &Frame| {
            f.lock().unwrap().push(frame.clone())
        })),
        timing,
    );
    Watched {
        viewer,
        frames,
        ended,
    }
}

fn wait_for(what: &str, limit: Duration, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + limit;
    while !done() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The frames shown follow the clip: each a step on from the last, or back
/// to the start.
fn in_step(frames: &[Frame]) -> bool {
    let numbers: Vec<usize> = frames.iter().filter_map(frame_number).collect();
    numbers.len() == frames.len()
        && numbers
            .windows(2)
            .all(|w| w[1] == w[0] + 1 || (w[1] == 0 && w[0] == 19))
}

#[test]
fn an_rtsp_camera_plays_over_udp_and_is_told_when_it_ends() {
    let (url, heard) = rtsp_camera(Script::default());
    let mut w = watch(&url, quick());
    wait_for("30 frames", Duration::from_secs(10), || {
        w.frames.lock().unwrap().len() >= 30
    });
    let watching = w.viewer.watching();
    assert_eq!(watching.seeing, Seeing::Playing);
    assert_eq!(watching.way, Some("RTSP over UDP"));
    assert_eq!(watching.size, Some((160, 120)));
    assert!(in_step(&w.frames.lock().unwrap()));
    assert!(!w.ended.load(Ordering::Relaxed));
    assert!(w.viewer.stop_and_wait(Duration::from_secs(5)));
    assert!(w.ended.load(Ordering::Relaxed), "told the printer after");
    let heard = heard.lock().unwrap();
    assert_eq!((heard.sessions, heard.teardowns), (1, 1), "{heard:?}");
    // The camera named itself 0.0.0.0: asked by the address Amber used.
    assert!(
        heard
            .requests
            .iter()
            .any(|r| r.starts_with("SETUP rtsp://127.0.0.1:")),
        "{heard:?}"
    );
    assert_eq!(w.viewer.watching().seeing, Seeing::Stopped);
}

#[test]
fn a_camera_that_refuses_udp_plays_over_tcp() {
    let (url, heard) = rtsp_camera(Script {
        udp: Udp::Refuse,
        clip: HIGH_B,
        ..Script::default()
    });
    let mut w = watch(&url, quick());
    wait_for("20 frames", Duration::from_secs(10), || {
        w.frames.lock().unwrap().len() >= 20
    });
    assert_eq!(w.viewer.watching().way, Some("RTSP over TCP"));
    let numbers: Vec<usize> = w
        .frames
        .lock()
        .unwrap()
        .iter()
        .filter_map(frame_number)
        .collect();
    assert!(numbers.len() >= 20);
    assert!(w.viewer.stop_and_wait(Duration::from_secs(5)));
    let heard = heard.lock().unwrap();
    assert_eq!(
        (heard.sessions, heard.teardowns, heard.connections),
        (1, 1, 1),
        "{heard:?}"
    );
}

#[test]
fn a_silent_udp_stream_is_tried_again_over_tcp() {
    let (url, heard) = rtsp_camera(Script {
        udp: Udp::Silent,
        ..Script::default()
    });
    let mut w = watch(&url, quick());
    wait_for("frames over TCP", Duration::from_secs(10), || {
        w.frames.lock().unwrap().len() >= 10
    });
    assert_eq!(w.viewer.watching().way, Some("RTSP over TCP"));
    assert!(w.viewer.stop_and_wait(Duration::from_secs(5)));
    let heard = heard.lock().unwrap();
    // The silent session was ended before the second try began.
    assert_eq!(
        (heard.connections, heard.sessions, heard.teardowns),
        (2, 2, 2),
        "{heard:?}"
    );
}

#[test]
fn a_camera_that_streams_neither_way_is_given_up_on_at_once() {
    // A TCP answer without channels is ended at once; a refusal leaves
    // nothing to end.
    for (tcp, sessions) in [(Tcp::NoChannels, 1), (Tcp::Refuse, 0)] {
        let (url, heard) = rtsp_camera(Script {
            udp: Udp::Refuse,
            tcp,
            ..Script::default()
        });
        let w = watch(&url, quick());
        wait_for("the viewer to give up", Duration::from_secs(10), || {
            w.viewer.finished()
        });
        match w.viewer.watching().seeing {
            Seeing::Failed(why) => assert!(why.contains("UDP or TCP"), "{why}"),
            other => panic!("{other:?}"),
        }
        let heard = heard.lock().unwrap();
        assert_eq!(
            (heard.connections, heard.sessions, heard.teardowns),
            (1, sessions, sessions),
            "{heard:?}"
        );
        assert!(w.ended.load(Ordering::Relaxed));
    }
}

#[test]
fn cameras_that_want_a_login_get_one() {
    let script = Script {
        login: Some(("ann", "s3cret")),
        ..Script::default()
    };
    let (url, heard) = rtsp_camera(script);
    let with_login = url.replace("rtsp://", "rtsp://ann:s3cret@");
    let mut w = watch(&with_login, quick());
    wait_for("frames", Duration::from_secs(10), || {
        w.frames.lock().unwrap().len() >= 5
    });
    assert!(w.viewer.stop_and_wait(Duration::from_secs(5)));
    assert_eq!(heard.lock().unwrap().teardowns, 1);

    // Without one, it says what to do, once, and does not keep knocking.
    let (url, heard) = rtsp_camera(script);
    let w = watch(&url, quick());
    wait_for("the viewer to give up", Duration::from_secs(10), || {
        w.viewer.finished()
    });
    match w.viewer.watching().seeing {
        Seeing::Failed(why) => assert!(why.contains("user name and password"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(heard.lock().unwrap().connections, 1);
}

#[test]
fn h265_cameras_are_named_and_left_alone() {
    let (url, heard) = rtsp_camera(Script {
        codec: "H265",
        ..Script::default()
    });
    let w = watch(&url, quick());
    wait_for("the viewer to give up", Duration::from_secs(10), || {
        w.viewer.finished()
    });
    match w.viewer.watching().seeing {
        Seeing::Failed(why) => assert!(why.contains("H.265"), "{why}"),
        other => panic!("{other:?}"),
    }
    let heard = heard.lock().unwrap();
    assert_eq!((heard.connections, heard.sessions), (1, 0));
}

#[test]
fn a_busy_camera_is_tried_a_few_times_then_given_up_on() {
    let (url, heard) = rtsp_camera(Script {
        describe: 453,
        ..Script::default()
    });
    let w = watch(&url, quick());
    wait_for("the viewer to give up", Duration::from_secs(10), || {
        w.viewer.finished()
    });
    match w.viewer.watching().seeing {
        Seeing::Failed(why) => assert!(why.contains("busy"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(heard.lock().unwrap().connections, 3);
}

#[test]
fn sessions_are_kept_alive() {
    let (url, heard) = rtsp_camera(Script {
        timeout: 2,
        ..Script::default()
    });
    let mut w = watch(&url, quick());
    wait_for("two keep-alives", Duration::from_secs(10), || {
        heard.lock().unwrap().keepalives >= 2
    });
    assert!(w.viewer.stop_and_wait(Duration::from_secs(5)));
    assert!(in_step(&w.frames.lock().unwrap()));
    assert!(
        heard
            .lock()
            .unwrap()
            .requests
            .iter()
            .any(|r| r.starts_with("GET_PARAMETER"))
    );
}

// ---------------------------------------------------------------------------
// Cameras over HTTP

#[derive(Clone, Copy, PartialEq, Eq)]
enum Http {
    Stream { lengths: bool },
    Snapshot,
    Page,
}

fn jpeg(colour: [u8; 3]) -> Vec<u8> {
    let rgb: Vec<u8> = (0..64 * 48).flat_map(|_| colour).collect();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90)
        .encode(&rgb, 64, 48, image::ExtendedColorType::Rgb8)
        .unwrap();
    out
}

fn http_camera(mode: Http, login: Option<&'static str>) -> (String, Arc<Mutex<usize>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let asked = Arc::new(Mutex::new(0));
    let a = Arc::clone(&asked);
    let pictures = [
        jpeg([200, 30, 30]),
        jpeg([30, 200, 30]),
        jpeg([30, 30, 200]),
    ];
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let a = Arc::clone(&a);
            let pictures = pictures.clone();
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let Some((_, headers)) = read_head(&mut stream, &mut buf) else {
                    return;
                };
                *a.lock().unwrap() += 1;
                if let Some(pair) = login {
                    let want = format!("Basic {}", crate::remote::base64(pair.as_bytes()));
                    if !headers
                        .iter()
                        .any(|(k, v)| k == "authorization" && *v == want)
                    {
                        let _ = stream.write_all(b"HTTP/1.0 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"cam\"\r\n\r\n");
                        return;
                    }
                }
                match mode {
                    Http::Page => {
                        let _ = stream.write_all(
                            b"HTTP/1.0 200 OK\r\nContent-Type: text/html\r\n\r\n<html></html>",
                        );
                    }
                    Http::Snapshot => {
                        let p = &pictures[0];
                        let _ = stream.write_all(format!("HTTP/1.0 200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n", p.len()).as_bytes());
                        let _ = stream.write_all(p);
                    }
                    Http::Stream { lengths } => {
                        let _ = stream.write_all(b"HTTP/1.0 200 OK\r\nContent-Type: multipart/x-mixed-replace; boundary=\"--frame\"\r\n\r\n");
                        for i in 0.. {
                            let p = &pictures[i % 3];
                            let length = if lengths {
                                format!("Content-Length: {}\r\n", p.len())
                            } else {
                                String::new()
                            };
                            let head =
                                format!("--frame\r\nContent-Type: image/jpeg\r\n{length}\r\n");
                            if stream.write_all(head.as_bytes()).is_err()
                                || stream.write_all(p).is_err()
                                || stream.write_all(b"\r\n").is_err()
                            {
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(15));
                        }
                    }
                }
            });
        }
    });
    (format!("http://127.0.0.1:{port}/stream"), asked)
}

fn colour_of(frame: &Frame) -> usize {
    let px = &frame.rgba[(24 * frame.width + 32) * 4..][..3];
    (0..3).max_by_key(|&i| px[i]).unwrap()
}

#[test]
fn motion_jpeg_streams_show() {
    for lengths in [true, false] {
        let (url, _) = http_camera(Http::Stream { lengths }, None);
        let mut w = watch(&url, quick());
        wait_for("pictures", Duration::from_secs(10), || {
            w.frames.lock().unwrap().len() >= 6
        });
        assert_eq!(w.viewer.watching().way, Some("Motion JPEG over HTTP"));
        let colours: Vec<usize> = w.frames.lock().unwrap().iter().map(colour_of).collect();
        assert_eq!(colours[..6], [0, 1, 2, 0, 1, 2], "lengths {lengths}");
        assert_eq!(w.viewer.watching().size, Some((64, 48)));
        assert!(w.viewer.stop_and_wait(Duration::from_secs(5)));
    }
}

#[test]
fn snapshot_addresses_are_asked_again_and_again() {
    let (url, asked) = http_camera(Http::Snapshot, Some("ann:pw"));
    let with_login = url.replace("http://", "http://ann:pw@");
    let mut w = watch(&with_login, quick());
    wait_for("three pictures", Duration::from_secs(10), || {
        w.frames.lock().unwrap().len() >= 3
    });
    assert_eq!(w.viewer.watching().way, Some("Pictures over HTTP"));
    assert!(w.viewer.stop_and_wait(Duration::from_secs(5)));
    // Each picture was asked for, after the first refusal for the login.
    assert!(*asked.lock().unwrap() >= 4);
}

#[test]
fn web_pages_are_not_cameras() {
    let (url, asked) = http_camera(Http::Page, None);
    let w = watch(&url, quick());
    wait_for("the viewer to give up", Duration::from_secs(10), || {
        w.viewer.finished()
    });
    match w.viewer.watching().seeing {
        Seeing::Failed(why) => assert!(why.contains("web page"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(*asked.lock().unwrap(), 1);
    let w = watch("ftp://cam/x", quick());
    wait_for("the viewer to give up", Duration::from_secs(5), || {
        w.viewer.finished()
    });
    assert!(matches!(w.viewer.watching().seeing, Seeing::Failed(_)));
}
