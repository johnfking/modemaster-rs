//! The transmit thread. It alone keys the radio, and it always unkeys on its
//! own, whatever the rest of the program is doing.

use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use mfsk_core::prelude::*;

use crate::band::Proto;
use crate::radio::Keyer;

pub const TX_RATE: u32 = 48_000;
/// Time between keying and the first audio.
const LEAD: Duration = Duration::from_millis(150);
/// Time the key is held after the last audio.
const TAIL: Duration = Duration::from_millis(200);

/// The audio for one period: (samples at [`TX_RATE`], how far into the period it starts).
pub fn waveform(proto: Proto, message: &str, hz: f32, level: f32) -> Result<(Vec<f32>, Duration), String> {
    // A compound call only fits a standard message as a hash, in angle brackets.
    let hashed = || {
        let mut words: Vec<String> = message.split(' ').map(String::from).collect();
        if let Some(w) = words.iter_mut().find(|w| w.contains('/')) {
            *w = format!("<{w}>");
        }
        words.join(" ")
    };
    let encoded = encode(proto.mode(), message)
        .or_else(|_| encode(proto.mode(), &hashed()))
        .map_err(|e| format!("cannot send {message:?}: {e:?}"))?;
    let samples = encoded.synthesize(&TxAudio::new(TX_RATE, hz).amplitude(level));
    let offset = encoded.tx_buffer_start(TX_RATE) as f64 / TX_RATE as f64;
    Ok((samples, Duration::from_secs_f64(offset)))
}

/// Where transmit audio goes.
pub trait Sink {
    fn play(&mut self, samples: Vec<f32>) -> Result<(), String>;
    fn silence(&mut self);
}

pub struct Card {
    queue: Arc<Mutex<VecDeque<f32>>>,
    _stream: cpal::Stream,
}

impl Card {
    /// The output whose name contains `wanted`. There is deliberately no fallback:
    /// transmit audio must not end up on the speakers.
    pub fn open(wanted: &str) -> Result<Self, String> {
        if cfg!(test) {
            return Err(format!("no output device containing {wanted:?}"));
        }
        let text = |e: &dyn std::fmt::Display| e.to_string();
        let device = cpal::default_host()
            .output_devices()
            .map_err(|e| text(&e))?
            .find(|d| d.name().is_ok_and(|n| n.contains(wanted)))
            .ok_or_else(|| format!("no output device containing {wanted:?}"))?;
        let mut config = device.default_output_config().map_err(|e| text(&e))?;
        if config.sample_rate().0 != TX_RATE || config.sample_format() != cpal::SampleFormat::F32 {
            let offered = device.supported_output_configs().map_err(|e| text(&e))?;
            config = crate::audio::at_48k(offered).unwrap_or(config);
        }
        if config.sample_rate().0 != TX_RATE || config.sample_format() != cpal::SampleFormat::F32 {
            return Err(format!("{wanted} must be 48000 Hz float, not {} Hz {:?}", config.sample_rate().0, config.sample_format()));
        }
        let channels = config.channels() as usize;
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let shared = queue.clone();
        let stream = device
            .build_output_stream(
                &config.into(),
                move |out: &mut [f32], _: &cpal::OutputCallbackInfo| {
                    let mut q = shared.lock().unwrap();
                    for frame in out.chunks_mut(channels) {
                        frame.fill(q.pop_front().unwrap_or(0.0));
                    }
                },
                |e| eprintln!("transmit audio: {e}"),
                None,
            )
            .map_err(|e| text(&e))?;
        stream.play().map_err(|e| text(&e))?;
        Ok(Self { queue, _stream: stream })
    }
}

impl Sink for Card {
    fn play(&mut self, samples: Vec<f32>) -> Result<(), String> {
        *self.queue.lock().unwrap() = samples.into();
        Ok(())
    }
    fn silence(&mut self) {
        self.queue.lock().unwrap().clear();
    }
}

pub struct Burst {
    pub samples: Vec<f32>,
    /// From now until the first sample should play.
    pub delay: Duration,
}

enum Command {
    Send(Burst),
    Halt,
}

pub struct Transmitter {
    commands: Sender<Command>,
    errors: Receiver<String>,
    on_air: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Transmitter {
    /// `open` runs on the transmit thread, as sound streams cannot move between threads.
    pub fn start<S: Sink>(keyer: Keyer, open: impl FnOnce() -> Result<S, String> + Send + 'static) -> Self {
        let (commands, rx) = mpsc::channel();
        let (error_tx, errors) = mpsc::channel();
        let on_air = Arc::new(AtomicBool::new(false));
        let flag = on_air.clone();
        let thread = std::thread::spawn(move || {
            let mut sink = match open() {
                Ok(s) => s,
                Err(e) => {
                    let _ = error_tx.send(e);
                    return;
                }
            };
            while let Ok(command) = rx.recv() {
                let Command::Send(burst) = command else { continue };
                if let Err(e) = transmit(&keyer, &mut sink, &rx, &flag, burst) {
                    let _ = error_tx.send(e);
                }
            }
        });
        Self { commands, errors, on_air, thread: Some(thread) }
    }

    pub fn send(&self, burst: Burst) {
        let _ = self.commands.send(Command::Send(burst));
    }

    pub fn halt(&self) {
        let _ = self.commands.send(Command::Halt);
    }

    pub fn on_air(&self) -> bool {
        self.on_air.load(Ordering::SeqCst)
    }

    pub fn error(&self) -> Option<String> {
        self.errors.try_recv().ok()
    }
}

impl Drop for Transmitter {
    fn drop(&mut self) {
        self.halt();
        // Closing the channel ends the thread; wait so the unkey is sent.
        self.commands = mpsc::channel().0;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// True if told to stop (or the program is going away) before `deadline`.
fn halted(rx: &Receiver<Command>, keyer: &Keyer, deadline: Instant) -> bool {
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left.min(Duration::from_millis(50))) {
            Ok(Command::Halt) | Err(RecvTimeoutError::Disconnected) => return true,
            // A second burst while one is in progress is dropped.
            Ok(Command::Send(_)) => {}
            Err(RecvTimeoutError::Timeout) => {}
        }
        if keyer.error().is_some() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
    }
}

fn transmit<S: Sink>(keyer: &Keyer, sink: &mut S, rx: &Receiver<Command>, on_air: &AtomicBool, burst: Burst) -> Result<(), String> {
    let start = Instant::now() + burst.delay;
    let length = Duration::from_secs_f64(burst.samples.len() as f64 / TX_RATE as f64);
    if halted(rx, keyer, start.checked_sub(LEAD).unwrap_or(start)) {
        return Ok(());
    }
    keyer.key(true)?;
    on_air.store(true, Ordering::SeqCst);
    let result = (|| {
        if halted(rx, keyer, start) {
            return Ok(());
        }
        sink.play(burst.samples)?;
        halted(rx, keyer, Instant::now() + length + TAIL);
        Ok(())
    })();
    sink.silence();
    let unkeyed = keyer.key(false);
    on_air.store(false, Ordering::SeqCst);
    result.and(unkeyed).and_then(|()| keyer.error().map_or(Ok(()), Err))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::audio::Decimator;
    use crate::radio::{self, Radio};

    /// Encode, decimate as the receive path does, and decode again.
    fn loopback(proto: Proto, message: &str) -> Vec<String> {
        let (samples, offset) = waveform(proto, message, 1500.0, 0.5).unwrap();
        let mut at_48k = vec![0.0f32; (proto.period_ms() * 48) as usize];
        let start = (offset.as_secs_f64() * 48_000.0) as usize;
        at_48k[start..start + samples.len()].copy_from_slice(&samples);
        let mut audio = Vec::new();
        Decimator::new(4).process(&at_48k, &mut audio);
        audio.resize((proto.period_ms() * 12) as usize, 0);
        let mut decoder = AnyDecoder::with_defaults(proto.mode());
        decoder.decode(&SlotInput::i16(&audio)).rows.iter().map(|r| r.decoded.text.trim().to_string()).collect()
    }

    #[test]
    fn what_we_send_decodes_in_both_modes() {
        for proto in [Proto::Ft8, Proto::Ft4] {
            for message in ["CQ K1ABC FN42", "W9XYZ K1ABC R-08", "W9XYZ K1ABC RR73"] {
                assert_eq!(loopback(proto, message), [message], "{}", proto.label());
            }
        }
    }

    pub struct Fake(pub Sender<usize>);
    impl Sink for Fake {
        fn play(&mut self, samples: Vec<f32>) -> Result<(), String> {
            self.0.send(samples.len()).map_err(|e| e.to_string())
        }
        fn silence(&mut self) {}
    }

    fn rig() -> (Radio, Transmitter, Receiver<String>, Receiver<usize>) {
        let (address, commands) = radio::tests::fake("DIGU");
        let radio = Radio::connect(&address);
        radio::tests::wait_ready(&radio);
        let (played_tx, played) = mpsc::channel();
        let tx = Transmitter::start(radio.keyer(), move || Ok(Fake(played_tx)));
        (radio, tx, commands, played)
    }

    fn keys(commands: &Receiver<String>) -> Vec<String> {
        std::thread::sleep(Duration::from_millis(150));
        commands.try_iter().filter(|c| c.starts_with("xmit")).collect()
    }

    #[test]
    fn keys_plays_and_unkeys() {
        let (_radio, tx, commands, played) = rig();
        tx.send(Burst { samples: vec![0.0; 4800], delay: Duration::from_millis(200) });
        assert_eq!(played.recv_timeout(Duration::from_secs(2)), Ok(4800));
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(keys(&commands), ["xmit 1", "xmit 0"]);
        assert!(!tx.on_air());
    }

    #[test]
    fn halting_unkeys_at_once() {
        let (_radio, tx, commands, played) = rig();
        tx.send(Burst { samples: vec![0.0; 48_000 * 10], delay: Duration::ZERO });
        played.recv_timeout(Duration::from_secs(2)).unwrap();
        tx.halt();
        assert_eq!(keys(&commands), ["xmit 1", "xmit 0"]);
    }

    #[test]
    fn closing_the_program_unkeys() {
        let (_radio, tx, commands, played) = rig();
        tx.send(Burst { samples: vec![0.0; 48_000 * 10], delay: Duration::ZERO });
        played.recv_timeout(Duration::from_secs(2)).unwrap();
        drop(tx);
        assert_eq!(keys(&commands), ["xmit 1", "xmit 0"]);
    }

    #[test]
    fn halting_before_the_start_never_keys() {
        let (_radio, tx, commands, _played) = rig();
        tx.send(Burst { samples: vec![0.0; 480], delay: Duration::from_secs(5) });
        tx.halt();
        assert!(keys(&commands).is_empty());
    }
}
