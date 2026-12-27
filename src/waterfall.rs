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

type Stops = &'static [(f32, [u8; 3])];

/// Color schemes, each from the quietest level to the loudest.
pub const PALETTES: [(&str, Stops); 4] = [
    ("Classic", &[(0.00, [5, 7, 18]), (0.22, [14, 36, 110]), (0.45, [24, 150, 200]), (0.68, [120, 225, 150]), (0.84, [250, 215, 80]), (1.00, [255, 80, 60])]),
    ("Blue", &[(0.00, [3, 6, 20]), (0.40, [20, 60, 140]), (0.75, [80, 170, 240]), (1.00, [240, 250, 255])]),
    ("Heat", &[(0.00, [0, 0, 0]), (0.35, [110, 10, 40]), (0.60, [220, 60, 20]), (0.82, [255, 190, 30]), (1.00, [255, 255, 220])]),
    ("Gray", &[(0.00, [0, 0, 0]), (1.00, [255, 255, 255])]),
];

/// How the operator wants the waterfall to look.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Look {
    /// Index into [`PALETTES`].
    pub palette: usize,
    /// Decibels added to every level.
    pub brightness: f32,
    /// Decibels from the darkest color to the brightest: less is more contrast.
    pub range: f32,
}

impl Default for Look {
    fn default() -> Self {
        Self { palette: 0, brightness: 4.0, range: 40.0 }
    }
}

impl Look {
    pub fn load(get: impl Fn(&str) -> Option<String>) -> Self {
        let d = Self::default();
        let number = |key, or: f32| get(key).and_then(|v| v.parse::<f32>().ok()).filter(|v| v.is_finite()).unwrap_or(or);
        Self {
            palette: get("wf_palette").and_then(|name| PALETTES.iter().position(|p| p.0 == name)).unwrap_or(d.palette),
            brightness: number("wf_brightness", d.brightness).clamp(-20.0, 30.0),
            range: number("wf_range", d.range).clamp(10.0, 80.0),
        }
    }

    pub fn save(&self, mut set: impl FnMut(&str, String)) {
        set("wf_palette", PALETTES[self.palette].0.into());
        set("wf_brightness", self.brightness.to_string());
        set("wf_range", self.range.to_string());
    }

    /// The color of a signal this many decibels above the noise floor.
    fn colour(&self, level: f32) -> Color32 {
        let stops = PALETTES[self.palette].1;
        let t = ((level + self.brightness) / self.range).clamp(0.0, 1.0);
        let i = stops.iter().position(|s| t <= s.0).unwrap_or(stops.len() - 1).max(1);
        let ((t0, a), (t1, b)) = (stops[i - 1], stops[i]);
        let f = (t - t0) / (t1 - t0);
        let mix = |k: usize| (a[k] as f32 + (b[k] as f32 - a[k] as f32) * f) as u8;
        Color32::from_rgb(mix(0), mix(1), mix(2))
    }
}

pub struct Waterfall {
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    buf: Vec<f32>,
    /// Decibels above the noise floor, newest row first. Colors are applied
    /// when drawn, so that a change of look covers the history too.
    levels: Vec<f32>,
    look: Look,
    /// Smoothed noise floor, dB; the colour scale follows it.
    floor: Option<f32>,
    /// Labelled lines, each with the number of rows written since it was made.
    marks: Vec<(usize, String)>,
    /// The same, for the start of each transmit period.
    periods: Vec<(usize, String)>,
    pub dirty: bool,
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
            levels: vec![f32::MIN; BINS * ROWS],
            look: Look::default(),
            floor: None,
            marks: Vec::new(),
            periods: Vec::new(),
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
            self.levels.copy_within(0..BINS * (ROWS - 1), BINS);
            for list in [&mut self.marks, &mut self.periods] {
                list.iter_mut().for_each(|m| m.0 += 1);
                list.retain(|m| m.0 < ROWS);
            }
            for (level, db) in self.levels.iter_mut().zip(db) {
                *level = db - floor;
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

    /// A period starts here.
    pub fn period(&mut self, label: String) {
        self.periods.retain(|m| m.0 > 0);
        self.periods.push((0, label));
    }

    /// As [`Self::marks`], for period starts.
    pub fn periods(&self) -> impl Iterator<Item = (f32, &str)> {
        self.periods.iter().map(|(row, label)| (*row as f32 / ROWS as f32, label.as_str()))
    }

    pub fn image(&self) -> ColorImage {
        ColorImage { size: [BINS, ROWS], pixels: self.levels.iter().map(|&l| self.look.colour(l)).collect() }
    }

    pub fn set_look(&mut self, look: Look) {
        if self.look != look {
            self.look = look;
            self.dirty = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_look_recolors_the_history_and_is_saved() {
        let mut w = Waterfall::new();
        w.feed(&vec![0; FFT_N]);
        let before = w.image().pixels[0];
        let look = Look { palette: 3, brightness: 20.0, range: 30.0 };
        w.set_look(look);
        assert_ne!(w.image().pixels[0], before);
        let mut saved = std::collections::HashMap::new();
        look.save(|k, v| drop(saved.insert(k.to_string(), v)));
        assert_eq!(Look::load(|k| saved.get(k).cloned()), look);
        assert_eq!(Look::load(|_| Some("nonsense".into())), Look::default());
    }

    #[test]
    fn period_lines_scroll_with_the_picture() {
        let mut w = Waterfall::new();
        w.period("01:00:00 40m".into());
        w.feed(&vec![0; FFT_N + HOP * 9]);
        w.period("01:00:15 40m".into());
        assert_eq!(w.periods().map(|p| p.0).collect::<Vec<_>>(), [10.0 / ROWS as f32, 0.0]);
        w.feed(&vec![0; HOP * ROWS]);
        assert_eq!(w.periods().count(), 0);
    }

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
