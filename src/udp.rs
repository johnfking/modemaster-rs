//! The WSJT-X UDP protocol (NetworkMessage.hpp), so that GridTracker2 and the
//! like see this program as they see WSJT-X.

use std::net::{IpAddr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant};

pub const ID: &str = "modemaster-rs";
const MAGIC: u32 = 0xadbc_cbda;
const SCHEMA: u32 = 2;
const HEARTBEAT_EVERY: Duration = Duration::from_secs(15);

const HEARTBEAT: u32 = 0;
const STATUS: u32 = 1;
const DECODE: u32 = 2;
const REPLY: u32 = 4;
const QSO_LOGGED: u32 = 5;
const CLOSE: u32 = 6;
const HALT_TX: u32 = 8;
const LOGGED_ADIF: u32 = 12;

/// Builds one datagram in Qt's big-endian stream format.
struct Writer(Vec<u8>);

impl Writer {
    fn new(kind: u32) -> Self {
        let mut w = Writer(Vec::new());
        w.u32(MAGIC).u32(SCHEMA).u32(kind).text(ID);
        w
    }
    fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }
    fn flag(&mut self, v: bool) -> &mut Self {
        self.u8(u8::from(v))
    }
    fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend(v.to_be_bytes());
        self
    }
    fn u64(&mut self, v: u64) -> &mut Self {
        self.0.extend(v.to_be_bytes());
        self
    }
    fn f64(&mut self, v: f64) -> &mut Self {
        self.u64(v.to_bits())
    }
    fn text(&mut self, v: &str) -> &mut Self {
        self.u32(v.len() as u32);
        self.0.extend(v.as_bytes());
        self
    }
    /// A UTC QDateTime from Unix seconds: Julian day, milliseconds, time spec.
    fn time(&mut self, unix: u64) -> &mut Self {
        self.u64(unix / 86_400 + 2_440_588).u32((unix % 86_400) as u32 * 1000).u8(1)
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = (self.0.get(..n)?, self.0.get(n..)?);
        self.0 = rest;
        Some(head)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.take(4)?.try_into().ok()?))
    }
    fn text(&mut self) -> Option<String> {
        match self.u32()? {
            u32::MAX => Some(String::new()),
            n => Some(String::from_utf8_lossy(self.take(n as usize)?).into_owned()),
        }
    }
}

/// What another program asked of us.
#[derive(Debug, PartialEq)]
pub enum Request {
    /// The operator clicked a decode: its time of day in ms, and its text.
    Reply { time_ms: u32, text: String },
    /// Stop transmitting; with `after_current`, let the present message finish.
    Halt { after_current: bool },
}

fn request(datagram: &[u8]) -> Option<Request> {
    let mut r = Reader(datagram);
    if r.u32()? != MAGIC {
        return None;
    }
    let _schema = r.u32()?;
    let kind = r.u32()?;
    if r.text()? != ID {
        return None;
    }
    match kind {
        REPLY => {
            let time_ms = r.u32()?;
            r.take(4 + 8 + 4)?; // snr, delta time, delta frequency
            r.text()?; // mode
            Some(Request::Reply { time_ms, text: r.text()? })
        }
        HALT_TX => Some(Request::Halt { after_current: r.u8()? != 0 }),
        _ => None,
    }
}

#[derive(Default, Clone, PartialEq)]
pub struct Status {
    pub dial_hz: u64,
    pub mode: &'static str,
    pub dx_call: String,
    pub dx_grid: String,
    pub report: String,
    pub tx_enabled: bool,
    pub transmitting: bool,
    pub tx_hz: u32,
    pub my_call: String,
    pub my_grid: String,
    pub tx_message: String,
}

pub struct Logged<'a> {
    pub call: &'a str,
    pub grid: &'a str,
    pub hz: u64,
    pub mode: &'a str,
    pub sent: String,
    pub received: String,
    pub started: u64,
    pub ended: u64,
    pub my_call: &'a str,
    pub my_grid: &'a str,
    /// The ADIF record as written to the log.
    pub adif: &'a str,
}

pub struct Udp {
    socket: UdpSocket,
    server: SocketAddr,
    heartbeat: Option<Instant>,
    status: Status,
}

impl Udp {
    /// `server` is `host:port`, where GridTracker2 listens.
    pub fn open(server: &str) -> Result<Self, String> {
        let fail = |e: std::io::Error| format!("UDP {server}: {e}");
        let server = server.to_socket_addrs().map_err(fail)?.find(SocketAddr::is_ipv4).ok_or_else(|| format!("UDP {server}: no address"))?;
        let local = if server.ip().is_loopback() { "127.0.0.1:0" } else { "0.0.0.0:0" };
        let socket = UdpSocket::bind(local).map_err(fail)?;
        socket.set_nonblocking(true).map_err(fail)?;
        Ok(Self { socket, server, heartbeat: None, status: Status::default() })
    }

    fn send(&self, w: &Writer) {
        // Nobody listening is normal.
        let _ = self.socket.send_to(&w.0, self.server);
    }

    /// Send a heartbeat when due, and the status when it has changed or with a heartbeat.
    pub fn update(&mut self, status: Status) {
        let due = self.heartbeat.is_none_or(|t| t.elapsed() >= HEARTBEAT_EVERY);
        if due {
            let mut w = Writer::new(HEARTBEAT);
            w.u32(3).text(env!("CARGO_PKG_VERSION")).text("");
            self.send(&w);
            self.heartbeat = Some(Instant::now());
        }
        if due || status != self.status {
            let s = &status;
            let mut w = Writer::new(STATUS);
            w.u64(s.dial_hz).text(s.mode).text(&s.dx_call).text(&s.report).text(s.mode);
            w.flag(s.tx_enabled).flag(s.transmitting).flag(false);
            w.u32(s.tx_hz).u32(s.tx_hz).text(&s.my_call).text(&s.my_grid).text(&s.dx_grid);
            // Watchdog, sub-mode, fast mode, special operation, tolerance, period.
            w.flag(false).text("").flag(false).u8(0).u32(u32::MAX).u32(u32::MAX);
            w.text("Default").text(&s.tx_message);
            self.send(&w);
            self.status = status;
        }
    }

    pub fn decode(&self, time_ms: u32, snr: i32, dt: f32, hz: f32, mode: &str, text: &str) {
        let mut w = Writer::new(DECODE);
        let symbol = if mode == "FT4" { "+" } else { "~" };
        w.flag(true).u32(time_ms).u32(snr as u32).f64(f64::from(dt)).u32(hz.round() as u32);
        w.text(symbol).text(text).flag(false).flag(false);
        self.send(&w);
    }

    pub fn logged(&self, q: &Logged) {
        let mut w = Writer::new(QSO_LOGGED);
        w.time(q.ended).text(q.call).text(q.grid).u64(q.hz).text(q.mode).text(&q.sent).text(&q.received);
        w.text("").text("").text(""); // power, comments, name
        w.time(q.started).text("").text(q.my_call).text(q.my_grid);
        w.text("").text("").text(""); // exchanges, propagation mode
        self.send(&w);
        let mut w = Writer::new(LOGGED_ADIF);
        w.text(&format!("\n<adif_ver:5>3.1.0\n<programid:8>{ID}\n<EOH>\n{}", q.adif));
        self.send(&w);
    }

    /// Requests from the configured server, or from this computer.
    pub fn requests(&self) -> Vec<Request> {
        let mut out = Vec::new();
        let mut buffer = [0u8; 4096];
        // A send to a closed port can surface here as an error; skip a few of those.
        for _ in 0..16 {
            match self.socket.recv_from(&mut buffer) {
                Ok((n, from)) => {
                    let trusted = from.ip() == self.server.ip() || matches!(from.ip(), IpAddr::V4(a) if a.is_loopback());
                    if trusted {
                        out.extend(request(&buffer[..n]));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => {}
            }
        }
        out
    }
}

impl Drop for Udp {
    fn drop(&mut self) {
        self.send(&Writer::new(CLOSE));
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// The message type of a datagram we sent.
    pub fn kind(datagram: &[u8]) -> u32 {
        u32::from_be_bytes(datagram[8..12].try_into().unwrap())
    }

    pub fn halt(after_current: bool) -> Vec<u8> {
        let mut w = Writer::new(HALT_TX);
        w.flag(after_current);
        w.0
    }

    pub fn reply(time_ms: u32, text: &str) -> Vec<u8> {
        let mut w = Writer::new(REPLY);
        w.u32(time_ms).u32(-7i32 as u32).f64(0.2).u32(900).text("+").text(text).flag(false).u8(0);
        w.0
    }

    #[test]
    fn writes_the_qt_layout() {
        let mut w = Writer::new(HEARTBEAT);
        w.time(86_400 + 3_661);
        let expect: Vec<u8> = [
            &[0xad, 0xbc, 0xcb, 0xda, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 13][..],
            b"modemaster-rs",
            &2_440_589u64.to_be_bytes(),
            &3_661_000u32.to_be_bytes(),
            &[1],
        ]
        .concat();
        assert_eq!(w.0, expect);
    }

    #[test]
    fn reads_requests_addressed_to_us() {
        assert_eq!(request(&reply(5, "CQ K1ABC FN42")), Some(Request::Reply { time_ms: 5, text: "CQ K1ABC FN42".into() }));
        assert_eq!(request(&halt(true)), Some(Request::Halt { after_current: true }));
        assert_eq!(request(&[1, 2, 3]), None);
        assert_eq!(request(&reply(5, "x")[..20]), None);
    }
}
