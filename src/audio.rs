//! Sound card input at 12 kHz. Receive only: nothing here can open an output.

use std::time::SystemTime;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::{Result, RATE};

pub fn input_devices() -> Vec<String> {
    cpal::default_host()
        .input_devices()
        .map(|d| d.filter_map(|d| d.name().ok()).collect())
        .unwrap_or_default()
}

/// A block of 12 kHz mono samples and the wall-clock time it arrived.
pub struct Chunk {
    pub samples: Vec<i16>,
    pub at: SystemTime,
}

/// The float configuration at 48 kHz with the fewest channels, if the device has one.
pub fn at_48k(configs: impl Iterator<Item = cpal::SupportedStreamConfigRange>) -> Option<cpal::SupportedStreamConfig> {
    let rate = cpal::SampleRate(48_000);
    configs
        .filter(|c| c.sample_format() == cpal::SampleFormat::F32)
        .filter(|c| c.min_sample_rate() <= rate && rate <= c.max_sample_rate())
        .min_by_key(|c| c.channels())
        .map(|c| c.with_sample_rate(rate))
}

/// Open the first input whose name contains `wanted`. Audio flows until the stream is dropped.
pub fn open(
    wanted: &str,
    mut sink: impl FnMut(Chunk) + Send + 'static,
    on_error: impl FnMut(String) + Send + 'static,
) -> Result<cpal::Stream> {
    // Tests never touch the sound system: build machines may not have one.
    if cfg!(test) {
        return Err(format!("no input device containing {wanted:?}").into());
    }
    let device = cpal::default_host()
        .input_devices()?
        .find(|d| d.name().is_ok_and(|n| n.contains(wanted)))
        .ok_or_else(|| format!("no input device containing {wanted:?}"))?;
    let mut config = device.default_input_config()?;
    // Linux often offers 44.1 kHz first even when the device can do 48.
    if config.sample_rate().0 % RATE != 0 || config.sample_format() != cpal::SampleFormat::F32 {
        config = at_48k(device.supported_input_configs()?).unwrap_or(config);
    }
    let rate = config.sample_rate().0;
    // Integer decimation keeps this simple; DAX and Windows run at 48 kHz.
    if rate % RATE != 0 {
        return Err(format!("device rate {rate} Hz is not a multiple of {RATE}").into());
    }
    if config.sample_format() != cpal::SampleFormat::F32 {
        return Err(format!("unsupported sample format {:?}", config.sample_format()).into());
    }
    let channels = config.channels() as usize;
    let mut decimator = Decimator::new((rate / RATE) as usize);
    let mut on_error = on_error;
    let stream = device.build_input_stream(
        &config.into(),
        move |data: &[f32], _: &cpal::InputCallbackInfo| {
            let at = SystemTime::now();
            // Left channel only.
            let mono: Vec<f32> = data.iter().step_by(channels).copied().collect();
            let mut samples = Vec::new();
            decimator.process(&mono, &mut samples);
            sink(Chunk { samples, at });
        },
        move |e| on_error(e.to_string()),
        None,
    )?;
    stream.play()?;
    Ok(stream)
}

/// Windowed-sinc low-pass followed by keeping every `factor`th sample.
pub struct Decimator {
    taps: Vec<f32>,
    history: Vec<f32>,
    factor: usize,
}

impl Decimator {
    pub fn new(factor: usize) -> Self {
        let n = 32 * factor + 1;
        let cutoff = 0.45 / factor as f32; // cycles per input sample
        let mid = (n / 2) as f32;
        let tau = std::f32::consts::TAU;
        let mut taps: Vec<f32> = (0..n)
            .map(|i| {
                let x = i as f32 - mid;
                let sinc = if x == 0.0 { 2.0 * cutoff } else { (tau * cutoff * x).sin() / (std::f32::consts::PI * x) };
                let hamming = 0.54 - 0.46 * (tau * i as f32 / (n - 1) as f32).cos();
                sinc * hamming
            })
            .collect();
        let gain: f32 = taps.iter().sum();
        taps.iter_mut().for_each(|t| *t /= gain);
        Self { taps, history: Vec::new(), factor }
    }

    pub fn process(&mut self, input: &[f32], out: &mut Vec<i16>) {
        self.history.extend_from_slice(input);
        let mut start = 0;
        while start + self.taps.len() <= self.history.len() {
            let y: f32 = self.taps.iter().zip(&self.history[start..]).map(|(t, x)| t * x).sum();
            out.push((y.clamp(-1.0, 1.0) * 32767.0) as i16);
            start += self.factor;
        }
        self.history.drain(..start);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimator_passes_audio_and_rejects_aliases() {
        let rms = |hz: f32| {
            let input: Vec<f32> = (0..48_000).map(|i| 0.5 * (std::f32::consts::TAU * hz * i as f32 / 48_000.0).sin()).collect();
            let mut out = Vec::new();
            Decimator::new(4).process(&input, &mut out);
            (out.iter().map(|&s| (s as f32 / 32767.0).powi(2)).sum::<f32>() / out.len() as f32).sqrt()
        };
        assert!((rms(1500.0) - 0.3536).abs() < 0.01);
        assert!(rms(9000.0) < 0.01);
    }
}
