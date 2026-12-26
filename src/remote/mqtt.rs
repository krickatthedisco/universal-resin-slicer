//! Just enough of an MQTT 3.1.1 server for one SDCP 1 printer: it connects,
//! subscribes to its request topic, publishes its status, and takes the
//! requests Amber publishes.

use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::time::{Duration, Instant};

const CONNECT: u8 = 1;
const PUBLISH: u8 = 3;
const PUBACK: u8 = 4;
const SUBSCRIBE: u8 = 8;
const UNSUBSCRIBE: u8 = 10;
const PINGREQ: u8 = 12;
const DISCONNECT: u8 = 14;

pub struct Broker {
    listener: TcpListener,
    port: u16,
    stream: Option<TcpStream>,
    buf: Vec<u8>,
    next_id: u16,
}

impl Broker {
    /// Listens on a free port of this computer's address `at`.
    pub fn bind(at: IpAddr) -> Result<Broker, String> {
        let listener = TcpListener::bind((at, 0))
            .map_err(|err| format!("Cannot listen for the printer: {err}"))?;
        let port = listener.local_addr().map_err(|err| err.to_string())?.port();
        listener
            .set_nonblocking(true)
            .map_err(|err| err.to_string())?;
        Ok(Broker {
            listener,
            port,
            stream: None,
            buf: Vec::new(),
            next_id: 0,
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Waits for the printer to connect as `client` and subscribe.
    pub fn accept(&mut self, client: &str, wait: Duration) -> Result<(), String> {
        let end = Instant::now() + wait;
        let stream = loop {
            match self.listener.accept() {
                Ok((stream, _)) => break stream,
                Err(err) if err.kind() == ErrorKind::WouldBlock => {
                    if Instant::now() >= end {
                        return Err("The printer did not connect back to Amber".into());
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(err) => return Err(format!("Cannot take the printer's connection: {err}")),
            }
        };
        stream
            .set_nonblocking(false)
            .map_err(|err| err.to_string())?;
        let _ = stream.set_nodelay(true);
        let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
        self.stream = Some(stream);
        self.buf.clear();
        // CONNECT first.
        let left = end.saturating_duration_since(Instant::now());
        let (kind, body) = self
            .packet(left.max(Duration::from_millis(500)))?
            .ok_or("The printer connected but said nothing")?;
        if kind >> 4 != CONNECT {
            return Err("The printer did not start the conversation as expected".into());
        }
        let id = connect_client(&body).ok_or("The printer's greeting was not understood")?;
        if !client.is_empty() && id != client {
            return Err(format!(
                "A different board ({id}) connected instead of {client}."
            ));
        }
        self.write(&[0x20, 0x02, 0x00, 0x00])?;
        // Then wait for the subscription.
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let Some((kind, body)) = self.packet(left.max(Duration::from_millis(500)))? else {
                return Err("The printer connected but did not subscribe".into());
            };
            if self.handle(kind, &body)?.is_some() {
                continue;
            }
            if kind >> 4 == SUBSCRIBE {
                return Ok(());
            }
        }
    }

    /// Publishes to the printer, at QoS 1 so the packet id is there either
    /// way boards read it.
    pub fn publish(&mut self, topic: &str, payload: &[u8]) -> Result<(), String> {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let mut body = Vec::with_capacity(topic.len() + payload.len() + 4);
        put_str(&mut body, topic);
        body.extend_from_slice(&self.next_id.to_be_bytes());
        body.extend_from_slice(payload);
        let packet = frame((PUBLISH << 4) | 0x02, &body);
        self.write(&packet)
    }

    /// The next message the printer publishes, waiting up to `wait`.
    pub fn read(&mut self, wait: Duration) -> Result<Option<(String, Vec<u8>)>, String> {
        let end = Instant::now() + wait;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let Some((kind, body)) = self.packet(left)? else {
                return Ok(None);
            };
            if let Some(message) = self.handle(kind, &body)? {
                return Ok(Some(message));
            }
            if Instant::now() >= end {
                return Ok(None);
            }
        }
    }

    /// Answers what needs an answer; gives back a published message.
    fn handle(&mut self, kind: u8, body: &[u8]) -> Result<Option<(String, Vec<u8>)>, String> {
        match kind >> 4 {
            PUBLISH => {
                let qos = (kind >> 1) & 3;
                let (topic, mut at) =
                    get_str(body, 0).ok_or("A message from the printer was cut short")?;
                if qos > 0 {
                    let id = body
                        .get(at..at + 2)
                        .ok_or("A message from the printer was cut short")?;
                    let id = [id[0], id[1]];
                    at += 2;
                    let ack = if qos == 1 { 0x40 } else { 0x50 };
                    self.write(&[ack, 0x02, id[0], id[1]])?;
                }
                Ok(Some((topic, body[at..].to_vec())))
            }
            SUBSCRIBE => {
                let id = body.get(..2).ok_or("A subscription was cut short")?;
                let mut granted = Vec::new();
                let mut at = 2;
                while at < body.len() {
                    let Some((_, next)) = get_str(body, at) else {
                        break;
                    };
                    let qos = body.get(next).copied().unwrap_or(0).min(1);
                    granted.push(qos);
                    at = next + 1;
                }
                let mut reply = vec![id[0], id[1]];
                reply.extend(granted);
                let packet = frame(0x90, &reply);
                self.write(&packet)?;
                Ok(None)
            }
            UNSUBSCRIBE => {
                let id = body.get(..2).ok_or("An unsubscription was cut short")?;
                let packet = [0xB0, 0x02, id[0], id[1]];
                self.write(&packet)?;
                Ok(None)
            }
            PINGREQ => {
                self.write(&[0xD0, 0x00])?;
                Ok(None)
            }
            DISCONNECT => {
                self.stream = None;
                Err("The printer disconnected".into())
            }
            PUBACK => Ok(None),
            _ => Ok(None),
        }
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        let stream = self.stream.as_mut().ok_or("The printer is not connected")?;
        stream
            .write_all(bytes)
            .map_err(|err| format!("Lost the printer: {err}"))
    }

    /// The most a packet from a printer may hold. Their messages run to
    /// some kilobytes.
    const MOST_PACKET: usize = 4 << 20;

    /// The next whole packet: its first byte and its body.
    fn packet(&mut self, wait: Duration) -> Result<Option<(u8, Vec<u8>)>, String> {
        let end = Instant::now() + wait;
        loop {
            if let Some((kind, start, len)) = whole(&self.buf) {
                let body = self.buf[start..start + len].to_vec();
                self.buf.drain(..start + len);
                return Ok(Some((kind, body)));
            }
            if self.buf.len() > Self::MOST_PACKET {
                self.stream = None;
                self.buf.clear();
                return Err("The printer sent something Amber does not understand".into());
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            let stream = self.stream.as_mut().ok_or("The printer is not connected")?;
            stream
                .set_read_timeout(Some(left.max(Duration::from_millis(1))))
                .map_err(|err| err.to_string())?;
            let mut chunk = [0u8; 16384];
            match stream.read(&mut chunk) {
                Ok(0) => {
                    self.stream = None;
                    return Err("The printer closed the connection".into());
                }
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    return Ok(None);
                }
                Err(err) => {
                    self.stream = None;
                    return Err(format!("Lost the printer: {err}"));
                }
            }
        }
    }
}

/// Where a whole packet sits in `buf`: first byte, body start, body length.
fn whole(buf: &[u8]) -> Option<(u8, usize, usize)> {
    let kind = *buf.first()?;
    let mut len = 0usize;
    let mut shift = 0;
    let mut at = 1;
    loop {
        let byte = *buf.get(at)?;
        len |= usize::from(byte & 0x7F) << shift;
        at += 1;
        if byte & 0x80 == 0 {
            break;
        }
        shift += 7;
        if shift > 21 {
            return None;
        }
    }
    (buf.len() >= at + len).then_some((kind, at, len))
}

/// A packet: first byte, length, body.
pub fn frame(first: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![first];
    let mut len = body.len();
    loop {
        let mut byte = (len % 128) as u8;
        len /= 128;
        if len > 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if len == 0 {
            break;
        }
    }
    out.extend_from_slice(body);
    out
}

pub fn put_str(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u16).to_be_bytes());
    out.extend_from_slice(s.as_bytes());
}

/// A length-prefixed string at `at`, and where the next field starts.
pub fn get_str(body: &[u8], at: usize) -> Option<(String, usize)> {
    let len = usize::from(u16::from_be_bytes([*body.get(at)?, *body.get(at + 1)?]));
    let bytes = body.get(at + 2..at + 2 + len)?;
    Some((String::from_utf8_lossy(bytes).into_owned(), at + 2 + len))
}

/// The client id in a CONNECT body.
fn connect_client(body: &[u8]) -> Option<String> {
    let (protocol, at) = get_str(body, 0)?;
    if protocol != "MQTT" && protocol != "MQIsdp" {
        return None;
    }
    // Level, flags, keep alive.
    let (id, _) = get_str(body, at + 4)?;
    Some(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths_take_as_many_bytes_as_they_need() {
        for len in [0usize, 5, 127, 128, 300, 16383, 16384, 2_000_000] {
            let body = vec![7u8; len];
            let packet = frame(0x30, &body);
            let (kind, start, got) = whole(&packet).unwrap();
            assert_eq!((kind, got), (0x30, len));
            assert_eq!(start + got, packet.len());
            assert!(whole(&packet[..packet.len() - 1]).is_none() || len == 0);
        }
    }

    #[test]
    fn a_packet_too_big_to_be_true_ends_the_connection() {
        let mut broker = Broker::bind(std::net::Ipv4Addr::LOCALHOST.into()).unwrap();
        let port = broker.port();
        let printer = std::thread::spawn(move || {
            let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
            // A length of 256 MB, then bytes without end.
            let _ = s.write_all(&[0x10, 0xFF, 0xFF, 0xFF, 0x7F]);
            while s.write_all(&[0u8; 65536]).is_ok() {}
        });
        let err = broker.accept("X", Duration::from_secs(20)).unwrap_err();
        assert!(err.contains("does not understand"), "{err}");
        drop(broker);
        printer.join().unwrap();
    }

    #[test]
    fn a_greeting_names_its_client() {
        let mut body = Vec::new();
        put_str(&mut body, "MQTT");
        body.extend_from_slice(&[4, 2, 0, 60]);
        put_str(&mut body, "ABCD1234ABCD1234");
        assert_eq!(connect_client(&body).as_deref(), Some("ABCD1234ABCD1234"));
    }
}
