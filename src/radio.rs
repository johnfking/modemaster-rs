//! SmartSDR TCP API (port 4992): follow the transmit slice and key the radio.
//! Power and mode are never changed; the frequency only by band hopping.
//! Parsing adapted from Digi RS.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::mpsc::{self, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Slice {
    pub mhz: f64,
    pub mode: String,
    pub tx: bool,
    /// The receive filter's edges, in Hz from the dial; negative below it.
    pub filter: (i32, i32),
}

impl Slice {
    /// The audio frequencies the receive filter passes.
    pub fn passband(&self) -> Option<(f32, f32)> {
        let (lo, hi) = self.filter;
        if lo == hi {
            return None;
        }
        let (a, b) = (lo.unsigned_abs() as f32, hi.unsigned_abs() as f32);
        // A filter across the dial (AM) reaches down to zero.
        Some(if lo < 0 && hi > 0 { (0.0, a.max(b)) } else { (a.min(b), a.max(b)) })
    }
}

/// The latest transmit readings, each with when it arrived.
#[derive(Clone, Copy, Debug, Default)]
pub struct Meters {
    /// Forward power, watts.
    pub power: Option<(f32, Instant)>,
    pub swr: Option<(f32, Instant)>,
}

/// The radio sends meters from one of these UDP ports; a FLEX-8400 uses 4993.
const METER_SOURCE_PORTS: [u16; 2] = [4991, 4993];

/// The ids of the forward-power and SWR meters in a list of meter definitions,
/// `8.nam=FWDPWR#8.unit=dBm#...`.
fn meter_ids(line: &str) -> (Option<u16>, Option<u16>) {
    let Some((_, list)) = line.split_once("|meter ").or_else(|| line.split_once("|0|meter ")) else { return (None, None) };
    let find = |name: &str| {
        list.split('#').find_map(|item| {
            let (id, rest) = item.split_once('.')?;
            (rest.strip_prefix("nam=") == Some(name)).then(|| id.parse().ok()).flatten()
        })
    };
    (find("FWDPWR"), find("SWR"))
}

/// The (id, raw value) pairs of a VITA-49 meter packet.
fn meter_values(packet: &[u8]) -> impl Iterator<Item = (u16, i16)> + '_ {
    const HEADER: usize = 28;
    let meters = packet.len() > HEADER && packet[14..16] == [0x80, 0x02];
    let payload = if meters { &packet[HEADER..] } else { &[] };
    payload.chunks_exact(4).map(|c| (u16::from_be_bytes([c[0], c[1]]), i16::from_be_bytes([c[2], c[3]])))
}

#[derive(Clone, Debug, Default)]
pub struct State {
    pub meters: Meters,
    pub connected: bool,
    pub error: Option<String>,
    pub slices: BTreeMap<u32, Slice>,
}

impl State {
    pub fn tx_slice(&self) -> Option<&Slice> {
        self.slices.values().find(|s| s.tx)
    }

    /// Why transmitting is not possible, if it is not.
    pub fn refuse_tx(&self) -> Option<String> {
        if !self.connected {
            return Some("radio not connected".into());
        }
        let Some(slice) = self.tx_slice() else { return Some("no transmit slice".into()) };
        if !matches!(slice.mode.as_str(), "DIGU" | "USB") {
            return Some(format!("transmit slice is in {}, not DIGU or USB", slice.mode));
        }
        if crate::log::band_for(slice.mhz).is_none() {
            return Some(format!("{:.4} MHz is outside the amateur bands", slice.mhz));
        }
        None
    }
}

fn apply_status(state: &mut State, line: &str) {
    let Some(body) = line.strip_prefix('S').and_then(|l| l.split_once('|')).map(|x| x.1) else { return };
    let mut words = body.split_whitespace();
    if words.next() != Some("slice") {
        return;
    }
    let Some(index) = words.next().and_then(|w| w.parse::<u32>().ok()) else { return };
    let kv: HashMap<&str, &str> = words.filter_map(|t| t.split_once('=')).collect();
    if kv.get("in_use") == Some(&"0") {
        state.slices.remove(&index);
        return;
    }
    let slice = state.slices.entry(index).or_default();
    if let Some(f) = kv.get("RF_frequency").and_then(|v| v.parse().ok()) {
        slice.mhz = f;
    }
    if let Some(m) = kv.get("mode") {
        slice.mode = m.to_string();
    }
    if let Some(t) = kv.get("tx") {
        slice.tx = *t == "1";
    }
    if let Some(lo) = kv.get("filter_lo").and_then(|v| v.parse().ok()) {
        slice.filter.0 = lo;
    }
    if let Some(hi) = kv.get("filter_hi").and_then(|v| v.parse().ok()) {
        slice.filter.1 = hi;
    }
}

enum Request {
    Key(bool),
    /// Move the transmit slice to this frequency in MHz.
    Tune(f64),
    /// Set the transmit slice's receive filter, Hz from the dial.
    Filter(i32, i32),
    Close,
}

pub struct Radio {
    thread: Option<std::thread::JoinHandle<()>>,
    keys: Sender<Request>,
    state: Arc<Mutex<State>>,
}

impl Radio {
    pub fn connect(address: &str) -> Self {
        let (keys, rx) = mpsc::channel::<Request>();
        let state = Arc::new(Mutex::new(State::default()));
        let shared = state.clone();
        let address = if address.contains(':') { address.to_string() } else { format!("{address}:4992") };
        let thread = std::thread::spawn(move || {
            // Whether we have the radio keyed, kept across reconnects.
            let mut keyed = false;
            while let Err(e) = run(&address, &rx, &shared, &mut keyed) {
                {
                    let mut s = shared.lock().unwrap();
                    *s = State { error: Some(e), ..State::default() };
                }
                // Wait before trying again, discarding stale key requests.
                let retry = Instant::now() + Duration::from_secs(3);
                while Instant::now() < retry {
                    match rx.recv_timeout(Duration::from_millis(100)) {
                        Ok(Request::Close) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
                        _ => {}
                    }
                }
            }
        });
        Self { keys, state, thread: Some(thread) }
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }

    /// Retune the transmit slice. Ignored while we have the radio keyed.
    pub fn tune(&self, mhz: f64) {
        let _ = self.keys.send(Request::Tune(mhz));
    }

    /// Change what the transmit slice receives. Power and mode are untouched.
    pub fn filter(&self, low: i32, high: i32) {
        let _ = self.keys.send(Request::Filter(low, high));
    }

    pub fn keyer(&self) -> Keyer {
        Keyer { keys: self.keys.clone(), state: self.state.clone() }
    }
}

impl Drop for Radio {
    /// Waits for the thread, so that a pending unkey is sent before the program exits.
    fn drop(&mut self) {
        let _ = self.keys.send(Request::Close);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The part of the radio the transmit thread needs.
pub struct Keyer {
    keys: Sender<Request>,
    state: Arc<Mutex<State>>,
}

impl Keyer {
    pub fn key(&self, on: bool) -> Result<(), String> {
        if on {
            let mut state = self.state.lock().unwrap();
            if let Some(why) = state.refuse_tx() {
                return Err(why);
            }
            state.error = None;
        }
        self.keys.send(Request::Key(on)).map_err(|_| "radio link closed".to_string())
    }

    /// Set if the radio rejected a command or the link dropped.
    pub fn error(&self) -> Option<String> {
        self.state.lock().unwrap().error.clone()
    }
}

fn run(address: &str, keys: &mpsc::Receiver<Request>, state: &Mutex<State>, keyed: &mut bool) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("radio {address}: {e}");
    let target = address.to_socket_addrs().map_err(fail)?.next().ok_or_else(|| format!("bad radio address {address}"))?;
    let socket = TcpStream::connect_timeout(&target, Duration::from_secs(3)).map_err(fail)?;
    socket.set_read_timeout(Some(Duration::from_millis(20))).map_err(fail)?;
    socket.set_nodelay(true).map_err(fail)?;
    let mut writer = socket.try_clone().map_err(fail)?;
    let mut reader = BufReader::new(socket);
    let mut seq = 0u32;
    let mut send = |command: &str| -> Result<u32, String> {
        seq += 1;
        writer.write_all(format!("C{seq}|{command}\n").as_bytes()).map_err(fail)?;
        Ok(seq)
    };
    send("client program modemaster-rs")?;
    let udp = UdpSocket::bind("0.0.0.0:0").map_err(fail)?;
    udp.set_nonblocking(true).map_err(fail)?;
    send(&format!("client udpport {}", udp.local_addr().map_err(fail)?.port()))?;
    send("meter list")?;
    let (mut power_id, mut swr_id) = (None, None);
    // Commands whose failure the operator needs to know about.
    let mut watched: HashMap<u32, &str> = HashMap::new();
    // The link dropped while we were transmitting: make sure it is unkeyed.
    if *keyed {
        send("xmit 0")?;
        *keyed = false;
    }
    let mut subscribed: Option<Instant> = None;
    let mut line = Vec::new();
    loop {
        // SmartSDR 4.x does not push frequency changes, so ask again now and then.
        if subscribed.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
            send("sub slice all")?;
            subscribed = Some(Instant::now());
            // Lets the meter packets back through the firewall.
            for port in METER_SOURCE_PORTS {
                let _ = udp.send_to(&[0], (target.ip(), port));
            }
        }
        loop {
            match keys.try_recv() {
                Ok(Request::Key(true)) => {
                    send("transmit set dax=1")?;
                    *keyed = true;
                    watched.insert(send("xmit 1")?, "key");
                }
                Ok(Request::Key(false)) => {
                    watched.insert(send("xmit 0")?, "unkey");
                    *keyed = false;
                }
                Ok(Request::Tune(mhz)) => {
                    let index = state.lock().unwrap().slices.iter().find(|(_, s)| s.tx).map(|(i, _)| *i);
                    if let Some(index) = index.filter(|_| !*keyed) {
                        watched.insert(send(&format!("slice tune {index} {mhz:.6}"))?, "tune");
                        subscribed = None;
                    }
                }
                Ok(Request::Filter(low, high)) => {
                    let mut s = state.lock().unwrap();
                    if let Some((index, slice)) = s.slices.iter_mut().find(|(_, s)| s.tx) {
                        watched.insert(send(&format!("filt {index} {low} {high}"))?, "filter");
                        // Shown at once, so that it is not mistaken for the old one.
                        slice.filter = (low, high);
                        subscribed = None;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Ok(Request::Close) | Err(TryRecvError::Disconnected) => {
                    if *keyed {
                        watched.insert(send("xmit 0")?, "unkey");
                    }
                    // Closing with status lines still unread resets the connection, and the
                    // radio can then lose the unkey, or a filter being put back. Read
                    // until it has answered.
                    let limit = Instant::now() + Duration::from_secs(1);
                    while watched.values().any(|w| matches!(*w, "unkey" | "filter")) && Instant::now() < limit {
                        line.clear();
                        match reader.read_until(b'\n', &mut line) {
                            Ok(0) => break,
                            Ok(_) => {
                                let text = String::from_utf8_lossy(&line);
                                if let Some((n, _)) = text.strip_prefix('R').and_then(|r| r.split_once('|')) {
                                    n.parse().ok().and_then(|n: u32| watched.remove(&n));
                                }
                            }
                            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                            Err(_) => break,
                        }
                    }
                    return Ok(());
                }
            }
        }
        let mut packet = [0u8; 2048];
        while let Ok((n, from)) = udp.recv_from(&mut packet) {
            if from.ip() != target.ip() {
                continue;
            }
            let now = Instant::now();
            let mut s = state.lock().unwrap();
            for (id, raw) in meter_values(&packet[..n]) {
                // Both are fixed point with 7 fraction bits; power is in dBm.
                let value = f32::from(raw) / 128.0;
                if Some(id) == power_id {
                    s.meters.power = Some((10f32.powf((value - 30.0) / 10.0), now));
                } else if Some(id) == swr_id {
                    s.meters.swr = Some((value, now));
                }
            }
        }
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => return Err("the radio closed the connection".into()),
            Ok(_) if line.ends_with(b"\n") => {
                let text = String::from_utf8_lossy(&line).trim().to_string();
                line.clear();
                let (power, swr) = meter_ids(&text);
                for (slot, found) in [(&mut power_id, power), (&mut swr_id, swr)] {
                    if let Some(id) = found.filter(|id| *slot != Some(*id)) {
                        *slot = Some(id);
                        send(&format!("sub meter {id}"))?;
                    }
                }
                let mut s = state.lock().unwrap();
                s.connected = true;
                if let Some((n, rest)) = text.strip_prefix('R').and_then(|r| r.split_once('|')) {
                    let code = rest.split('|').next().unwrap_or("0");
                    if let Some(what) = n.parse().ok().and_then(|n| watched.remove(&n)) {
                        if u32::from_str_radix(code, 16) != Ok(0) {
                            s.error = Some(format!("the radio refused to {what} (code {code})"));
                        }
                    }
                } else {
                    apply_status(&mut s, &text);
                }
            }
            Ok(_) => {}
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(e) => return Err(fail(e)),
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::net::TcpListener;

    /// A radio on localhost with one transmit slice; reports every command it gets.
    pub fn fake(mode: &'static str) -> (String, mpsc::Receiver<String>) {
        fake_with_swr(mode, Some(1.2))
    }

    /// As [`fake`], sending meters at 40 W and this SWR while keyed, or no meters.
    pub fn fake_with_swr(mode: &'static str, swr: Option<f32>) -> (String, mpsc::Receiver<String>) {
        use std::sync::atomic::{AtomicBool, Ordering};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            s.write_all(b"V1.4.0.0\nH1\n").unwrap();
            let mut mhz = "14.074000".to_string();
            let keyed = Arc::new(AtomicBool::new(false));
            let mut filter = "filter_lo=100 filter_hi=2900".to_string();
            for line in BufReader::new(s.try_clone().unwrap()).lines().map_while(std::io::Result::ok) {
                let (seq, body) = line.split_once('|').unwrap();
                let reply = if body == "meter list" { "meter 8.num=1#8.nam=FWDPWR#10.num=3#10.nam=SWR#" } else { "" };
                let _ = s.write_all(format!("R{}|0|{reply}\n", &seq[1..]).as_bytes());
                if let (Some(port), Some(swr)) = (body.strip_prefix("client udpport "), swr) {
                    let (port, keyed): (u16, _) = (port.parse().unwrap(), keyed.clone());
                    std::thread::spawn(move || {
                        let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
                        let mut packet = vec![0u8; 28];
                        packet[14..16].copy_from_slice(&[0x80, 0x02]);
                        for (id, value) in [(8u16, 46.0f32), (10, swr)] {
                            packet.extend(id.to_be_bytes());
                            packet.extend(((value * 128.0) as i16).to_be_bytes());
                        }
                        // Ends with the test process.
                        loop {
                            if keyed.load(Ordering::SeqCst) {
                                let _ = udp.send_to(&packet, ("127.0.0.1", port));
                            }
                            std::thread::sleep(Duration::from_millis(50));
                        }
                    });
                }
                if body.starts_with("xmit ") {
                    keyed.store(body == "xmit 1", Ordering::SeqCst);
                }
                if let Some(f) = body.strip_prefix("slice tune 0 ") {
                    mhz = f.to_string();
                }
                if let Some((low, high)) = body.strip_prefix("filt 0 ").and_then(|f| f.split_once(' ')) {
                    filter = format!("filter_lo={low} filter_hi={high}");
                }
                if body == "sub slice all" {
                    let _ = s.write_all(format!("S1|slice 0 in_use=1 RF_frequency={mhz} mode={mode} tx=1 {filter}\n").as_bytes());
                }
                if tx.send(body.to_string()).is_err() {
                    break;
                }
            }
        });
        (address, rx)
    }

    pub fn wait_ready(radio: &Radio) -> State {
        let start = Instant::now();
        while radio.state().tx_slice().is_none() && start.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(10));
        }
        radio.state()
    }

    #[test]
    fn reads_the_receive_filter() {
        let mut state = State::default();
        apply_status(&mut state, "S1|slice 0 in_use=1 RF_frequency=7.074 mode=DIGU tx=1 filter_lo=80 filter_hi=2920");
        assert_eq!(state.slices[&0].passband(), Some((80.0, 2920.0)));
        apply_status(&mut state, "S1|slice 0 filter_lo=-2900 filter_hi=-100");
        assert_eq!(state.slices[&0].passband(), Some((100.0, 2900.0)));
        assert_eq!(Slice::default().passband(), None);
    }

    #[test]
    fn reads_meter_definitions_and_packets() {
        // As a FLEX-8400 lists them.
        let list = "R3|0|meter 1.src=COD-#1.num=1#1.nam=MICPEAK#8.src=TX-#8.nam=FWDPWR#8.unit=dBm#9.nam=REFPWR#10.nam=SWR#";
        assert_eq!(meter_ids(list), (Some(8), Some(10)));
        assert_eq!(meter_ids("S1|slice 0 in_use=1"), (None, None));
        let mut packet = vec![0u8; 28];
        packet[14..16].copy_from_slice(&[0x80, 0x02]);
        packet.extend([0, 10, 0x01, 0x80]);
        assert_eq!(meter_values(&packet).collect::<Vec<_>>(), [(10, 384)]);
        packet[15] = 3;
        assert_eq!(meter_values(&packet).count(), 0);
    }

    #[test]
    fn follows_the_transmit_slice() {
        let (address, _commands) = fake("DIGU");
        let radio = Radio::connect(&address);
        let state = wait_ready(&radio);
        assert_eq!(state.tx_slice().map(|s| (s.mhz, s.mode.as_str())), Some((14.074, "DIGU")));
        assert_eq!(state.refuse_tx(), None);
    }

    #[test]
    fn closing_while_keyed_unkeys_before_returning() {
        let (address, commands) = fake("DIGU");
        let radio = Radio::connect(&address);
        wait_ready(&radio);
        radio.keyer().key(true).unwrap();
        drop(radio);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(commands.try_iter().filter(|c| c.starts_with("xmit")).collect::<Vec<_>>(), ["xmit 1", "xmit 0"]);
    }

    #[test]
    fn will_not_key_a_cw_slice() {
        let (address, commands) = fake("CW");
        let radio = Radio::connect(&address);
        wait_ready(&radio);
        assert!(radio.keyer().key(true).unwrap_err().contains("CW"));
        std::thread::sleep(Duration::from_millis(100));
        assert!(commands.try_iter().all(|c| c != "xmit 1"));
    }
}
