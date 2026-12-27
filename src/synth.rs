//! Synthetic crowded-band slots, to exercise the comparison without a radio.
//! The encoder is mfsk-core's own, so these results are a harness check and a
//! rough sensitivity look, not proof; on-air recordings decide.

use std::path::Path;

use mfsk_core::prelude::*;

use crate::{write_wav, Result, RATE, SLOT_SAMPLES};

const SLOTS: usize = 20;
const SIGNALS: usize = 30;
const NOISE_RMS: f64 = 1000.0;

/// xorshift64*: repeatable without pulling in a dependency.
struct Rng(u64);

impl Rng {
    fn unit(&mut self) -> f64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
    }
    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + self.unit() * (hi - lo)
    }
    fn gauss(&mut self) -> f64 {
        (-2.0 * (1.0 - self.unit()).ln()).sqrt() * (std::f64::consts::TAU * self.unit()).cos()
    }
}

pub fn run(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut rng = Rng(0x5EED);
    // Noise power in the 2500 Hz reference bandwidth used for FT8 SNR.
    let noise_2500 = NOISE_RMS * NOISE_RMS * 2500.0 / (RATE as f64 / 2.0);

    for slot in 0..SLOTS {
        let mut audio: Vec<f64> = (0..SLOT_SAMPLES).map(|_| NOISE_RMS * rng.gauss()).collect();
        for n in 0..SIGNALS {
            let letter = |i: usize| (b'A' + (i % 26) as u8) as char;
            let text = format!("CQ K{}{}{}{} FN{:02}", n % 10, letter(slot), letter(n), letter(n / 26 + slot), (slot + n) % 100);
            let freq = rng.range(250.0, 2850.0) as f32;
            let snr_db = rng.range(-24.0, 0.0);
            let amp = (2.0 * noise_2500 * 10f64.powf(snr_db / 10.0)).sqrt();
            let tx = encode(Mode::Ft8, &text).map_err(|e| format!("encode {text:?}: {e:?}"))?;
            let wave = tx.synthesize_i16(&TxAudio::new(RATE, freq), 20_000);
            let start = tx.tx_buffer_start(RATE) as i64 + (rng.range(-0.3, 0.8) * RATE as f64) as i64;
            for (i, &s) in wave.iter().enumerate() {
                let at = start + i as i64;
                if (0..SLOT_SAMPLES as i64).contains(&at) {
                    audio[at as usize] += amp * s as f64 / 20_000.0;
                }
            }
        }
        let samples: Vec<i16> = audio.iter().map(|&x| x.round().clamp(-32768.0, 32767.0) as i16).collect();
        write_wav(&dir.join(format!("000101_{:02}{:02}{:02}.wav", slot / 240, slot / 4 % 60, slot % 4 * 15)), &samples)?;
    }
    println!("wrote {SLOTS} slots of {SIGNALS} signals each to {}", dir.display());
    Ok(())
}
