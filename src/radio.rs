//! SmartSDR TCP API (port 4992): follow the transmit slice and key the radio.
//! Power and mode are never changed; the frequency only by band hopping.
//! Parsing adapted from Digi RS.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::mpsc::{self, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Slice {
    pub mhz: f64,
    pub mode: String,
    pub tx: bool,
}

#[derive(Clone, Debug, Default)]
pub struct State {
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
}

enum Request {
    Key(bool),
    /// Move the transmit slice to this frequency in MHz.
    Tune(f64),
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
    send("client program wsjtz-rs")?;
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
                Err(TryRecvError::Empty) => break,
                Ok(Request::Close) | Err(TryRecvError::Disconnected) => {
                    if *keyed {
                        watched.insert(send("xmit 0")?, "unkey");
                    }
                    // Closing with status lines still unread resets the connection, and the
                    // radio can then lose the unkey. Read until it has answered.
                    let limit = Instant::now() + Duration::from_secs(1);
                    while watched.values().any(|w| *w == "unkey") && Instant::now() < limit {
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
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => return Err("the radio closed the connection".into()),
            Ok(_) if line.ends_with(b"\n") => {
                let text = String::from_utf8_lossy(&line).trim().to_string();
                line.clear();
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
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            s.write_all(b"V1.4.0.0\nH1\n").unwrap();
            let mut mhz = "14.074000".to_string();
            for line in BufReader::new(s.try_clone().unwrap()).lines().map_while(std::io::Result::ok) {
                let (seq, body) = line.split_once('|').unwrap();
                let _ = s.write_all(format!("R{}|0|\n", &seq[1..]).as_bytes());
                if let Some(f) = body.strip_prefix("slice tune 0 ") {
                    mhz = f.to_string();
                }
                if body == "sub slice all" {
                    let _ = s.write_all(format!("S1|slice 0 in_use=1 RF_frequency={mhz} mode={mode} tx=1\n").as_bytes());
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
