//! Record UTC-aligned 15 s slots from a sound card input. Never transmits.

use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use crate::slot::{utc_name, SlotBuffer};
use crate::{audio, write_wav, Result};

pub fn list() -> Result<()> {
    audio::input_devices().iter().for_each(|d| println!("{d}"));
    Ok(())
}

pub fn run(dir: &Path, wanted: &str, slots: usize) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let (tx, rx) = mpsc::channel();
    let _stream = audio::open(
        wanted,
        move |chunk| {
            let _ = tx.send(chunk);
        },
        |e| eprintln!("audio error: {e}"),
    )?;
    println!("recording {slots} slots from {wanted}");

    let mut buffer = SlotBuffer::new(15_000, 15_000);
    let mut peak = 0i16;
    let mut n = 0;
    while n < slots {
        let chunk = rx.recv_timeout(Duration::from_secs(5)).map_err(|_| "no audio arriving")?;
        let Some(slot) = buffer.push(&chunk.samples, chunk.at) else { continue };
        n += 1;
        let slot_peak = slot.samples.iter().map(|s| s.saturating_abs()).max().unwrap_or(0);
        peak = peak.max(slot_peak);
        let name = utc_name(slot.start_ms / 1000);
        write_wav(&dir.join(format!("{name}.wav")), &slot.samples)?;
        println!("{n:3}/{slots}  {name}  peak {slot_peak}");
    }
    if peak < 100 {
        println!("warning: the audio was nearly silent; check the slice's DAX channel");
    }
    Ok(())
}
