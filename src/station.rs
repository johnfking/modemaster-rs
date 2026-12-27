//! The running station, on its own thread so that timing does not depend on the
//! window being redrawn. The window sends [`Command`]s and reads the [`View`].

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui;
use mfsk_core::decoder::{ApMode, QsoContext, QsoProgress};
use mfsk_core::prelude::*;

use crate::auto::WANT_POTA;
use crate::pota::{self, Activators};
use crate::audio::{self, Chunk};
use crate::auto::{cq_for_us, is_calling, Auto, Tags, Waiting};
use crate::band::Proto;
use crate::config::Config;
use crate::cty::Cty;
use crate::psk::{self, Reporter, Spot};
use crate::log::{band_for, Contact, Logbook};
use crate::radio::{self, Radio};
use crate::seq::{self, Parsed, Partner, Qso, Step};
use crate::slot::{hhmmss, Slot, SlotBuffer};
use crate::spot;
use crate::spots::{self, Heard, Report};
use crate::tx::{self, Burst, Card, Transmitter};
use crate::udp::{self, Udp};
use crate::watch::States;
use crate::waterfall::Waterfall;
use crate::{clock, log};

/// A watched station is not announced again for this long.
const ALERT_AGAIN: Duration = Duration::from_secs(600);
const NTP_SERVER: &str = "pool.ntp.org";
const NTP_EVERY: Duration = Duration::from_secs(600);
const MAX_LINES: usize = 2000;
/// How long the radio takes to report a new frequency after a band hop.
const RETUNE_GRACE: Duration = Duration::from_secs(5);
/// Readings just after keying are not trusted.
const SWR_SETTLE: Duration = Duration::from_millis(500);
/// How long transmitting may go on with no reading, when the SWR limit is on.
const METER_WAIT: Duration = Duration::from_secs(3);
/// Below this many watts the SWR reading means nothing.
const SWR_MIN_POWER: f32 = 0.5;
/// Decodes considered for the DT check.
const DT_WINDOW: usize = 40;

#[derive(Clone)]
pub struct Line {
    pub start_ms: u64,
    pub snr: f32,
    pub dt: f32,
    pub freq: f32,
    pub text: String,
    /// How the sender compares with the log.
    pub tags: Tags,
    /// Something we sent.
    pub ours: bool,
    pub band: Option<&'static str>,
}

/// A watched station has been heard.
pub struct Alert {
    pub line: Line,
    pub call: String,
    pub reason: String,
}

#[derive(Default)]
pub struct View {
    /// Contacts logged since the program started: call and band.
    pub session: Vec<(String, &'static str)>,
    /// What to say about the latest logging, and whether it worked.
    pub notice: Option<(bool, String)>,
    pub alerts: Vec<Alert>,
    /// State lookups are possible.
    pub has_states: bool,
    pub lines: VecDeque<Line>,
    pub status: String,
    pub error: Option<String>,
    pub silent: bool,
    pub ntp: Option<f64>,
    pub median_dt: Option<f32>,
    pub radio: radio::State,
    /// The message queued for transmit, when transmitting is enabled.
    pub next_tx: Option<String>,
    pub on_air: bool,
    pub log_count: usize,
    pub log_path: PathBuf,
    pub auto_cq: bool,
    pub auto_call: bool,
    /// The stations calling us that are waiting their turn.
    pub queue: Vec<Waiting<Line>>,
    /// The waiting stations are being worked through in turn.
    pub running: bool,
    /// Seconds until the next band hop, when hopping.
    pub hop_in: Option<u64>,
    /// Seconds until the station being worked is given up on.
    pub watchdog_in: Option<u64>,
    /// Entities and continents are known.
    pub has_cty: bool,
    /// The transmit tone in use.
    pub tx_hz: f32,
    /// Not transmitting while the station being worked deals with another.
    pub holding: bool,
    /// The radio's filter is narrowed to the station being worked.
    pub focused: bool,
    /// Who is being worked.
    pub partner: Option<String>,
    /// When work on the partner began: what they sent others before this is
    /// no part of the contact.
    pub partner_since: u64,
    /// Changes whenever a contact is logged.
    pub log_version: u64,
    /// There is a contact that could still be logged by hand.
    pub can_log: bool,
    /// What the last PSK Reporter query found.
    pub spot_status: String,
    /// How the last fetch of park spots went.
    pub pota_status: String,
    /// Highest power and SWR of the present or last transmission.
    pub power: Option<f32>,
    pub swr: Option<f32>,
    pub udp_error: Option<String>,
    /// Spots waiting to go to PSK Reporter.
    pub psk_waiting: usize,
}

pub enum Command {
    Configure(Config),
    CallCq,
    Answer(Line),
    /// Work this station after the current one.
    Queue(Line),
    /// Take a waiting station out of the room.
    Unqueue(String),
    /// Send a waiting station to the back of the line.
    Later(String),
    /// Take the station being worked out altogether and move on.
    Drop,
    /// Move a waiting station to another's place in the line.
    Reorder(String, String),
    /// Move on from the station being worked, keeping it in the room.
    Skip,
    /// Turn Auto CQ and Auto Call on or off.
    Auto { cq: bool, call: bool },
    Hop(bool),
    /// Go to this band's usual frequency for the mode in use.
    Band(&'static str),
    /// Go to this dial frequency in MHz.
    Tune(f64),
    /// Send this message of the exchange, to the station being worked or, with
    /// none, to the sender of this decode.
    Send(Step, Option<Line>),
    /// Log the present or last contact as it stands.
    LogNow,
    /// Where we are listening, Hz of audio.
    Rx(f32),
    /// Narrow the radio's filter to the station being worked, until the
    /// contact ends.
    Focus(bool),
    Halt,
}

enum Input {
    Command(Command),
    /// A slot's decodes, and its power spectrum.
    Decoded(Proto, u64, Vec<Line>, Duration, Vec<f32>),
    /// The window has closed. The decoder holds a sender, so dropping ours is not enough.
    Quit,
}

pub struct Handle {
    input: Sender<Input>,
    pub view: Arc<Mutex<View>>,
    pub waterfall: Arc<Mutex<Waterfall>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Handle {
    pub fn send(&self, command: Command) {
        let _ = self.input.send(Input::Command(command));
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // Halting first, then closing, lets the transmit thread unkey before we exit.
        self.send(Command::Halt);
        let _ = self.input.send(Input::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Milliseconds since midnight UTC, as the UDP protocol gives decode times.
fn day_ms(ms: u64) -> u32 {
    (ms % 86_400_000) as u32
}

fn unix_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

pub fn start(config: Config, ctx: egui::Context) -> Handle {
    let (input, inputs) = mpsc::channel();
    let view = Arc::new(Mutex::new(View::default()));
    let waterfall = Arc::new(Mutex::new(Waterfall::new()));
    let (slots, slot_rx) = mpsc::channel();
    decoder_thread(slot_rx, input.clone());

    // The NTP thread must not keep the station alive, so it stops when its send fails.
    let (ntp_tx, ntp) = mpsc::channel();
    std::thread::spawn(move || {
        while ntp_tx.send(clock::ntp_offset(NTP_SERVER).ok()).is_ok() {
            std::thread::sleep(NTP_EVERY);
        }
    });

    let (shared, wf) = (view.clone(), waterfall.clone());
    let thread = std::thread::spawn(move || {
        let mut station = Station::new(config, shared, wf, slots);
        loop {
            match inputs.recv_timeout(Duration::from_millis(20)) {
                Ok(Input::Command(c)) => station.command(c),
                Ok(Input::Decoded(proto, start, lines, took, spectrum)) => {
                    station.heard_spectrum(start, spectrum);
                    station.decoded(proto, start, lines, took);
                }
                Ok(Input::Quit) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            if let Some(offset) = ntp.try_iter().last() {
                station.view.lock().unwrap().ntp = offset;
            }
            if station.tick() {
                ctx.request_repaint();
            }
        }
        // Never leave the radio's filter narrowed behind us.
        station.unfocus();
    });
    Handle { input, view, waterfall, thread: Some(thread) }
}

/// Decodes on its own thread. Ends when the station drops its slot sender.
struct Job {
    proto: Proto,
    slot: Slot,
    my_call: String,
    /// Where we are listening, and for whom: the decoder tries harder there.
    rx_hz: Option<f32>,
    qso: Option<(String, String, QsoProgress)>,
}

fn decoder_thread(slots: Receiver<Job>, results: Sender<Input>) {
    // A weak link: results are dropped once the window has closed.
    std::thread::spawn(move || {
        // One decoder per mode for the whole session, so callsigns and a7 carry over.
        let new = |p: Proto| {
            let mut d = AnyDecoder::with_defaults(p.mode());
            // Phase 0: on-air recall matched jt9 only with AP on.
            d.params_mut().ap = ApMode::Full;
            d
        };
        let (mut ft8, mut ft4) = (new(Proto::Ft8), new(Proto::Ft4));
        let mut known = String::new();
        for Job { proto, slot, my_call, rx_hz, qso } in slots {
            // With our call the decoder can look for replies to us, and read it when hashed.
            if my_call != known {
                for d in [&mut ft8, &mut ft4] {
                    d.params_mut().station.call = my_call.clone();
                    d.learn_callsign(&my_call);
                }
                known = my_call;
            }
            let started = Instant::now();
            let decoder = if proto == Proto::Ft8 { &mut ft8 } else { &mut ft4 };
            let params = decoder.params_mut();
            params.rx_freq_hz = rx_hz;
            params.qso = qso.map_or_else(QsoContext::default, |(call, grid, progress)| QsoContext::new(&call, &grid, progress));
            let period = (slot.start_ms / proto.period_ms()) as i64;
            let result = decoder.decode(&SlotInput::i16(&slot.samples).period(period));
            let mut lines: Vec<Line> = result
                .rows
                .iter()
                .map(|r| Line {
                    start_ms: slot.start_ms,
                    snr: r.decoded.snr_db,
                    dt: r.decoded.dt_sec,
                    freq: r.decoded.freq_hz,
                    text: r.decoded.text.trim().to_string(),
                    tags: Tags::default(),
                    ours: false,
                    band: None,
                })
                .collect();
            lines.sort_by(|a, b| a.freq.total_cmp(&b.freq));
            let spectrum = spot::spectrum(&slot.samples);
            if results.send(Input::Decoded(proto, slot.start_ms, lines, started.elapsed(), spectrum)).is_err() {
                break;
            }
        }
    });
}

/// How long into our period we will still wait to hear what was said in theirs,
/// leaving a margin inside the late-start limit.
const DECODE_MARGIN_MS: u64 = 300;

/// Whether to hold our transmission because the period before it is still being
/// decoded. Not if decodes have stopped coming, and never past the margin.
fn await_decode(decoded_ms: u64, now_ms: u64, proto: Proto) -> bool {
    let length = proto.period_ms();
    let previous = (now_ms / length).saturating_sub(1) * length;
    let coming = decoded_ms < previous && decoded_ms + 3 * length >= previous;
    coming && now_ms % length < proto.late_limit_ms() - DECODE_MARGIN_MS
}

/// The longest we wait for a busy station.
const HOLD_LIMIT: Duration = Duration::from_secs(5 * 60);

/// Whether these messages show `call` working someone other than us. A CQ, a
/// sign-off or a word to us says it is free; `None` if it was not heard.
fn partner_busy<'a, I>(messages: I, call: &str, me: &str) -> Option<bool>
where
    I: IntoIterator<Item = &'a Parsed>,
{
    let p = messages.into_iter().find(|p| p.from == call)?;
    Some(p.to.as_deref().is_some_and(|to| to != me) && is_calling(p))
}

/// The width of the radio's filter when focused; an FT8 signal is 50 Hz.
const FOCUS_HZ: i32 = 300;
/// How far the station can move before the filter follows.
const FOCUS_SLACK_HZ: f32 = 50.0;

struct Station {
    config: Config,
    view: Arc<Mutex<View>>,
    waterfall: Arc<Mutex<Waterfall>>,
    slots: Sender<Job>,
    rx_hz: Option<f32>,
    /// Since when we have been waiting for the partner to be free.
    hold: Option<Instant>,
    /// Periods in a row the partner was not heard while we waited.
    unheard: u8,
    /// The operator said to send anyway.
    pushy: bool,
    /// The station the operator asked to focus on.
    focus: Option<String>,
    /// While the filter is narrowed: what it was, and the frequency it is on.
    narrowed: Option<((i32, i32), f32)>,
    /// Audio before this was heard through the narrow filter.
    deaf_until_ms: u64,
    stream: Option<cpal::Stream>,
    /// Set when the input device goes away, as when DAX is restarted.
    lost: Arc<AtomicBool>,
    /// When the input was last opened.
    opened: Instant,
    chunks: Receiver<Chunk>,
    last_audio: Instant,
    buffer: SlotBuffer,
    // Declared before the radio so that it is dropped, and unkeys, first.
    transmitter: Transmitter,
    radio: Radio,
    logbook: Option<Logbook>,
    auto: Auto<Line>,
    /// Start of the current band-hop dwell; `None` when not hopping.
    hop_since: Option<Instant>,
    retuned: Option<Instant>,
    band: Option<&'static str>,
    /// A band change waiting for the transmitter to unkey.
    tune_to: Option<(&'static str, f64)>,
    keyed_since: Option<Instant>,
    /// Set by a contact, cleared once nobody is waiting: until then the next
    /// in line is called without being asked.
    running: bool,
    /// The contact last ended, and its parity, so that it can be resumed.
    last: Option<(Qso, u64)>,
    heard: Heard,
    /// The period last lined off on the waterfall.
    period: u64,
    states: Option<States>,
    /// Grids seen, for messages that carry none.
    grids: HashMap<String, String>,
    alerted: HashMap<(String, &'static str), Instant>,
    /// When to ask PSK Reporter next.
    query_due: Instant,
    activators: Activators,
    pota_due: Instant,
    pota_tx: Sender<Result<Vec<pota::Spot>, String>>,
    pota_rx: Receiver<Result<Vec<pota::Spot>, String>>,
    spot_tx: Sender<(&'static str, Result<Vec<Report>, String>)>,
    spot_rx: Receiver<(&'static str, Result<Vec<Report>, String>)>,
    /// Readings over the SWR limit in a row, and the last one counted.
    high_swr: (u32, Option<Instant>),
    peak_power: Option<f32>,
    peak_swr: Option<f32>,
    /// The dial frequency the waterfall was last marked for.
    marked_mhz: Option<f64>,
    /// The transmit tone in use.
    tx_hz: f32,
    /// What was last on the air in even and odd periods.
    occupied: [Option<(Instant, Vec<f32>)>; 2],
    logged: u64,
    udp: Option<Udp>,
    psk: Option<Reporter>,
    /// `Some` means transmitting is enabled.
    qso: Option<Qso>,
    /// Which alternate period we transmit in.
    parity: u64,
    /// The last period we sent in.
    sent_period: u64,
    /// Start of the latest period decoded, Unix milliseconds.
    decoded_ms: u64,
    /// When the present contact last moved on: the watchdog runs from here.
    progressed: Instant,
    /// The decode the present contact last moved from, to pick it up again.
    contact: Option<Line>,
}

impl Station {
    fn new(config: Config, view: Arc<Mutex<View>>, waterfall: Arc<Mutex<Waterfall>>, slots: Sender<Job>) -> Self {
        let radio = Radio::connect(&config.radio);
        let transmitter = Self::transmitter(&radio, &config);
        let cty = config.cty.as_deref().and_then(Cty::load).map(Arc::new);
        view.lock().unwrap().has_cty = cty.is_some();
        view.lock().unwrap().has_states = config.states_db.is_some();
        let logbook = match Logbook::open(&config.log_path, config.wsjtx_log.as_deref(), cty) {
            Ok(l) => Some(l),
            Err(e) => {
                view.lock().unwrap().error = Some(format!("log: {e}"));
                None
            }
        };
        let proto = config.proto;
        let states = config.states_db.as_deref().and_then(States::open);
        let (spot_tx, spot_rx) = mpsc::channel();
        let (pota_tx, pota_rx) = mpsc::channel();
        let tx_hz = config.tx_hz;
        let mut station = Self {
            config,
            view,
            waterfall,
            slots,
            rx_hz: None,
            hold: None,
            unheard: 0,
            pushy: false,
            focus: None,
            narrowed: None,
            deaf_until_ms: 0,
            stream: None,
            lost: Arc::default(),
            opened: Instant::now(),
            chunks: mpsc::channel().1,
            last_audio: Instant::now(),
            buffer: SlotBuffer::new(proto.period_ms(), proto.decode_at_ms()),
            radio,
            transmitter,
            logbook,
            auto: Auto::default(),
            hop_since: None,
            retuned: None,
            band: None,
            tune_to: None,
            keyed_since: None,
            running: false,
            last: None,
            heard: Heard::default(),
            period: 0,
            states,
            grids: HashMap::new(),
            alerted: HashMap::new(),
            query_due: Instant::now() + Duration::from_secs(10),
            spot_tx,
            spot_rx,
            activators: Activators::default(),
            pota_due: Instant::now(),
            pota_tx,
            pota_rx,
            high_swr: (0, None),
            peak_power: None,
            peak_swr: None,
            marked_mhz: None,
            tx_hz,
            occupied: [None, None],
            logged: 0,
            udp: None,
            psk: None,
            qso: None,
            parity: 0,
            sent_period: 0,
            decoded_ms: 0,
            progressed: Instant::now(),
            contact: None,
        };
        station.open_input();
        station.open_udp();
        station.open_psk();
        station
    }

    fn transmitter(radio: &Radio, config: &Config) -> Transmitter {
        let device = config.output.clone();
        Transmitter::start(radio.keyer(), move || Card::open(&device))
    }

    fn open_udp(&mut self) {
        self.udp = None;
        let mut error = None;
        if self.config.udp_on {
            match Udp::open(&self.config.udp_server) {
                Ok(u) => self.udp = Some(u),
                Err(e) => error = Some(e),
            }
        }
        self.view.lock().unwrap().udp_error = error;
    }

    fn open_psk(&mut self) {
        let c = &self.config;
        let ready = c.psk_on && c.my_call.len() >= 3 && c.my_grid.len() >= 4;
        self.psk = ready.then(|| Reporter::new(psk::SERVER, &c.my_call, &c.my_grid));
    }

    /// Tell listeners how things stand, and act on what they ask.
    fn serve_udp(&mut self) {
        let Some(udp) = &mut self.udp else { return };
        let partner = self.qso.as_ref().map(|q| q.partner.clone()).unwrap_or_default();
        udp.update(udp::Status {
            dial_hz: self.radio.state().tx_slice().map_or(0, |s| (s.mhz * 1e6).round() as u64),
            mode: self.config.proto.label(),
            dx_call: partner.call,
            dx_grid: partner.grid,
            report: partner.sent.map(seq::report).unwrap_or_default(),
            tx_enabled: self.qso.is_some() || self.auto.on(),
            transmitting: self.transmitter.on_air(),
            tx_hz: self.tx_hz as u32,
            my_call: self.config.my_call.clone(),
            my_grid: self.config.my_grid.clone(),
            tx_message: self.qso.as_ref().map(Qso::message).unwrap_or_default(),
        });
        for request in udp.requests() {
            match request {
                // Stopping is always allowed.
                udp::Request::Halt { after_current: false } => self.command(Command::Halt),
                udp::Request::Halt { after_current: true } => {
                    self.end_qso();
                    self.auto.cq = false;
                    self.auto.call = false;
                    self.auto.queue.clear();
                }
                udp::Request::Reply { time_ms, text } if self.config.udp_accept => {
                    // Only a decode we really made can be answered.
                    let line = self.view.lock().unwrap().lines.iter().rev().find(|l| !l.ours && day_ms(l.start_ms) == time_ms && l.text == text).cloned();
                    if let Some(line) = line {
                        self.command(Command::Answer(line));
                    }
                }
                udp::Request::Reply { .. } => {}
            }
        }
    }

    /// Pass the latest decodes to the listeners.
    fn publish(&mut self, lines: &[Line]) {
        let mode = self.config.proto.label();
        let dial = self.radio.state().tx_slice().map(|s| s.mhz * 1e6);
        for l in lines {
            let snr = l.snr.round() as i32;
            if let Some(udp) = &self.udp {
                udp.decode(day_ms(l.start_ms), snr, l.dt, l.freq, mode, &l.text);
            }
            if let (Some(psk), Some(dial), Some(p)) = (&mut self.psk, dial, seq::parse(&l.text)) {
                let grid = match p.payload {
                    seq::Payload::Grid(g) => g,
                    _ => String::new(),
                };
                let hz = (dial + f64::from(l.freq)).round() as u32;
                psk.spot(Spot { call: p.from, grid, hz, snr: snr.clamp(-128, 127) as i8, mode, time: (l.start_ms / 1000) as u32 });
            }
        }
    }

    fn open_input(&mut self) {
        self.stream = None;
        let (tx, rx) = mpsc::channel();
        // A new flag each time, so that the old stream cannot set it.
        self.lost = Arc::default();
        self.opened = Instant::now();
        let lost = self.lost.clone();
        let failed = move |e| {
            eprintln!("audio: {e}");
            lost.store(true, Ordering::SeqCst);
        };
        match audio::open(&self.config.input, move |c| drop(tx.send(c)), failed) {
            Ok(s) => self.stream = Some(s),
            Err(e) => self.view.lock().unwrap().error = Some(format!("audio: {e}")),
        }
        self.chunks = rx;
        self.last_audio = Instant::now();
    }

    /// Reopen audio whose device went away or was not there yet. Waits for the
    /// transmitter to unkey.
    fn recover_audio(&mut self) {
        let missing = self.stream.is_none() || self.lost.load(Ordering::SeqCst);
        if !missing || self.transmitter.on_air() || self.opened.elapsed() < Duration::from_secs(3) {
            return;
        }
        let heard = self.last_audio;
        let shown = self.view.lock().unwrap().error.clone();
        self.open_input();
        // Opening alone is not hearing: the warning stays until audio arrives.
        self.last_audio = heard;
        if self.stream.is_some() {
            // The output went with the input.
            self.transmitter = Self::transmitter(&self.radio, &self.config);
            self.view.lock().unwrap().error = None;
        } else if shown.is_some() {
            // Failing again must not paper over why transmitting stopped.
            self.view.lock().unwrap().error = shown;
        }
    }

    /// Stop transmitting and everything that would start it again.
    fn halt(&mut self, why: Option<String>) {
        self.end_qso();
        self.auto.cq = false;
        self.auto.call = false;
        self.auto.queue.clear();
        self.running = false;
        self.transmitter.halt();
        if let Some(why) = why {
            self.view.lock().unwrap().status = why;
        }
    }

    fn command(&mut self, command: Command) {
        if !matches!(command, Command::Configure(_) | Command::Rx(_)) {
            self.view.lock().unwrap().error = None;
        }
        match command {
            Command::Halt => self.halt(Some("Transmit stopped".into())),
            Command::Configure(new) => {
                let old = std::mem::replace(&mut self.config, new);
                if old.input != self.config.input {
                    self.open_input();
                }
                if old.radio != self.config.radio || old.output != self.config.output {
                    self.halt(None);
                    self.radio = Radio::connect(&self.config.radio);
                    self.transmitter = Self::transmitter(&self.radio, &self.config);
                }
                if old.proto != self.config.proto {
                    self.halt(None);
                    self.follow_mode(old.proto);
                    let p = self.config.proto;
                    self.buffer = SlotBuffer::new(p.period_ms(), p.decode_at_ms());
                }
                if old.my_call != self.config.my_call || old.my_grid != self.config.my_grid {
                    self.halt(None);
                }
                if old.udp_on != self.config.udp_on || old.udp_server != self.config.udp_server {
                    self.open_udp();
                }
                if old.psk_on != self.config.psk_on || old.my_call != self.config.my_call || old.my_grid != self.config.my_grid {
                    self.open_psk();
                }
                if !self.config.auto_tx {
                    self.tx_hz = self.config.tx_hz;
                }
                let filter = &self.config.filter;
                self.auto.queue.retain(|w| !filter.ignores(&w.call));
            }
            Command::CallCq => {
                if let Some(why) = self.not_ready() {
                    self.halt(Some(why));
                    return;
                }
                self.start_cq();
            }
            Command::Answer(line) => {
                if let Some(why) = self.not_ready() {
                    self.halt(Some(why));
                    return;
                }
                if seq::parse(&line.text).is_some_and(|p| !seq::is_standard(&p.from) && !seq::is_standard(&self.config.my_call)) {
                    self.view.lock().unwrap().status = "FT8/FT4 cannot carry two compound calls in one contact".into();
                    return;
                }
                if let Some(p) = seq::parse(&line.text) {
                    self.auto.allow(&p.from);
                }
                self.answer(&line);
            }
            Command::Queue(line) => {
                if let Some(p) = seq::parse(&line.text).filter(|p| p.from != self.config.my_call) {
                    self.auto.allow(&p.from);
                    self.auto.wait(&p.from, line, true, unix_ms());
                }
            }
            Command::Unqueue(call) => self.auto.ban(&call),
            Command::Reorder(call, target) => self.auto.move_to(&call, &target),
            Command::Later(call) => self.auto.later(&call),
            Command::Skip => self.skip(),
            Command::Drop => {
                let working = self.working();
                self.give_up_current();
                if let Some(call) = working {
                    self.auto.ban(&call);
                }
            }
            Command::Auto { cq, call } => {
                if (cq && !self.auto.cq) || (call && !self.auto.call) {
                    if let Some(why) = self.not_ready() {
                        self.halt(Some(why));
                        return;
                    }
                }
                let stop_cq = self.auto.cq && !cq;
                self.auto.cq = cq;
                self.auto.call = call;
                if stop_cq && self.qso.as_ref().is_some_and(|q| q.step == Step::Cq) {
                    self.end_qso();
                }
                // With Auto Call too, look for someone to answer first.
                if cq && !call && self.qso.is_none() {
                    self.start_cq();
                }
            }
            Command::Hop(on) => self.hop_since = on.then(Instant::now),
            Command::Band(band) => match self.config.choices(band).first() {
                Some(&mhz) => self.go_to(mhz),
                None => self.view.lock().unwrap().status = format!("No {} frequency for {band}", self.config.proto.label()),
            },
            Command::Tune(mhz) => self.go_to(mhz),
            Command::Send(step, line) => self.send_step(step, line),
            Command::LogNow => self.log_now(),
            Command::Rx(hz) => self.rx_hz = Some(hz),
            Command::Focus(on) => self.focus = self.working().filter(|_| on),
        }
    }

    fn end_qso(&mut self) {
        if let Some(q) = self.qso.take().filter(|q| q.step != Step::Cq) {
            self.last = Some((q, self.parity));
        }
        (self.hold, self.pushy) = (None, false);
    }

    /// A function key: send this message now, whatever the sequence says.
    fn send_step(&mut self, step: Step, line: Option<Line>) {
        if let Some(why) = self.not_ready() {
            self.halt(Some(why));
            return;
        }
        if step == Step::Cq {
            self.end_qso();
            self.start_cq();
            return;
        }
        let working = self.qso.as_ref().filter(|q| q.step != Step::Cq).map(|q| q.partner.call.clone());
        let picked = line.as_ref().and_then(|l| Some((l, seq::parse(&l.text)?))).filter(|(_, p)| p.from != self.config.my_call);
        let Some(call) = working.clone().or_else(|| picked.as_ref().map(|(_, p)| p.from.clone())) else { return };
        if working.is_none() {
            let resumed = self.last.take_if(|(q, _)| q.partner.call == call);
            match (resumed, &picked) {
                (Some((q, parity)), _) => {
                    self.qso = Some(q);
                    self.parity = parity;
                }
                (None, Some((line, _))) => self.answer(line),
                (None, None) => return,
            }
        }
        self.auto.allow(&call);
        (self.hold, self.pushy) = (None, true);
        if let Some(qso) = &mut self.qso {
            // A report needs a number: how we last heard them.
            if let Some((line, _)) = &picked {
                qso.partner.sent.get_or_insert(line.snr.round() as i32);
            }
            qso.step = step;
            self.progressed = Instant::now();
        }
    }

    fn log_now(&mut self) {
        let current = self.qso.as_mut().filter(|q| q.step != Step::Cq);
        let partner = match current {
            Some(q) => q.log_now(),
            None => self.last.as_mut().and_then(|(q, _)| q.log_now()),
        };
        if let Some(partner) = partner {
            self.write_log(&partner);
        }
    }

    /// Ask PSK Reporter who hears us, no oftener than it allows.
    fn query_spots(&mut self) {
        while let Ok((mode, result)) = self.spot_rx.try_recv() {
            let status = match result {
                Ok(reports) => {
                    reports.iter().for_each(|r| self.heard.add_report(r, mode));
                    self.retag();
                    let band = self.mhz().and_then(band_for).unwrap_or("");
                    format!("Hearing You On {band} {mode}: {}", self.heard.count(band, mode, unix_ms() / 1000))
                }
                Err(e) => format!("PSK Reporter query failed: {e}"),
            };
            self.view.lock().unwrap().spot_status = status;
        }
        let c = &self.config;
        if c.psk_query && c.my_call.len() >= 3 && Instant::now() >= self.query_due {
            self.query_due = Instant::now() + spots::EVERY;
            let (call, mode, out) = (c.my_call.clone(), c.proto.label(), self.spot_tx.clone());
            std::thread::spawn(move || drop(out.send((mode, spots::query(&call, mode)))));
        }
    }

    /// Keep the park spots fresh while the POTA filter is ticked.
    fn query_pota(&mut self) {
        while let Ok(result) = self.pota_rx.try_recv() {
            let status = match result {
                Ok(spots) => {
                    self.activators = Activators::new(&spots);
                    self.retag();
                    let (band, mode) = (self.mhz().and_then(band_for).unwrap_or(""), self.config.proto.label());
                    format!("POTA Activators Spotted On {band} {mode}: {}", self.activators.count(band, mode))
                }
                Err(e) => format!("POTA spots failed: {e}"),
            };
            self.view.lock().unwrap().pota_status = status;
        }
        if self.config.show.wants & WANT_POTA != 0 && Instant::now() >= self.pota_due {
            self.pota_due = Instant::now() + pota::EVERY;
            let out = self.pota_tx.clone();
            std::thread::spawn(move || drop(out.send(pota::query())));
        }
    }

    /// Bring the list and the queue up to date with what is now known of them.
    fn retag(&mut self) {
        let mode = self.config.proto.label();
        let now = unix_ms() / 1000;
        let (heard, activators) = (&self.heard, &self.activators);
        let update = |line: &mut Line| {
            if let (Some(band), Some(p)) = (line.band, seq::parse(&line.text)) {
                line.tags.heard_me = !line.ours && heard.has(&p.from, band, mode, now);
                line.tags.pota = !line.ours && activators.is(&line.text, &p.from, band, mode);
            }
        };
        self.view.lock().unwrap().lines.iter_mut().for_each(update);
        for w in &mut self.auto.queue {
            update(&mut w.line);
        }
    }

    /// Leave for another frequency. Nothing carries over, least of all transmitting.
    fn go_to(&mut self, mhz: f64) {
        let Some(band) = band_for(mhz) else { return };
        if self.mhz().is_none() {
            self.view.lock().unwrap().status = "No transmit slice to tune".into();
            return;
        }
        self.halt(None);
        self.hop_since = None;
        self.tune_to = Some((band, mhz));
    }

    /// Leave the station being worked, even mid-transmission, for the next,
    /// and keep it in the room for later.
    fn skip(&mut self) {
        let working = self.qso.as_ref().filter(|q| q.step != Step::Cq).map(|q| q.partner.call.clone());
        let Some(call) = working else { return };
        // What they last sent says where to pick the contact up again.
        let theirs = |l: &Line| !l.ours && seq::parse(&l.text).is_some_and(|p| p.from == call);
        let line = self.contact.take().filter(&theirs).or_else(|| self.view.lock().unwrap().lines.iter().rev().find(|l| theirs(l)).cloned());
        self.leave();
        self.next_target(&[]);
        // Added after the next one is chosen, so that it cannot be chosen again.
        if let Some(line) = line {
            self.auto.wait(&call, line, false, unix_ms());
            self.auto.later(&call);
        }
        self.view.lock().unwrap().status = format!("Skipped {call}; still in the waiting room");
    }

    /// Stop working the present station for good: it never answered, or the
    /// operator removed it.
    fn give_up_current(&mut self) {
        let working = self.qso.as_ref().filter(|q| q.step != Step::Cq).map(|q| q.partner.call.clone());
        let Some(call) = working else { return };
        self.auto.give_up(&call, unix_ms());
        self.leave();
        self.view.lock().unwrap().status = format!("Gave up on {call}");
        self.next_target(&[]);
    }

    fn leave(&mut self) {
        self.end_qso();
        if self.transmitter.on_air() {
            self.transmitter.halt();
        }
    }

    fn start_cq(&mut self) {
        // The next period, whichever it is.
        self.parity = (unix_ms() / self.config.proto.period_ms() + 1) % 2;
        let mut qso = Qso::call_cq(&self.config.my_call, &self.config.my_grid);
        qso.cq_to = seq::cq_word(&self.config.cq_to);
        self.pick_tx_spot();
        self.qso = Some(qso);
    }

    /// Note what a slot had on it, unless it was one we transmitted in.
    fn working(&self) -> Option<String> {
        self.qso.as_ref().filter(|q| q.step != Step::Cq).map(|q| q.partner.call.clone())
    }

    /// A period of audio, with what the decoder should look for in it.
    fn job(&self, slot: Slot) -> Job {
        let qso = self.qso.as_ref().filter(|q| q.step != Step::Cq).map(|q| {
            let progress = match q.step {
                Step::Cq => QsoProgress::Calling,
                Step::Tx1 => QsoProgress::Replying,
                Step::Tx2 => QsoProgress::Report,
                Step::Tx3 => QsoProgress::RogerReport,
                Step::Tx4 => QsoProgress::Rogers,
                Step::Tx5 => QsoProgress::Signoff,
            };
            (q.partner.call.clone(), q.partner.grid.clone(), progress)
        });
        Job { proto: self.config.proto, slot, my_call: self.config.my_call.clone(), rx_hz: self.rx_hz, qso }
    }

    /// Narrow the radio's filter while focused, and put it back afterwards.
    fn keep_focus(&mut self) {
        if self.focus.is_some() && self.focus != self.working() {
            self.focus = None;
        }
        // Leave the radio alone while it is transmitting.
        if self.transmitter.on_air() {
            return;
        }
        let Some(now) = self.radio.state().tx_slice().map(|s| s.filter) else { return };
        match (self.focus.is_some(), self.rx_hz, self.narrowed) {
            (true, Some(hz), narrowed) => {
                // Small drifts are not worth moving the filter for.
                if narrowed.is_some_and(|(_, on)| (on - hz).abs() < FOCUS_SLACK_HZ) {
                    return;
                }
                let before = narrowed.map_or(now, |(before, _)| before);
                // An unknown filter could not be put back.
                if before.0 == before.1 {
                    return;
                }
                let low = (hz as i32 - FOCUS_HZ / 2).max(0);
                self.radio.filter(low, low + FOCUS_HZ);
                self.narrowed = Some((before, hz));
            }
            (false, _, Some(_)) => self.unfocus(),
            _ => {}
        }
    }

    fn unfocus(&mut self) {
        self.focus = None;
        if let Some(((low, high), _)) = self.narrowed.take() {
            self.radio.filter(low, high);
            self.deaf_until_ms = unix_ms();
        }
    }

    fn heard_spectrum(&mut self, start_ms: u64, spectrum: Vec<f32>) {
        // Through a narrow filter everywhere else looks clear.
        if self.narrowed.is_some() || start_ms < self.deaf_until_ms {
            return;
        }
        let period = start_ms / self.config.proto.period_ms();
        if period != self.sent_period {
            self.occupied[(period % 2) as usize] = Some((Instant::now(), spectrum));
        }
        // Keep the spot clear as the band changes, but never move a signal that
        // is already going out.
        let sending = self.transmitter.on_air() || unix_ms() / self.config.proto.period_ms() == self.sent_period;
        if !sending {
            self.pick_tx_spot();
        }
    }

    /// Move to a quiet tone if asked to and the present one is busy.
    fn pick_tx_spot(&mut self) {
        if !self.config.auto_tx {
            return;
        }
        let fresh = self.occupied.iter().flatten().filter(|(at, _)| at.elapsed() < Duration::from_secs(120));
        if let Some(busy) = spot::merge(fresh.map(|(_, s)| s.as_slice())) {
            let width = match self.config.proto {
                Proto::Ft8 => 50.0,
                Proto::Ft4 => 85.0,
            };
            self.tx_hz = spot::clear_tone(&busy, width, self.tx_hz);
        }
    }

    /// Start working the sender of a decode.
    fn answer(&mut self, line: &Line) {
        let Some(heard) = seq::parse(&line.text).filter(|p| p.from != self.config.my_call) else { return };
        let now = unix_ms();
        // Reply in the periods they are not using.
        self.parity = (line.start_ms / self.config.proto.period_ms() + 1) % 2;
        let mut qso = Qso::answer(&self.config.my_call, &self.config.my_grid, &heard, line.snr.round() as i32, now / 1000);
        if self.auto.just_logged(&heard.from, now) {
            qso.already_logged();
        }
        self.auto.remove(&heard.from);
        self.pick_tx_spot();
        self.end_qso();
        let qso_call = qso.partner.call.clone();
        self.qso = Some(qso);
        self.running = true;
        self.progressed = Instant::now();
        self.auto.wake();
        self.unheard = 0;
        // Picked while they were talking to someone else.
        let busy = partner_busy(&[heard], &qso_call, &self.config.my_call) == Some(true);
        self.hold = (busy && self.config.wait_busy).then(Instant::now);
        self.rx_hz = Some(line.freq);
        self.contact = Some(line.clone());
    }

    /// When idle or only calling CQ, choose what to do next. `lines` are the latest decodes.
    fn next_target(&mut self, lines: &[Line]) {
        if self.qso.as_ref().is_some_and(|q| q.step != Step::Cq) {
            return;
        }
        let now = unix_ms();
        let waiting = self.auto.next(now, self.running).map(|w| w.line);
        if waiting.is_none() && self.auto.queue.is_empty() {
            self.running = false;
        }
        let target = waiting.or_else(|| {
            // Without the log, worked stations cannot be told apart.
            if !self.auto.call || self.logbook.is_none() {
                return None;
            }
            let home = self.logbook.as_ref().and_then(|l| l.tags(&self.config.my_call, None, None).continent);
            lines
                .iter()
                .filter_map(|l| Some((l, seq::parse(&l.text)?, l.snr.round() as i32)))
                .filter(|(l, p, snr)| {
                    p.from != self.config.my_call
                        && !self.auto.skipped(&p.from, now)
                        && !self.auto.passed_over(&p.from)
                        && self.config.filter.wants_cq(&l.text, p, *snr, &l.tags, home.as_deref())
                })
                .max_by_key(|(l, _, snr)| {
                    let heard_me = l.tags.heard_me && self.config.filter.prefer_heard;
                    Tags { heard_me, ..l.tags.clone() }.rank(*snr)
                })
                .map(|(l, ..)| l.clone())
        });
        match target {
            Some(line) => match self.not_ready() {
                Some(why) => self.halt(Some(why)),
                None => self.answer(&line),
            },
            None if self.auto.cq && self.qso.is_none() => self.start_cq(),
            None => {}
        }
    }

    /// Move to the next chosen band once the dwell is over.
    fn hop(&mut self) {
        let dwell = Duration::from_secs(u64::from(self.config.hop_min.max(1)) * 60);
        let waiting = self.auto.has_manual() || (self.running && self.auto.queue.iter().any(|w| !w.resting));
        if self.hop_since.is_none_or(|t| t.elapsed() < dwell) || self.transmitter.on_air() || waiting {
            return;
        }
        let Some(mhz) = self.mhz() else { return };
        let chosen: Vec<(&'static str, f64)> = self
            .config
            .proto
            .dials()
            .iter()
            .copied()
            .filter(|(band, _)| self.config.hop_bands.split_whitespace().any(|b| b == *band))
            .collect();
        // The chosen band after the current one, in frequency order.
        let Some(&(band, to)) = chosen.iter().find(|(_, f)| *f > mhz + 0.05).or(chosen.first()) else { return };
        self.hop_since = Some(Instant::now());
        if (to - mhz).abs() < 0.001 {
            return;
        }
        self.end_qso();
        self.auto.queue.clear();
        self.retune(band, to);
        self.view.lock().unwrap().status = format!("Hopping to {band}");
    }

    fn retune(&mut self, band: &'static str, mhz: f64) {
        self.radio.tune(mhz);
        self.band = Some(band);
        self.retuned = Some(Instant::now());
        self.occupied = [None, None];
    }

    /// Show on the waterfall where the frequency changed, however it was changed.
    fn mark_waterfall(&mut self) {
        let Some(mhz) = self.mhz() else { return };
        // Small steps of the dial are not worth a line.
        if self.marked_mhz.is_some_and(|old| (old - mhz).abs() < 0.003) {
            return;
        }
        if self.marked_mhz.replace(mhz).is_some() {
            let band = band_for(mhz).unwrap_or("");
            self.waterfall.lock().unwrap().mark(format!("{band}  {mhz:.4} MHz").trim().to_string());
        }
    }

    /// Watch power and SWR while keyed, and stop if the SWR is too high or unknown.
    fn guard_swr(&mut self) {
        if !self.transmitter.on_air() {
            self.keyed_since = None;
            return;
        }
        if self.keyed_since.is_none() {
            self.keyed_since = Some(Instant::now());
            self.high_swr = (0, None);
            (self.peak_power, self.peak_swr) = (None, None);
        }
        let Some(since) = self.keyed_since else { return };
        let meters = self.radio.state().meters;
        let power = meters.power.filter(|(_, at)| *at > since).map(|p| p.0);
        let swr = meters.swr.filter(|(_, at)| *at > since);
        let mut trip = None;
        if since.elapsed() >= SWR_SETTLE {
            let watts = meters.power.map_or(0.0, |p| p.0);
            if let Some(w) = power {
                self.peak_power = Some(self.peak_power.map_or(w, |p| p.max(w)));
            }
            if let Some((value, at)) = swr.filter(|_| watts >= SWR_MIN_POWER) {
                self.peak_swr = Some(self.peak_swr.map_or(value, |p| p.max(value)));
                // Two readings in a row, so one glitch does not stop us.
                if self.high_swr.1 != Some(at) {
                    let count = if value > self.config.swr_limit { self.high_swr.0 + 1 } else { 0 };
                    self.high_swr = (count, Some(at));
                    if count >= 2 {
                        trip = Some(format!("SWR {value:.1} is over your limit of {:.1}: transmit stopped", self.config.swr_limit));
                    }
                }
            }
        }
        if power.is_none() && swr.is_none() && since.elapsed() > METER_WAIT {
            trip = Some("No power or SWR reading from the radio: transmit stopped. The SWR limit can be turned off in Settings.".into());
        }
        if let Some(why) = trip.filter(|_| self.config.swr_guard) {
            self.halt(Some(why.clone()));
            self.view.lock().unwrap().error = Some(why);
        }
    }

    /// On the old mode's usual frequency, move to the new mode's on the same band.
    fn follow_mode(&mut self, old: Proto) {
        let Some(now) = self.mhz() else { return };
        let Some(&(band, _)) = old.dials().iter().find(|d| (d.1 - now).abs() < 0.0005) else { return };
        if let Some(&(band, mhz)) = self.config.proto.dials().iter().find(|d| d.0 == band) {
            self.tune_to = Some((band, mhz));
        }
    }

    /// A change of band by hand ends whatever was going on there.
    fn watch_band(&mut self) {
        if self.retuned.is_some_and(|t| t.elapsed() < RETUNE_GRACE) {
            return;
        }
        let Some(band) = self.mhz().and_then(band_for) else { return };
        if self.band.replace(band).is_some_and(|old| old != band) {
            self.auto.queue.clear();
            if self.qso.is_some() || self.auto.on() {
                self.halt(Some("Band changed: transmit stopped".into()));
            }
        }
    }

    fn not_ready(&self) -> Option<String> {
        if self.config.my_call.len() < 3 || self.config.my_grid.len() < 4 {
            return Some("Enter your callsign and grid first".into());
        }
        self.radio.state().refuse_tx()
    }

    fn mhz(&self) -> Option<f64> {
        self.radio.state().tx_slice().map(|s| s.mhz)
    }

    fn write_log(&mut self, partner: &Partner) {
        let Some(mhz) = self.mhz() else { return };
        let contact = Contact {
            partner,
            proto: self.config.proto,
            ended: unix_ms() / 1000,
            mhz: mhz + f64::from(self.tx_hz) / 1e6,
            my_call: &self.config.my_call,
            my_grid: &self.config.my_grid,
        };
        let added = self.logbook.as_mut().map(|l| l.add(&contact));
        let saved = matches!(added, Some(Ok(())));
        let band = band_for(contact.mhz).unwrap_or("");
        let mut notice = format!(
            "{} {} On {band} {}\nSent {}  Received {}  Grid {}",
            if saved { "Logged" } else { "NOT LOGGED:" },
            partner.call,
            self.config.proto.label(),
            partner.sent.map(seq::report).unwrap_or_else(|| "-".into()),
            partner.received.map(seq::report).unwrap_or_else(|| "-".into()),
            if partner.grid.is_empty() { "-" } else { &partner.grid },
        );
        if self.udp.is_some() {
            notice += &format!("\nSent To GridTracker2 At {}", self.config.udp_server);
        }
        let status = match added {
            Some(Ok(())) => format!("Logged {}", partner.call),
            // Put the record where the operator can still copy it.
            Some(Err(e)) => format!("NOT LOGGED ({e}): {}", log::record(&contact)),
            None => format!("NOT LOGGED (no log file): {}", log::record(&contact)),
        };
        self.logged += 1;
        {
            let mut view = self.view.lock().unwrap();
            if saved {
                view.session.push((partner.call.clone(), band));
            }
            view.notice = Some((saved, notice));
            view.log_version = self.logged;
            view.status = status;
        }
        if let Some(udp) = &self.udp {
            udp.logged(&udp::Logged {
                call: &partner.call,
                grid: &partner.grid,
                hz: (contact.mhz * 1e6).round() as u64,
                mode: self.config.proto.label(),
                sent: partner.sent.map(seq::report).unwrap_or_default(),
                received: partner.received.map(seq::report).unwrap_or_default(),
                started: partner.started,
                ended: contact.ended,
                my_call: contact.my_call,
                my_grid: contact.my_grid,
                adif: &log::record(&contact),
            });
        }
        self.auto.logged(&partner.call, unix_ms());
    }

    fn decoded(&mut self, proto: Proto, start_ms: u64, mut lines: Vec<Line>, took: Duration) {
        if proto != self.config.proto {
            return;
        }
        self.decoded_ms = start_ms;
        let band = self.mhz().and_then(band_for);
        let home = self.logbook.as_ref().and_then(|l| l.tags(&self.config.my_call, None, None).continent);
        let parsed: Vec<(Parsed, i32)> = lines
            .iter_mut()
            .filter_map(|line| {
                let p = seq::parse(&line.text)?;
                if let Some(log) = &self.logbook {
                    let grid = match &p.payload {
                        seq::Payload::Grid(g) => Some(g.as_str()),
                        _ => None,
                    };
                    line.tags = log.tags(&p.from, grid, band);
                }
                self.watch_for(line, &p, band);
                if p.to.is_none() && line.text.starts_with("CQ ") {
                    line.tags.not_for_us = !cq_for_us(&line.text, &p.from, line.tags.continent.as_deref(), home.as_deref());
                }
                if let Some(band) = band {
                    let now = start_ms / 1000;
                    // Anyone addressing us has heard us.
                    if p.to.as_deref() == Some(self.config.my_call.as_str()) {
                        self.heard.add(&p.from, band, proto.label(), now);
                    }
                    line.tags.heard_me = self.heard.has(&p.from, band, proto.label(), now);
                    line.tags.pota = self.activators.is(&line.text, &p.from, band, proto.label());
                }

                Some((p, line.snr.round() as i32))
            })
            .collect();
        lines.iter_mut().for_each(|l| l.band = band);
        let heard = lines.clone();
        self.publish(&heard);
        {
            let mut view = self.view.lock().unwrap();
            view.status = format!("Decodes: {} at {} ({:.1} s)", lines.len(), hhmmss(start_ms / 1000), took.as_secs_f32());
            view.lines.extend(lines);
            while view.lines.len() > MAX_LINES {
                view.lines.pop_front();
            }
            view.median_dt = clock::median(view.lines.iter().rev().filter(|l| !l.ours).take(DT_WINDOW).map(|l| l.dt).collect());
        }

        // Note who is calling us, other than the station being worked.
        let now = unix_ms();
        let partner = self.qso.as_ref().map(|q| q.partner.call.clone()).unwrap_or_default();
        let mut callers: Vec<&Line> = Vec::new();
        for line in &heard {
            let Some(p) = seq::parse(&line.text) else { continue };
            if p.to.as_deref() == Some(self.config.my_call.as_str()) && p.from != partner && is_calling(&p) && !self.config.filter.ignores(&p.from) && !self.auto.skipped(&p.from, now) {
                self.auto.wait(&p.from, line.clone(), false, now);
                callers.push(line);
            }
        }

        // A CQ from one waiting shows it is still there.
        for line in &heard {
            if let Some(p) = seq::parse(&line.text).filter(|p| p.to.is_none()) {
                self.auto.heard(&p.from, line.clone(), now);
            }
        }

        // Those who stopped calling leave the waiting room.
        self.auto.expire(now);

        // Only the other station's periods say anything about the QSO.
        let theirs = (start_ms / proto.period_ms()) % 2 != self.parity;
        if let Some(qso) = self.qso.as_mut().filter(|_| theirs) {
            if qso.step == Step::Cq {
                // Take the most wanted of those answering, unless the operator has chosen.
                let auto = &self.auto;
                let best = callers
                    .iter()
                    .filter(|l| !auto.has_manual() && !seq::parse(&l.text).is_some_and(|p| auto.resting(&p.from)))
                    .max_by_key(|l| l.tags.rank(l.snr.round() as i32));
                if let Some(line) = best {
                    self.answer(line);
                }
            } else {
                let answered = |p: &Parsed| p.from == qso.partner.call && p.to.as_deref() == Some(qso.my_call.as_str());
                let quiet = qso.quiet_after_rr73() && !parsed.iter().any(|(p, _)| answered(p));
                if let Some(line) = heard.iter().find(|l| seq::parse(&l.text).is_some_and(|p| answered(&p))) {
                    self.contact = Some(line.clone());
                    self.rx_hz = Some(line.freq);
                }
                let before = qso.step;
                let outcome = qso.heard(&parsed, start_ms / 1000);
                if qso.step != before {
                    self.progressed = Instant::now();
                }
                let call = qso.partner.call.clone();
                match partner_busy(parsed.iter().map(|(p, _)| p), &call, &qso.my_call) {
                    Some(true) if self.config.wait_busy && !self.pushy => {
                        self.unheard = 0;
                        self.hold.get_or_insert_with(Instant::now);
                    }
                    Some(_) => self.hold = None,
                    // Perhaps they have gone, or we just cannot hear them.
                    None if self.hold.is_some() => {
                        self.unheard += 1;
                        if self.unheard >= 2 {
                            self.hold = None;
                        }
                    }
                    None => {}
                }
                // Their being busy is not their ignoring us, up to a point.
                if self.hold.is_some_and(|since| since.elapsed() < HOLD_LIMIT) {
                    self.progressed = Instant::now();
                }
                // A repeat of what they said before is not moving on.
                let stalled = self.progressed.elapsed() >= Duration::from_secs(u64::from(self.config.watchdog_s));
                if let Some(partner) = &outcome.log {
                    self.write_log(partner);
                }
                if outcome.finished || quiet {
                    self.end_qso();
                } else if stalled {
                    self.auto.give_up(&call, now);
                    self.end_qso();
                    self.view.lock().unwrap().status = format!("No reply from {call}: moving on");
                }
            }
        }
        self.next_target(&heard);
        if self.qso.as_ref().is_none_or(|q| q.step == Step::Cq && theirs) {
            self.hop();
        }
    }

    /// Mark a watched station, and announce it if it has not been lately.
    fn watch_for(&mut self, line: &mut Line, p: &Parsed, band: Option<&'static str>) {
        if p.from == self.config.my_call {
            return;
        }
        if let seq::Payload::Grid(grid) = &p.payload {
            self.grids.insert(p.from.clone(), grid.clone());
        }
        let grid = self.grids.get(&p.from);
        let state = self.states.as_ref().filter(|_| !self.config.watch.states.is_empty()).and_then(|s| s.lookup(&p.from));
        let reasons = self.config.watch.reasons(&p.from, grid.map(String::as_str), line.tags.entity.as_deref(), state.as_deref());
        line.tags.watched = !reasons.is_empty();
        if reasons.is_empty() {
            return;
        }
        let key = (p.from.clone(), band.unwrap_or(""));
        if self.alerted.get(&key).is_none_or(|at| at.elapsed() >= ALERT_AGAIN) {
            self.alerted.insert(key, Instant::now());
            let alert = Alert { line: Line { band, ..line.clone() }, call: p.from.clone(), reason: reasons.join(", ") };
            let mut view = self.view.lock().unwrap();
            view.alerts.retain(|a| a.call != alert.call);
            view.alerts.push(alert);
        }
    }

    /// Pump audio, start transmissions, enforce the watchdog. True if the window should redraw.
    fn tick(&mut self) -> bool {
        let mut changed = false;
        while let Ok(chunk) = self.chunks.try_recv() {
            self.last_audio = Instant::now();
            let length = self.config.proto.period_ms();
            let period = unix_ms() / length;
            let line = (period != self.period).then(|| {
                self.period = period;
                format!("{} {}", hhmmss(period * length / 1000), self.mhz().and_then(band_for).unwrap_or(""))
            });
            {
                let mut waterfall = self.waterfall.lock().unwrap();
                if let Some(label) = line {
                    waterfall.period(label);
                }
                waterfall.feed(&chunk.samples);
            }
            if let Some(slot) = self.buffer.push(&chunk.samples, chunk.at) {
                let _ = self.slots.send(self.job(slot));
            }
            changed = true;
        }
        self.recover_audio();
        if let Some(e) = self.transmitter.error() {
            self.halt(None);
            self.view.lock().unwrap().error = Some(format!("transmit: {e}"));
        }
        // The radio ignores tuning while keyed, so wait for the unkey.
        if !self.transmitter.on_air() {
            if let Some((band, mhz)) = self.tune_to.take() {
                self.retune(band, mhz);
                self.view.lock().unwrap().status = format!("{band}: {mhz:.4} MHz");
            }
        }
        self.watch_band();
        self.mark_waterfall();
        // Should decodes stop arriving, the watchdog still runs out.
        let watchdog = Duration::from_secs(u64::from(self.config.watchdog_s));
        let grace = Duration::from_millis(2 * self.config.proto.period_ms());
        let working = self.qso.as_ref().is_some_and(|q| q.step != Step::Cq);
        if working && self.progressed.elapsed() > watchdog + grace {
            self.give_up_current();
        }
        if (self.qso.is_some() || self.auto.on())
            && let Some(why) = self.radio.state().refuse_tx()
        {
            self.halt(Some(format!("Transmit stopped: {why}")));
        }
        self.keep_focus();
        self.start_transmission();
        self.guard_swr();
        self.query_spots();
        self.query_pota();
        self.serve_udp();
        if let Some(psk) = &mut self.psk {
            psk.tick();
        }

        let mut view = self.view.lock().unwrap();
        let radio = self.radio.state();
        view.radio = radio;
        view.silent = self.last_audio.elapsed() > Duration::from_secs(3);
        view.next_tx = self.qso.as_ref().map(Qso::message);
        view.on_air = self.transmitter.on_air();
        view.log_count = self.logbook.as_ref().map_or(0, Logbook::len);
        view.log_path = self.config.log_path.clone();
        view.auto_cq = self.auto.cq;
        view.auto_call = self.auto.call;
        view.queue = self.auto.queue.clone();
        view.running = self.running;
        let dwell = Duration::from_secs(u64::from(self.config.hop_min.max(1)) * 60);
        view.hop_in = self.hop_since.map(|t| dwell.saturating_sub(t.elapsed()).as_secs());
        let working = self.qso.as_ref().is_some_and(|q| q.step != Step::Cq);
        view.watchdog_in = working.then(|| watchdog.saturating_sub(self.progressed.elapsed()).as_secs());
        view.tx_hz = self.tx_hz;
        (view.power, view.swr) = (self.peak_power, self.peak_swr);
        let partner = self.qso.as_ref().filter(|q| q.step != Step::Cq).map(|q| q.partner.call.clone());
        if partner.is_some() && partner != view.partner {
            // From the period just heard, which is what set us calling.
            let period = self.config.proto.period_ms();
            view.partner_since = (unix_ms() / period - 1) * period;
        }
        view.partner = partner;
        view.focused = self.focus.is_some();
        view.holding = self.hold.is_some() && self.qso.is_some();
        view.log_version = self.logged;
        let unlogged = |q: &Qso| q.step != Step::Cq && !q.clone().log_now().is_none();
        view.can_log = match self.qso.as_ref().filter(|q| q.step != Step::Cq) {
            Some(q) => unlogged(q),
            None => self.last.as_ref().is_some_and(|(q, _)| unlogged(q)),
        };
        view.psk_waiting = self.psk.as_ref().map_or(0, Reporter::waiting);
        changed
    }

    fn start_transmission(&mut self) {
        let proto = self.config.proto;
        let now = unix_ms();
        let period = now / proto.period_ms();
        let into = now % proto.period_ms();
        if period % 2 != self.parity || period == self.sent_period || into > proto.late_limit_ms() {
            return;
        }
        if self.hold.is_some() {
            return;
        }
        // What they just said decides what we send.
        if await_decode(self.decoded_ms, now, proto) {
            return;
        }
        let Some(qso) = self.qso.as_mut() else { return };
        let message = qso.message();
        let (mut samples, offset) = match tx::waveform(proto, &message, self.tx_hz, self.config.level) {
            Ok(w) => w,
            Err(e) => return self.halt(Some(e)),
        };
        self.sent_period = period;
        // Starting late: drop what should already have been sent, so the rest stays on time.
        let into = Duration::from_millis(into);
        let delay = offset.saturating_sub(into);
        let late = into.saturating_sub(offset);
        samples.drain(..((late.as_secs_f64() * f64::from(tx::TX_RATE)) as usize).min(samples.len()));
        self.transmitter.send(Burst { samples, delay });
        let outcome = qso.sent();
        let band = self.mhz().and_then(band_for);
        self.view.lock().unwrap().lines.push_back(Line {
            start_ms: period * proto.period_ms(),
            snr: 0.0,
            dt: 0.0,
            freq: self.tx_hz,
            text: message,
            tags: Tags::default(),
            ours: true,
            band,
        });
        if let Some(partner) = &outcome.log {
            self.write_log(partner);
        }
        // The last message is still playing; stop enabling further ones.
        if outcome.finished {
            self.end_qso();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auto::Filter;
    use crate::radio::tests::{fake, fake_with_swr, wait_ready};
    use crate::tx::tests::Fake;
    use crate::udp::tests::{halt, kind, reply};

    fn heard(period: u64, text: &str) -> Line {
        Line { start_ms: period * 7_500, snr: -7.0, dt: 0.2, freq: 900.0, text: text.into(), tags: Tags::default(), ours: false, band: None }
    }

    /// Run the station until it has handed audio to the transmitter.
    fn until_transmitting(station: &mut Station, played: &Receiver<usize>) -> u64 {
        let limit = Instant::now() + Duration::from_secs(20);
        while played.try_recv().is_err() {
            assert!(Instant::now() < limit, "nothing was transmitted");
            station.tick();
            std::thread::sleep(Duration::from_millis(20));
        }
        station.sent_period
    }

    fn config(name: &str, address: String) -> Config {
        let dir = std::env::temp_dir().join(format!("modemaster-rs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Config {
            proto: Proto::Ft4,
            my_call: "K1ABC".into(),
            my_grid: "FN42".into(),
            radio: address,
            input: "no such device".into(),
            output: "no such device".into(),
            tx_hz: 1500.0,
            level: 0.5,
            watchdog_s: 60,
            log_path: dir.join("log.adi"),
            wsjtx_log: None,
            cty: None,
            filter: Filter::default(),
            hop_bands: "40m 20m".into(),
            hop_min: 1,
            udp_on: false,
            udp_server: String::new(),
            udp_accept: false,
            psk_on: false,
            cq_to: String::new(),
            auto_tx: false,
            swr_guard: true,
            wait_busy: true,
            swr_limit: 2.5,
            styles: Default::default(),
            psk_query: false,
            show: Default::default(),
            watch: Default::default(),
            look: Default::default(),
            states_db: None,
            freqs: Vec::new(),
        }
    }

    /// A station on the simulated radio, with transmissions going nowhere.
    fn station(name: &str) -> (Station, Receiver<usize>, Receiver<String>) {
        let (address, commands) = fake("DIGU");
        let view = Arc::new(Mutex::new(View::default()));
        let mut station = Station::new(config(name, address), view, Arc::new(Mutex::new(Waterfall::new())), mpsc::channel().0);
        let (played_tx, played) = mpsc::channel();
        station.transmitter = Transmitter::start(station.radio.keyer(), move || Ok(Fake(played_tx)));
        wait_ready(&station.radio);
        (station, played, commands)
    }

    /// Feed one period's decodes, in the periods we are not sending in.
    fn hear(station: &mut Station, texts: &[&str]) {
        let now = unix_ms() / 7_500;
        let period = if now % 2 == station.parity { now + 1 } else { now };
        let lines = texts.iter().map(|t| heard(period, t)).collect();
        station.decoded(Proto::Ft4, period * 7_500, lines, Duration::ZERO);
    }

    fn partner(station: &Station) -> Option<String> {
        station.qso.as_ref().map(|q| q.partner.call.clone())
    }

    #[test]
    fn auto_call_answers_cqs_gives_up_and_skips() {
        let (mut station, _played, _commands) = station("autocall");
        // With entities known, "CQ DX" from our own continent is not for us.
        let cty = station.config.log_path.with_file_name("cty.dat");
        std::fs::write(&cty, crate::cty::tests::SAMPLE).unwrap();
        let cty = Cty::load(&cty).map(Arc::new);
        station.logbook = Logbook::open(&station.config.log_path, None, cty).ok();
        station.command(Command::Auto { cq: false, call: true });
        assert!(station.qso.is_none());
        hear(&mut station, &["CQ W9XYZ EM48", "CQ DX N0AAA DM79"]);
        assert_eq!(partner(&station).as_deref(), Some("W9XYZ"));
        // No reply for longer than the watchdog allows.
        station.progressed = Instant::now() - Duration::from_secs(61);
        hear(&mut station, &[]);
        assert!(station.qso.is_none());
        hear(&mut station, &["CQ W9XYZ EM48"]);
        assert!(station.qso.is_none(), "skipped for a while");
        assert!(station.auto.call);
        station.command(Command::Halt);
        assert!(!station.auto.call, "halt turns automation off");
    }

    #[test]
    fn callers_wait_their_turn_and_auto_cq_resumes() {
        let (mut station, _played, _commands) = station("queue");
        station.command(Command::Auto { cq: true, call: false });
        assert_eq!(station.qso.as_ref().unwrap().step, Step::Cq);
        hear(&mut station, &["K1ABC W9XYZ EM48"]);
        assert_eq!(partner(&station).as_deref(), Some("W9XYZ"));
        hear(&mut station, &["K1ABC W9XYZ R-05", "K1ABC N0AAA DM79"]);
        assert_eq!(station.auto.queue.len(), 1);
        station.tick();
        assert_eq!(station.view.lock().unwrap().queue[0].line.text, "K1ABC N0AAA DM79");
        hear(&mut station, &["K1ABC W9XYZ 73"]);
        assert_eq!(partner(&station).as_deref(), Some("N0AAA"), "the queued caller is next");
        hear(&mut station, &["W5ZZZ N0AAA -03"]);
        assert_eq!(partner(&station).as_deref(), Some("N0AAA"), "stay with them while they are elsewhere");
        // Without waiting for them, being elsewhere counts against the watchdog.
        station.config.wait_busy = false;
        station.hold = None;
        station.progressed = Instant::now() - Duration::from_secs(61);
        hear(&mut station, &["W5ZZZ N0AAA -03"]);
        assert_eq!(station.qso.as_ref().unwrap().step, Step::Cq, "back to CQ when the watchdog runs out");
    }

    #[test]
    fn moves_the_tone_off_a_busy_spot_and_calls_a_directed_cq() {
        let (mut station, _played, _commands) = station("spot");
        station.config.auto_tx = true;
        station.config.cq_to = "POTA".into();
        // Noise with a strong signal where we are.
        let mut spectrum = vec![1.0; spot::BINS];
        for bin in spot::bin(1480.0)..spot::bin(1580.0) {
            spectrum[bin] = 100.0;
        }
        station.heard_spectrum(7_500, spectrum);
        station.command(Command::CallCq);
        assert_eq!(station.qso.as_ref().unwrap().message(), "CQ POTA K1ABC FN42");
        assert!(station.tx_hz + 50.0 < 1480.0 || station.tx_hz > 1580.0, "{}", station.tx_hz);
    }

    #[test]
    fn works_the_waiting_room_in_order_and_skips() {
        let (mut station, _played, _commands) = station("room");
        station.tick();
        // Someone calling out of the blue is not answered by itself.
        hear(&mut station, &["K1ABC N0AAA DM79"]);
        assert!(station.qso.is_none());
        station.command(Command::Unqueue("N0AAA".into()));
        station.command(Command::Answer(heard(1, "CQ W9XYZ EM48")));
        hear(&mut station, &["K1ABC W1AAA FN31", "K1ABC W2BBB FN20", "K1ABC W3CCC FM19"]);
        station.command(Command::Reorder("W3CCC".into(), "W2BBB".into()));
        let room = |station: &Station| station.auto.queue.iter().map(|w| w.call.clone()).collect::<Vec<_>>();
        station.command(Command::Skip);
        assert_eq!(partner(&station).as_deref(), Some("W1AAA"), "first come, first worked");
        assert_eq!(room(&station), ["W3CCC", "W2BBB", "W9XYZ"], "the skipped one waits at the back");
        station.command(Command::Later("W3CCC".into()));
        station.command(Command::Drop);
        assert_eq!(partner(&station).as_deref(), Some("W2BBB"));
        assert_eq!(room(&station), ["W9XYZ", "W3CCC"], "removed, not requeued");
        station.command(Command::Unqueue("W3CCC".into()));
        station.command(Command::Unqueue("W9XYZ".into()));
        station.command(Command::Drop);
        assert!(station.qso.is_none() && room(&station).is_empty() && !station.running);
    }

    #[test]
    fn auto_call_stays_with_a_station_that_answers_another() {
        let (mut station, _played, _commands) = station("stay");
        station.command(Command::Auto { cq: false, call: true });
        hear(&mut station, &["CQ W9XYZ EM48"]);
        hear(&mut station, &["N0AAA W9XYZ -05", "CQ K2DEF FN20"]);
        assert_eq!(partner(&station).as_deref(), Some("W9XYZ"));
        station.progressed = Instant::now() - Duration::from_secs(61);
        hear(&mut station, &["N0AAA W9XYZ RR73", "CQ K2DEF FN20"]);
        assert_eq!(partner(&station).as_deref(), Some("K2DEF"), "the watchdog moves on");
    }

    #[test]
    fn a_missing_input_is_tried_again() {
        let (mut station, _played, _commands) = station("recover");
        let long_ago = Instant::now() - Duration::from_secs(10);
        station.opened = long_ago;
        station.tick();
        assert!(station.opened > long_ago && station.stream.is_none());
        let tried = station.opened;
        station.tick();
        assert_eq!(station.opened, tried, "not again at once");
    }

    #[test]
    fn the_clear_spot_follows_each_period_heard() {
        let (mut station, _played, _commands) = station("follow");
        station.config.auto_tx = true;
        let busy_at = |hz: f32| {
            let mut spectrum = vec![1.0; spot::BINS];
            for bin in spot::bin(hz - 20.0)..spot::bin(hz + 80.0) {
                spectrum[bin] = 100.0;
            }
            spectrum
        };
        station.heard_spectrum(7_500, busy_at(1500.0));
        let first = station.tx_hz;
        assert_ne!(first, 1500.0);
        // The other station arrives where we went; we move again.
        station.heard_spectrum(7_500, busy_at(first));
        assert!((station.tx_hz - first).abs() > 50.0, "{}", station.tx_hz);
    }

    #[test]
    fn band_buttons_and_mode_changes_set_the_frequency() {
        let (mut station, _played, commands) = station("band");
        let settle = |station: &mut Station, mhz: f64| {
            station.tick();
            let start = Instant::now();
            while station.mhz() != Some(mhz) {
                assert!(start.elapsed() < Duration::from_secs(5), "at {:?}, not {mhz}", station.mhz());
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        station.tick();
        station.command(Command::Auto { cq: true, call: false });
        station.command(Command::Band("40m"));
        assert!(!station.auto.cq && station.qso.is_none(), "changing band stops transmitting");
        settle(&mut station, 7.0475);
        station.tick();
        let labels: Vec<String> = station.waterfall.lock().unwrap().marks().map(|m| m.1.to_string()).collect();
        assert_eq!(labels, ["40m  7.0475 MHz"]);
        let mut config = station.config.clone();
        config.proto = Proto::Ft8;
        station.command(Command::Configure(config));
        settle(&mut station, 7.074);
        assert!(commands.try_iter().any(|c| c == "slice tune 0 7.074000"));
    }

    /// Call CQ on a radio reporting this SWR, and say what happened while keyed.
    fn key_with_swr(name: &str, swr: Option<f32>, watch: Duration) -> (Station, Vec<String>) {
        let (address, commands) = fake_with_swr("DIGU", swr);
        let view = Arc::new(Mutex::new(View::default()));
        let mut station = Station::new(config(name, address), view, Arc::new(Mutex::new(Waterfall::new())), mpsc::channel().0);
        let (played_tx, played) = mpsc::channel();
        station.transmitter = Transmitter::start(station.radio.keyer(), move || Ok(Fake(played_tx)));
        wait_ready(&station.radio);
        station.command(Command::Auto { cq: true, call: false });
        until_transmitting(&mut station, &played);
        let end = Instant::now() + watch;
        while Instant::now() < end {
            station.tick();
            std::thread::sleep(Duration::from_millis(20));
        }
        (station, commands.try_iter().filter(|c| c.starts_with("xmit")).collect())
    }

    #[test]
    fn high_swr_stops_transmitting_and_automation() {
        let (station, keys) = key_with_swr("swr-high", Some(6.0), Duration::from_millis(1500));
        assert_eq!(keys, ["xmit 1", "xmit 0"]);
        assert!(!station.auto.cq && station.qso.is_none());
        let error = station.view.lock().unwrap().error.clone().unwrap();
        assert!(error.contains("SWR 6.0"), "{error}");
    }

    #[test]
    fn good_swr_is_shown_and_left_alone() {
        let (station, keys) = key_with_swr("swr-good", Some(1.5), Duration::from_millis(1500));
        assert_eq!(keys, ["xmit 1"]);
        let view = station.view.lock().unwrap();
        assert_eq!(view.swr, Some(1.5));
        assert!((view.power.unwrap() - 39.8).abs() < 0.2);
    }

    #[test]
    fn no_meter_reading_stops_transmitting() {
        let (station, keys) = key_with_swr("swr-none", None, Duration::from_millis(3800));
        assert_eq!(keys, ["xmit 1", "xmit 0"]);
        assert!(station.view.lock().unwrap().error.as_deref().is_some_and(|e| e.starts_with("No power or SWR")));
    }

    #[test]
    fn function_keys_drive_a_contact_by_hand() {
        let (mut station, _played, _commands) = station("fkeys");
        station.tick();
        let picked = heard(1, "CQ W9XYZ EM48");
        station.command(Command::Send(Step::Tx1, Some(picked.clone())));
        assert_eq!(station.qso.as_ref().unwrap().message(), "W9XYZ K1ABC FN42");
        station.command(Command::Send(Step::Tx3, None));
        assert_eq!(station.qso.as_ref().unwrap().message(), "W9XYZ K1ABC R-07");
        station.command(Command::Send(Step::Tx5, None));
        station.command(Command::Halt);
        assert!(station.qso.is_none());
        // The same station again carries on the same contact.
        station.command(Command::Send(Step::Tx4, Some(picked)));
        assert_eq!(station.qso.as_ref().unwrap().message(), "W9XYZ K1ABC RR73");
        station.command(Command::LogNow);
        station.command(Command::LogNow);
        let log = std::fs::read_to_string(&station.config.log_path).unwrap();
        assert_eq!(log.matches("<call:5>W9XYZ").count(), 1, "{log}");
        let view = station.view.lock().unwrap();
        assert_eq!(view.session, [("W9XYZ".to_string(), "20m")]);
        assert!(view.notice.as_ref().is_some_and(|(ok, text)| *ok && text.starts_with("Logged W9XYZ On 20m FT4")));
    }

    #[test]
    fn those_who_hear_us_come_first() {
        let (mut station, _played, _commands) = station("spots");
        station.tick();
        station.command(Command::Auto { cq: false, call: true });
        station.heard.add("N0AAA", "20m", "FT4", unix_ms() / 1000);
        let mut weak = heard(1, "CQ N0AAA DM79");
        weak.snr = -20.0;
        let now = unix_ms() / 7_500;
        let lines = vec![heard(now, "CQ W9XYZ EM48"), Line { start_ms: now * 7_500, ..weak }];
        station.decoded(Proto::Ft4, now * 7_500, lines, Duration::ZERO);
        assert_eq!(partner(&station).as_deref(), Some("N0AAA"));
    }

    #[test]
    fn watched_stations_are_announced_once() {
        let (mut station, _played, _commands) = station("watch");
        station.tick();
        station.config.watch.grids = "EM48".into();
        station.decoded(Proto::Ft4, 0, vec![heard(0, "CQ W9XYZ EM48"), heard(0, "CQ N0AAA DM79")], Duration::ZERO);
        station.decoded(Proto::Ft4, 15_000, vec![heard(2, "K2DEF W9XYZ -05")], Duration::ZERO);
        let view = station.view.lock().unwrap();
        assert_eq!(view.alerts.len(), 1);
        assert_eq!((view.alerts[0].call.as_str(), view.alerts[0].reason.as_str()), ("W9XYZ", "Grid EM48"));
        // The later message has no grid, but it is the same station.
        assert!(view.lines.back().unwrap().tags.watched);
    }

    #[test]
    fn waits_while_the_station_called_works_another() {
        let (mut station, played, _commands) = station("hold");
        station.command(Command::Answer(heard(1, "CQ W9XYZ EM48")));
        hear(&mut station, &["N0AAA W9XYZ -05"]);
        assert!(station.hold.is_some(), "they answered someone else");
        for _ in 0..50 {
            station.tick();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(played.try_recv().is_err(), "nothing is sent meanwhile");
        hear(&mut station, &["N0AAA W9XYZ RR73"]);
        assert!(station.hold.is_none(), "they are signing off");
        hear(&mut station, &["N0AAA W9XYZ -05"]);
        hear(&mut station, &[]);
        assert!(station.hold.is_some());
        hear(&mut station, &[]);
        assert!(station.hold.is_none(), "not heard twice, so try again");
        station.command(Command::Send(Step::Tx1, None));
        hear(&mut station, &["N0AAA W9XYZ -05"]);
        assert!(station.hold.is_none(), "the operator said to send");
    }

    #[test]
    fn focus_narrows_the_filter_and_puts_it_back() {
        let (mut station, _played, commands) = station("focus");
        let filters = |station: &mut Station| {
            station.tick();
            std::thread::sleep(Duration::from_millis(100));
            commands.try_iter().filter(|c| c.starts_with("filt ")).collect::<Vec<_>>()
        };
        station.command(Command::Focus(true));
        assert!(filters(&mut station).is_empty(), "there is nobody to focus on");
        station.command(Command::Answer(heard(1, "CQ W9XYZ EM48")));
        // Nothing goes on the air, whatever the clock says: the filter waits while it does.
        station.hold = Some(Instant::now());
        assert!(filters(&mut station).is_empty(), "off until asked for");
        station.command(Command::Focus(true));
        assert_eq!(filters(&mut station), ["filt 0 750 1050"]);
        station.command(Command::Rx(920.0));
        assert!(filters(&mut station).is_empty(), "a small drift");
        station.command(Command::Rx(1500.0));
        assert_eq!(filters(&mut station), ["filt 0 1350 1650"]);
        station.command(Command::Drop);
        assert_eq!(filters(&mut station), ["filt 0 100 2900"], "back to what it was");
        station.command(Command::Answer(heard(1, "CQ N0AAA DM79")));
        assert!(filters(&mut station).is_empty(), "the next contact starts wide");
    }

    #[test]
    fn waits_for_their_period_to_be_decoded_before_sending() {
        let at = |period: u64, into: u64| period * 15_000 + into;
        // Period 10 is ours; 9 was theirs and 7 is the last one decoded.
        assert!(await_decode(at(7, 0), at(10, 100), Proto::Ft8), "still decoding");
        assert!(!await_decode(at(9, 0), at(10, 100), Proto::Ft8), "it is in");
        assert!(!await_decode(at(7, 0), at(10, 1_800), Proto::Ft8), "too late to wait");
        assert!(!await_decode(at(2, 0), at(10, 100), Proto::Ft8), "nothing is being decoded");
        assert!(!await_decode(0, at(10, 100), Proto::Ft8));
    }

    #[test]
    fn the_watchdog_starts_again_when_the_exchange_moves_on() {
        let (mut station, _played, _commands) = station("moveon");
        station.tick();
        station.command(Command::Answer(heard(1, "CQ W9XYZ EM48")));
        station.progressed = Instant::now() - Duration::from_secs(50);
        hear(&mut station, &["K1ABC W9XYZ -05"]);
        assert!(station.progressed.elapsed() < Duration::from_secs(5), "a report moves it on");
        station.progressed = Instant::now() - Duration::from_secs(50);
        hear(&mut station, &["K1ABC W9XYZ -05"]);
        assert!(station.progressed.elapsed() >= Duration::from_secs(50), "a repeat does not");
        hear(&mut station, &["K1ABC W9XYZ RR73"]);
        assert!(station.progressed.elapsed() < Duration::from_secs(5), "their RR73 moves it on");
    }

    #[test]
    fn a_silent_station_is_given_up_and_automation_carries_on() {
        let (mut station, _played, _commands) = station("watchdog");
        station.tick();
        station.command(Command::Auto { cq: true, call: false });
        station.command(Command::Answer(heard(1, "CQ W9XYZ EM48")));
        station.progressed = Instant::now() - Duration::from_secs(61);
        station.tick();
        assert_eq!(station.qso.as_ref().unwrap().step, Step::Tx1, "decodes get a chance first");
        station.progressed = Instant::now() - Duration::from_secs(91);
        station.tick();
        assert_eq!(station.qso.as_ref().unwrap().step, Step::Cq);
        assert!(station.auto.cq && station.auto.skipped("W9XYZ", unix_ms()));
    }

    #[test]
    fn auto_call_prefers_those_who_hear_us_only_if_asked() {
        for (prefer, first) in [(true, "N0AAA"), (false, "W9XYZ")] {
            let (mut station, _played, _commands) = station(if prefer { "prefer" } else { "noprefer" });
            station.tick();
            station.config.filter.prefer_heard = prefer;
            station.command(Command::Auto { cq: false, call: true });
            station.heard.add("N0AAA", "20m", "FT4", unix_ms() / 1000);
            let now = unix_ms() / 7_500;
            let mut weak = heard(now, "CQ N0AAA DM79");
            weak.snr = -20.0;
            station.decoded(Proto::Ft4, now * 7_500, vec![heard(now, "CQ W9XYZ EM48"), weak], Duration::ZERO);
            assert_eq!(partner(&station).as_deref(), Some(first));
        }
    }

    /// Closing the window drops the handle; that has to end the station.
    #[test]
    fn closing_the_window_ends_the_station() {
        let (address, _commands) = fake("DIGU");
        let handle = start(config("close", address), egui::Context::default());
        std::thread::sleep(Duration::from_millis(300));
        let (done_tx, done) = mpsc::channel();
        std::thread::spawn(move || {
            drop(handle);
            let _ = done_tx.send(());
        });
        assert!(done.recv_timeout(Duration::from_secs(10)).is_ok(), "the station did not stop");
    }

    #[test]
    fn speaks_to_a_udp_listener() {
        let listener = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        listener.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let (mut station, _played, _commands) = station("udp");
        station.config.udp_on = true;
        station.config.udp_server = listener.local_addr().unwrap().to_string();
        station.open_udp();
        station.tick();
        let mut buffer = [0u8; 4096];
        let mut next = || {
            let (n, from) = listener.recv_from(&mut buffer).expect("a datagram");
            (buffer[..n].to_vec(), from)
        };
        let (heartbeat, station_address) = next();
        assert_eq!((kind(&heartbeat), kind(&next().0)), (0, 1));
        hear(&mut station, &["CQ W9XYZ EM48"]);
        assert_eq!(kind(&next().0), 2);
        let time_ms = day_ms(station.view.lock().unwrap().lines[0].start_ms);
        let serve = |station: &mut Station, datagram: Vec<u8>| {
            listener.send_to(&datagram, station_address).unwrap();
            std::thread::sleep(Duration::from_millis(50));
            station.serve_udp();
        };
        serve(&mut station, reply(time_ms, "CQ W9XYZ EM48"));
        assert!(station.qso.is_none(), "replies are refused until allowed");
        station.config.udp_accept = true;
        serve(&mut station, reply(time_ms, "CQ N0AAA DM79"));
        assert!(station.qso.is_none(), "only real decodes can be answered");
        serve(&mut station, reply(time_ms, "CQ W9XYZ EM48"));
        assert_eq!(partner(&station).as_deref(), Some("W9XYZ"));
        serve(&mut station, halt(false));
        assert!(station.qso.is_none());

        // A logged contact is announced both ways.
        let done = Partner { call: "W9XYZ".into(), grid: "EM48".into(), sent: Some(-7), received: Some(-9), started: 1_798_000_000 };
        station.write_log(&done);
        let mut kinds = Vec::new();
        while !kinds.contains(&12) {
            kinds.push(kind(&next().0));
        }
        assert!(kinds.contains(&5), "{kinds:?}");
    }

    #[test]
    fn hops_between_chosen_bands_when_idle() {
        let (mut station, _played, commands) = station("hop");
        station.tick();
        station.command(Command::Hop(true));
        hear(&mut station, &[]);
        station.hop_since = Some(Instant::now() - Duration::from_secs(61));
        hear(&mut station, &[]);
        let start = Instant::now();
        while station.mhz() != Some(7.0475) {
            assert!(start.elapsed() < Duration::from_secs(5), "did not retune: {:?}", station.mhz());
            std::thread::sleep(Duration::from_millis(10));
        }
        station.tick();
        assert_eq!(station.band, Some("40m"));
        assert!(commands.try_iter().any(|c| c == "slice tune 0 7.047500"));
    }

    /// A whole CQ contact in FT4, in real time, against the simulated radio.
    #[test]
    fn calls_cq_works_a_caller_and_logs_it() {
        let (address, commands) = fake("DIGU");
        let config = config("station", address);
        let dir = config.log_path.parent().unwrap().to_path_buf();
        let view = Arc::new(Mutex::new(View::default()));
        let mut station = Station::new(config, view.clone(), Arc::new(Mutex::new(Waterfall::new())), mpsc::channel().0);
        let (played_tx, played) = mpsc::channel();
        station.transmitter = Transmitter::start(station.radio.keyer(), move || Ok(Fake(played_tx)));
        wait_ready(&station.radio);

        station.command(Command::CallCq);
        let cq = until_transmitting(&mut station, &played);
        let took = Duration::from_millis(100);
        station.decoded(Proto::Ft4, (cq + 1) * 7_500, vec![heard(cq + 1, "K1ABC W9XYZ EM48")], took);
        let report = until_transmitting(&mut station, &played);
        station.decoded(Proto::Ft4, (report + 1) * 7_500, vec![heard(report + 1, "K1ABC W9XYZ R-11")], took);
        let rr73 = until_transmitting(&mut station, &played);
        station.decoded(Proto::Ft4, (rr73 + 1) * 7_500, vec![heard(rr73 + 1, "K1ABC W9XYZ 73")], took);

        assert!(station.qso.is_none(), "transmit should be off after the contact");
        let sent: Vec<String> = view.lock().unwrap().lines.iter().filter(|l| l.ours).map(|l| l.text.clone()).collect();
        assert_eq!(sent, ["CQ K1ABC FN42", "W9XYZ K1ABC -07", "W9XYZ K1ABC RR73"]);
        let log = std::fs::read_to_string(dir.join("log.adi")).unwrap();
        assert!(log.contains("<call:5>W9XYZ <gridsquare:4>EM48 <mode:4>MFSK <submode:3>FT4 <rst_sent:3>-07 <rst_rcvd:3>-11"), "{log}");
        assert_eq!(log.matches("<eor>").count(), 1);
        drop(station);
        std::thread::sleep(Duration::from_millis(100));
        let keys: Vec<String> = commands.try_iter().filter(|c| c.starts_with("xmit")).collect();
        assert_eq!(keys.iter().filter(|c| *c == "xmit 1").count(), 3, "{keys:?}");
        assert_eq!(keys.last().map(String::as_str), Some("xmit 0"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
