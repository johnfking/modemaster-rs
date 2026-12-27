//! Scrolling FFT waterfall of the 12 kHz audio (adapted from Digi RS).

use std::sync::Arc;

use eframe::egui::{Color32, ColorImage};
use rustfft::{num_complex::Complex, Fft, FftPlanner};

use crate::RATE;

const FFT_N: usize = 4096;
const HOP: usize = 2048;
pub const MAX_HZ: f32 = 3500.0;
const BINS: usize = (MAX_HZ * FFT_N as f32 / RATE as f32) as usize;
/// About one minute of history at 5.9 rows a second.
const ROWS: usize = 352;

pub struct Waterfall {
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    buf: Vec<f32>,
    pixels: Vec<Color32>,
    /// Smoothed noise floor, dB; the colour scale follows it.
    floor: Option<f32>,
    /// Labelled lines, each with the number of rows written since it was made.
    marks: Vec<(usize, String)>,
    pub dirty: bool,
}

fn colour(t: f32) -> Color32 {
    const STOPS: [(f32, [u8; 3]); 6] = [
        (0.00, [5, 7, 18]),
        (0.22, [14, 36, 110]),
        (0.45, [24, 150, 200]),
        (0.68, [120, 225, 150]),
        (0.84, [250, 215, 80]),
        (1.00, [255, 80, 60]),
    ];
    let t = t.clamp(0.0, 1.0);
    let i = STOPS.iter().position(|s| t <= s.0).unwrap_or(5).max(1);
    let ((t0, a), (t1, b)) = (STOPS[i - 1], STOPS[i]);
    let f = (t - t0) / (t1 - t0);
    let mix = |k: usize| (a[k] as f32 + (b[k] as f32 - a[k] as f32) * f) as u8;
    Color32::from_rgb(mix(0), mix(1), mix(2))
}

impl Waterfall {
    pub fn new() -> Self {
        let window = (0..FFT_N)
            .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / (FFT_N - 1) as f32).cos())
            .collect();
        Self {
            fft: FftPlanner::new().plan_fft_forward(FFT_N),
            window,
            buf: Vec::new(),
            pixels: vec![colour(0.0); BINS * ROWS],
            floor: None,
            marks: Vec::new(),
            dirty: true,
        }
    }

    pub fn feed(&mut self, samples: &[i16]) {
        self.buf.extend(samples.iter().map(|&s| s as f32 / 32768.0));
        while self.buf.len() >= FFT_N {
            let mut data: Vec<Complex<f32>> =
                self.buf[..FFT_N].iter().zip(&self.window).map(|(&s, &w)| Complex::new(s * w, 0.0)).collect();
            self.fft.process(&mut data);
            let db: Vec<f32> = data[..BINS].iter().map(|c| 20.0 * (c.norm() / (FFT_N as f32 / 4.0) + 1e-9).log10()).collect();
            let quiet = crate::clock::median(db.clone()).unwrap_or(-120.0);
            let floor = self.floor.map_or(quiet, |f| f + 0.05 * (quiet - f));
            self.floor = Some(floor);
            // Scroll down one row and write the new one at the top.
            self.pixels.copy_within(0..BINS * (ROWS - 1), BINS);
            self.marks.iter_mut().for_each(|m| m.0 += 1);
            self.marks.retain(|m| m.0 < ROWS);
            for (pixel, db) in self.pixels.iter_mut().zip(db) {
                *pixel = colour((db - floor + 4.0) / 40.0);
            }
            self.buf.drain(..HOP);
            self.dirty = true;
        }
    }

    /// Draw a line here: what is above it arrives from now on.
    pub fn mark(&mut self, label: String) {
        // With no audio in between, only the latest change is worth showing.
        self.marks.retain(|m| m.0 > 0);
        self.marks.push((0, label));
    }

    /// Each mark's distance down the picture, 0 to 1, and its label.
    pub fn marks(&self) -> impl Iterator<Item = (f32, &str)> {
        self.marks.iter().map(|(row, label)| (*row as f32 / ROWS as f32, label.as_str()))
    }

    pub fn image(&self) -> ColorImage {
        ColorImage { size: [BINS, ROWS], pixels: self.pixels.clone() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_scroll_down_and_off() {
        let mut w = Waterfall::new();
        w.mark("20m".into());
        w.mark("40m".into());
        w.feed(&vec![0; FFT_N + HOP * 9]);
        assert_eq!(w.marks().collect::<Vec<_>>(), [(10.0 / ROWS as f32, "40m")]);
        w.feed(&vec![0; HOP * ROWS]);
        assert_eq!(w.marks().count(), 0);
    }
}
