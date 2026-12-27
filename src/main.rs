//! FT8/FT4 station, plus the phase 0 tools that compare mfsk-core with jt9.
//!
//!   modemaster-rs                                                      (the station window)
//!   modemaster-rs devices
//!   modemaster-rs record  <dir> [--slots 40] [--device "DAX RX 1"]     (receive only)
//!   modemaster-rs synth   <dir>                                        (noisy test slots)
//!   modemaster-rs compare <dir> [--ap] [--jt9 D:\WSJT\wsjtz\bin\jt9.exe]

mod app;
mod band;
mod config;
mod cty;
mod log;
mod pota;
mod psk;
mod radio;
mod seq;
mod tx;
mod udp;
mod watch;
mod audio;
mod auto;
mod clock;
mod compare;
mod station;
mod style;
mod record;
mod slot;
mod spot;
mod spots;
mod synth;
mod waterfall;

use std::path::PathBuf;

use mfsk_core::decoder::ApMode;

/// Sample rate of every WAV file and decoder input.
const RATE: u32 = 12_000;
/// One FT8 T/R period.
const SLOT_SECS: u64 = 15;
const SLOT_SAMPLES: usize = (RATE as u64 * SLOT_SECS) as usize;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let option = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let dir = || -> Result<PathBuf> { Ok(args.get(1).ok_or("missing <dir>")?.into()) };

    match args.first().map(String::as_str) {
        None => app::run().map_err(|e| e.to_string().into()),
        Some("devices") => record::list(),
        Some("record") => {
            let slots = option("--slots").map_or(Ok(40), |s| s.parse())?;
            let device = option("--device").unwrap_or_else(|| "DAX RX 1".into());
            record::run(&dir()?, &device, slots)
        }
        Some("synth") => synth::run(&dir()?),
        Some("compare") => {
            let jt9 = option("--jt9").unwrap_or_else(|| r"D:\WSJT\wsjtz\bin\jt9.exe".into());
            let ap = if args.iter().any(|a| a == "--ap") { ApMode::Full } else { ApMode::Off };
            compare::run(&dir()?, &PathBuf::from(jt9), ap)
        }
        _ => Err("usage: modemaster-rs [devices | record <dir> | synth <dir> | compare <dir>]".into()),
    }
}

fn write_wav(path: &std::path::Path, samples: &[i16]) -> Result<()> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut wav = hound::WavWriter::create(path, spec)?;
    for &s in samples {
        wav.write_sample(s)?;
    }
    wav.finalize()?;
    Ok(())
}
