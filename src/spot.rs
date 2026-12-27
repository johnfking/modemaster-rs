//! Finding a quiet place in the passband to transmit.

use rustfft::num_complex::Complex;
use rustfft::FftPlanner;

const SIZE: usize = 4096;
/// Bins up to 3 kHz at 12000 samples per second.
pub const BINS: usize = 1025;
const BIN_HZ: f32 = 12_000.0 / SIZE as f32;
/// The range a tone is chosen from.
const LOW_HZ: f32 = 500.0;
const HIGH_HZ: f32 = 2600.0;
/// Room left on each side of our signal.
const GUARD_HZ: f32 = 15.0;
/// Power, over the typical level, below which the present tone is good enough.
const QUIET: f32 = 2.5;

pub fn bin(hz: f32) -> usize {
    ((hz / BIN_HZ) as usize).min(BINS - 1)
}

/// Average power in each bin over a slot, ignoring silent padding.
pub fn spectrum(samples: &[i16]) -> Vec<f32> {
    let fft = FftPlanner::new().plan_fft_forward(SIZE);
    let mut power = vec![0.0; BINS];
    let mut frames = 0;
    for frame in samples.chunks_exact(SIZE).filter(|f| f.iter().any(|&s| s != 0)) {
        let mut data: Vec<Complex<f32>> = frame
            .iter()
            .enumerate()
            .map(|(i, &s)| {
                let hann = 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / SIZE as f32).cos();
                Complex::new(f32::from(s) * hann, 0.0)
            })
            .collect();
        fft.process(&mut data);
        power.iter_mut().zip(&data).for_each(|(p, c)| *p += c.norm_sqr());
        frames += 1;
    }
    if frames > 0 {
        power.iter_mut().for_each(|p| *p /= frames as f32);
    }
    power
}

/// The most seen in each bin over several slots.
pub fn merge<'a>(mut spectra: impl Iterator<Item = &'a [f32]>) -> Option<Vec<f32>> {
    let mut out = spectra.next()?.to_vec();
    for s in spectra {
        out.iter_mut().zip(s).for_each(|(a, b)| *a = a.max(*b));
    }
    Some(out)
}

/// The lowest tone for a signal `width` Hz wide: `current` if it is quiet, else
/// the quietest place, the nearer of equals.
pub fn clear_tone(power: &[f32], width: f32, current: f32) -> f32 {
    let mut sorted = power[bin(LOW_HZ)..bin(HIGH_HZ)].to_vec();
    sorted.sort_by(f32::total_cmp);
    let typical = sorted[sorted.len() / 2];
    let loudest = |hz: f32| power[bin(hz - GUARD_HZ)..=bin(hz + width + GUARD_HZ)].iter().copied().fold(0.0, f32::max);
    if (LOW_HZ..=HIGH_HZ).contains(&current) && loudest(current) <= typical * QUIET {
        return current;
    }
    let score = |hz: f32| (loudest(hz).max(typical * QUIET), (hz - current).abs());
    (0..)
        .map(|i| LOW_HZ + 10.0 * i as f32)
        .take_while(|hz| *hz <= HIGH_HZ)
        .min_by(|a, b| {
            let (a, b) = (score(*a), score(*b));
            a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1))
        })
        .unwrap_or(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_a_quiet_tone_and_leaves_a_busy_one() {
        // Weak noise, with a carrier at 1500 Hz.
        let mut seed = 1u32;
        let samples: Vec<i16> = (0..12_000 * 12)
            .map(|i| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                let noise = (seed >> 16) as f32 / 65_536.0 * 200.0 - 100.0;
                (noise + 3000.0 * (std::f32::consts::TAU * 1500.0 * i as f32 / 12_000.0).sin()) as i16
            })
            .collect();
        let power = spectrum(&samples);
        assert_eq!(clear_tone(&power, 50.0, 900.0), 900.0);
        let moved = clear_tone(&power, 50.0, 1480.0);
        assert!(moved + 50.0 < 1500.0 || moved > 1500.0, "{moved}");
        assert!((moved - 1480.0).abs() < 100.0, "moved further than needed: {moved}");
    }
}
