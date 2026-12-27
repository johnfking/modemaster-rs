//! Reception reports to PSK Reporter (IPFIX over UDP, pskreporter.info/pskdev.html).

use std::collections::HashMap;
use std::net::UdpSocket;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const SERVER: &str = "report.pskreporter.info:4739";
/// No more often than this, unless a packet fills.
const EVERY: Duration = Duration::from_secs(300);
/// A station is reported once per band in this time.
const REPEAT_S: u64 = 3600;
/// Keeps a datagram within one Ethernet frame.
const PER_PACKET: usize = 30;

/// Describes the receiver record: call, locator, software.
const RECEIVER_TEMPLATE: [u8; 36] = [
    0x00, 0x03, 0x00, 0x24, 0x99, 0x92, 0x00, 0x03, 0x00, 0x01, //
    0x80, 0x02, 0xFF, 0xFF, 0x00, 0x00, 0x76, 0x8F, //
    0x80, 0x04, 0xFF, 0xFF, 0x00, 0x00, 0x76, 0x8F, //
    0x80, 0x08, 0xFF, 0xFF, 0x00, 0x00, 0x76, 0x8F, //
    0x00, 0x00,
];

/// Describes a sender record: call, frequency, SNR, mode, source, locator, time.
const SENDER_TEMPLATE: [u8; 60] = [
    0x00, 0x02, 0x00, 0x3C, 0x99, 0x93, 0x00, 0x07, //
    0x80, 0x01, 0xFF, 0xFF, 0x00, 0x00, 0x76, 0x8F, //
    0x80, 0x05, 0x00, 0x04, 0x00, 0x00, 0x76, 0x8F, //
    0x80, 0x06, 0x00, 0x01, 0x00, 0x00, 0x76, 0x8F, //
    0x80, 0x0A, 0xFF, 0xFF, 0x00, 0x00, 0x76, 0x8F, //
    0x80, 0x0B, 0x00, 0x01, 0x00, 0x00, 0x76, 0x8F, //
    0x80, 0x03, 0xFF, 0xFF, 0x00, 0x00, 0x76, 0x8F, //
    0x00, 0x96, 0x00, 0x04,
];

#[derive(Clone, Debug)]
pub struct Spot {
    pub call: String,
    pub grid: String,
    pub hz: u32,
    pub snr: i8,
    pub mode: &'static str,
    /// Unix seconds.
    pub time: u32,
}

fn text(out: &mut Vec<u8>, s: &str) {
    let bytes = &s.as_bytes()[..s.len().min(254)];
    out.push(bytes.len() as u8);
    out.extend(bytes);
}

/// A data set: header, records, padding to four bytes.
fn set(id: u16, records: &[u8]) -> Vec<u8> {
    let length = (4 + records.len()).next_multiple_of(4);
    let mut out = id.to_be_bytes().to_vec();
    out.extend((length as u16).to_be_bytes());
    out.extend(records);
    out.resize(length, 0);
    out
}

struct Header {
    time: u32,
    sequence: u32,
    id: u32,
}

fn datagram(h: Header, my_call: &str, my_grid: &str, spots: &[Spot], templates: bool) -> Vec<u8> {
    let mut out = vec![0x00, 0x0A, 0, 0];
    out.extend(h.time.to_be_bytes());
    out.extend(h.sequence.to_be_bytes());
    out.extend(h.id.to_be_bytes());
    if templates {
        out.extend(RECEIVER_TEMPLATE);
        out.extend(SENDER_TEMPLATE);
    }
    let mut receiver = Vec::new();
    text(&mut receiver, my_call);
    text(&mut receiver, my_grid);
    text(&mut receiver, concat!("modemaster-rs ", env!("CARGO_PKG_VERSION")));
    out.extend(set(0x9992, &receiver));
    let mut records = Vec::new();
    for s in spots {
        text(&mut records, &s.call);
        records.extend(s.hz.to_be_bytes());
        records.push(s.snr as u8);
        text(&mut records, s.mode);
        records.push(1); // taken from a decode automatically
        text(&mut records, &s.grid);
        records.extend(s.time.to_be_bytes());
    }
    out.extend(set(0x9993, &records));
    let length = out.len() as u16;
    out[2..4].copy_from_slice(&length.to_be_bytes());
    out
}

pub struct Reporter {
    server: String,
    socket: Option<UdpSocket>,
    my_call: String,
    my_grid: String,
    waiting: Vec<Spot>,
    /// When each call and MHz was last queued.
    seen: HashMap<(String, u32), u64>,
    id: u32,
    sequence: u32,
    packets: u32,
    templates: Instant,
    due: Instant,
}

/// Enough randomness to stagger timers and tell senders apart.
fn random() -> u32 {
    use std::hash::{BuildHasher, Hasher};
    std::collections::hash_map::RandomState::new().build_hasher().finish() as u32
}

fn next_due() -> Instant {
    Instant::now() + EVERY + Duration::from_secs(u64::from(random() % 30))
}

impl Reporter {
    pub fn new(server: &str, my_call: &str, my_grid: &str) -> Self {
        Self {
            server: server.into(),
            socket: UdpSocket::bind("0.0.0.0:0").ok(),
            my_call: my_call.into(),
            my_grid: my_grid.into(),
            waiting: Vec::new(),
            seen: HashMap::new(),
            id: random(),
            sequence: 0,
            packets: 0,
            templates: Instant::now(),
            due: next_due(),
        }
    }

    pub fn spot(&mut self, spot: Spot) {
        if spot.call == self.my_call {
            return;
        }
        let key = (spot.call.clone(), spot.hz / 1_000_000);
        let now = u64::from(spot.time);
        if self.seen.get(&key).is_some_and(|last| now.saturating_sub(*last) < REPEAT_S) {
            return;
        }
        self.seen.insert(key, now);
        self.waiting.push(spot);
    }

    pub fn waiting(&self) -> usize {
        self.waiting.len()
    }

    /// Send what is waiting, if it is time.
    pub fn tick(&mut self) {
        if self.waiting.len() >= PER_PACKET || (Instant::now() >= self.due && !self.waiting.is_empty()) {
            self.flush();
        }
    }

    fn flush(&mut self) {
        let batch: Vec<Spot> = self.waiting.drain(..self.waiting.len().min(PER_PACKET)).collect();
        self.due = next_due();
        // The templates go in the first three packets, then hourly.
        let templates = self.packets < 3 || self.templates.elapsed() >= Duration::from_secs(3600);
        if templates {
            self.templates = Instant::now();
        }
        let time = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as u32);
        let header = Header { time, sequence: self.sequence, id: self.id };
        let data = datagram(header, &self.my_call, &self.my_grid, &batch, templates);
        self.packets += 1;
        self.sequence = self.sequence.wrapping_add(batch.len() as u32);
        // Looking up the server can block, so send from another thread.
        if let Some(Ok(socket)) = self.socket.as_ref().map(UdpSocket::try_clone) {
            let server = self.server.clone();
            std::thread::spawn(move || drop(socket.send_to(&data, server.as_str())));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spot(call: &str, time: u32) -> Spot {
        Spot { call: call.into(), grid: "EM48".into(), hz: 14_075_500, snr: -12, mode: "FT8", time }
    }

    #[test]
    fn builds_a_well_formed_datagram() {
        let data = datagram(Header { time: 100, sequence: 7, id: 9 }, "K1ABC", "FN42", &[spot("W9XYZ", 90)], true);
        assert_eq!(data[..2], [0, 10]);
        assert_eq!(usize::from(u16::from_be_bytes([data[2], data[3]])), data.len());
        // Every set declares its own length, and they fill the packet exactly.
        let mut at = 16;
        let mut ids = Vec::new();
        while at < data.len() {
            let length = usize::from(u16::from_be_bytes([data[at + 2], data[at + 3]]));
            assert_eq!(length % 4, 0);
            ids.push(u16::from_be_bytes([data[at], data[at + 1]]));
            at += length;
        }
        assert_eq!((at, ids), (data.len(), vec![3, 2, 0x9992, 0x9993]));
        let record = [&[5][..], b"W9XYZ", &14_075_500u32.to_be_bytes(), &[0xF4, 3], b"FT8", &[1, 4], b"EM48", &90u32.to_be_bytes()].concat();
        assert!(data.windows(record.len()).any(|w| w == record));
    }

    #[test]
    fn reports_a_station_once_an_hour_and_never_ourselves() {
        let mut r = Reporter::new("127.0.0.1:9", "K1ABC", "FN42");
        r.spot(spot("W9XYZ", 1000));
        r.spot(spot("W9XYZ", 2000));
        r.spot(spot("K1ABC", 2000));
        assert_eq!(r.waiting(), 1);
        r.spot(spot("W9XYZ", 1000 + 3600));
        assert_eq!(r.waiting(), 2);
        r.tick();
        assert_eq!(r.waiting(), 2, "not before five minutes");
    }
}
