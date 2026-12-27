//! Decode every WAV with jt9 and with mfsk-core, and report who heard what.
//! Each file is decoded from a fresh state by both, so neither side benefits
//! from callsigns or a-priori information carried over from earlier slots.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use mfsk_core::decoder::ApMode;
use mfsk_core::prelude::*;

use crate::Result;

/// Message text to reported SNR in dB.
type Decodes = BTreeMap<String, i32>;

pub fn run(dir: &Path, jt9: &Path, ap: ApMode) -> Result<()> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("wav")))
        .collect();
    files.sort();
    if files.is_empty() {
        return Err(format!("no .wav files in {}", dir.display()).into());
    }
    // jt9 drops wisdom and state files where it is told to; keep them out of the way.
    let scratch = std::env::temp_dir().join("modemaster-rs-jt9");
    std::fs::create_dir_all(&scratch)?;

    let (lo, hi) = AnyDecoder::with_defaults(Mode::Ft8).params().band_hz;
    let (mut total_jt9, mut total_ours, mut total_both) = (0, 0, 0);
    let (mut secs_jt9, mut secs_ours) = (0.0, 0.0);
    let mut only_jt9 = Vec::new();
    let mut only_ours = Vec::new();

    println!("{:<20} {:>5} {:>9}", "file", "jt9", "mfsk-core");
    for file in &files {
        let name = file.file_stem().unwrap_or_default().to_string_lossy().into_owned();

        let start = Instant::now();
        let theirs = run_jt9(jt9, file, &scratch, lo, hi)?;
        secs_jt9 += start.elapsed().as_secs_f64();

        let audio = read_wav(file)?;
        let start = Instant::now();
        let ours = run_ours(&audio, ap);
        secs_ours += start.elapsed().as_secs_f64();

        println!("{name:<20} {:>5} {:>9}", theirs.len(), ours.len());
        total_jt9 += theirs.len();
        total_ours += ours.len();
        total_both += theirs.keys().filter(|m| ours.contains_key(*m)).count();
        for (m, snr) in theirs.iter().filter(|(m, _)| !ours.contains_key(*m)) {
            only_jt9.push(format!("{name} {snr:>4} dB  {m}"));
        }
        for (m, snr) in ours.iter().filter(|(m, _)| !theirs.contains_key(*m)) {
            only_ours.push(format!("{name} {snr:>4} dB  {m}"));
        }
    }

    for (title, list) in [("only jt9", &only_jt9), ("only mfsk-core", &only_ours)] {
        println!("\n{title} ({}):", list.len());
        list.iter().for_each(|l| println!("  {l}"));
    }
    let n = files.len() as f64;
    println!("\n{} files, {lo}-{hi} Hz", files.len());
    println!("jt9        {total_jt9:>5} decodes, {:.2} s per file (includes process start)", secs_jt9 / n);
    println!("mfsk-core  {total_ours:>5} decodes, {:.2} s per file", secs_ours / n);
    println!("both       {total_both:>5}");
    Ok(())
}

fn run_jt9(jt9: &Path, file: &Path, scratch: &Path, lo: f32, hi: f32) -> Result<Decodes> {
    let out = Command::new(jt9)
        .args(["-8", "-d", "3", "-L", &lo.to_string(), "-H", &hi.to_string()])
        .arg("-a")
        .arg(scratch)
        .arg("-t")
        .arg(scratch)
        .arg(std::path::absolute(file)?)
        .current_dir(scratch)
        .output()?;
    let text = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() || !text.contains("<DecodeFinished>") {
        return Err(format!("jt9 failed on {}: {text}{}", file.display(), String::from_utf8_lossy(&out.stderr)).into());
    }
    Ok(text.lines().filter_map(parse_jt9_line).collect())
}

/// `HHMMSS SNR DT FREQ ~  MESSAGE`, optionally followed by an `aN` or `?` marker.
fn parse_jt9_line(line: &str) -> Option<(String, i32)> {
    let (head, message) = line.split_once(" ~ ")?;
    let snr = head.split_whitespace().nth(1)?.parse().ok()?;
    // jt9 pads the message to a fixed width before any marker.
    let message = message.trim_start();
    let message = message.split_once("   ").map_or(message, |(m, _)| m);
    Some((message.trim().to_string(), snr))
}

fn run_ours(audio: &[i16], ap: ApMode) -> Decodes {
    let mut decoder = AnyDecoder::with_defaults(Mode::Ft8);
    decoder.params_mut().ap = ap;
    let slot = decoder.decode(&SlotInput::i16(audio));
    slot.rows
        .iter()
        .map(|r| (r.decoded.text.trim().to_string(), r.decoded.snr_db.round() as i32))
        .collect()
}

fn read_wav(path: &Path) -> Result<Vec<i16>> {
    let mut wav = hound::WavReader::open(path)?;
    let spec = wav.spec();
    if spec.sample_rate != crate::RATE || spec.channels != 1 || spec.bits_per_sample != 16 {
        return Err(format!("{}: need 12 kHz mono 16-bit, got {spec:?}", path.display()).into());
    }
    Ok(wav.samples::<i16>().collect::<std::result::Result<_, _>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_jt9_output() {
        let plain = "000000  -7  0.2 1234 ~  CQ K1ABC FN42                         ";
        assert_eq!(parse_jt9_line(plain), Some(("CQ K1ABC FN42".into(), -7)));
        let marked = "000000 -21 -0.1  612 ~  W9XYZ K1ABC -12                     a2";
        assert_eq!(parse_jt9_line(marked), Some(("W9XYZ K1ABC -12".into(), -21)));
        assert_eq!(parse_jt9_line("<DecodeFinished>   0  3        0"), None);
    }
}
