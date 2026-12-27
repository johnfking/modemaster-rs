//! Cut a continuous audio stream into UTC-aligned T/R periods.
//!
//! Each slot is positioned from the arrival time of the newest audio, not by
//! counting samples, so sound card clock drift cannot accumulate.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::RATE;

/// A gap between blocks longer than this means audio was lost.
const MAX_GAP_SECS: f64 = 0.5;

pub struct Slot {
    /// Unix time, milliseconds, of the boundary it starts on.
    pub start_ms: u64,
    /// One whole period; anything not yet heard at cut time is silence.
    pub samples: Vec<i16>,
}

pub struct SlotBuffer {
    period_ms: u64,
    cut_ms: u64,
    samples: Vec<i16>,
    last: f64,
    /// Start of the period now filling, milliseconds. Zero before any audio.
    start_ms: u64,
}

impl SlotBuffer {
    /// Hand each period over `cut_ms` after it starts.
    pub fn new(period_ms: u64, cut_ms: u64) -> Self {
        Self { period_ms, cut_ms, samples: Vec::new(), last: 0.0, start_ms: 0 }
    }

    /// Add a block whose final sample was captured at `at`.
    pub fn push(&mut self, block: &[i16], at: SystemTime) -> Option<Slot> {
        let now = at.duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
        let block_secs = block.len() as f64 / RATE as f64;
        if self.start_ms == 0 || now - self.last - block_secs > MAX_GAP_SECS || now < self.last {
            self.samples.clear();
            self.start_ms = (now * 1000.0) as u64 / self.period_ms * self.period_ms;
        }
        self.last = now;
        self.samples.extend_from_slice(block);
        let count = |ms: u64| (ms * RATE as u64 / 1000) as usize;
        // One period plus slack for the block that crosses the cut.
        let keep = count(self.period_ms) + 2 * RATE as usize;
        if self.samples.len() > keep {
            self.samples.drain(..self.samples.len() - keep);
        }
        let cut = (self.start_ms + self.cut_ms) as f64 / 1000.0;
        if now < cut {
            return None;
        }
        let start_ms = self.start_ms;
        self.start_ms += self.period_ms;
        let past = ((now - cut) * RATE as f64).round() as usize;
        let stop = self.samples.len().checked_sub(past)?;
        // Listening began part way through this period: skip it.
        let from = stop.checked_sub(count(self.cut_ms))?;
        let mut samples = self.samples[from..stop].to_vec();
        samples.resize(count(self.period_ms), 0);
        Some(Slot { start_ms, samples })
    }
}

/// `YYMMDD_HHMMSS`, the WSJT-X file naming (jt9 reads the time from it).
pub fn utc_name(unix: u64) -> String {
    let (y, m, d) = civil(unix);
    format!("{:02}{m:02}{d:02}_{}", y % 100, hhmmss(unix).replace(':', ""))
}

/// Year, month and day (Howard Hinnant's algorithm).
pub fn civil(unix: u64) -> (i64, i64, i64) {
    let z = (unix / 86_400) as i64 + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

pub fn hhmmss(unix: u64) -> String {
    let s = unix % 86_400;
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn names_a_slot_in_utc() {
        assert_eq!(utc_name(0), "700101_000000");
        assert_eq!(utc_name(1_798_288_215), "261226_123015");
    }

    /// Feed 10 ms blocks; each sample holds its own time in units of 10 ms.
    fn feed(buffer: &mut SlotBuffer, from_cs: u64, to_cs: u64) -> Vec<Slot> {
        (from_cs..to_cs)
            .filter_map(|cs| {
                let at = UNIX_EPOCH + Duration::from_millis(100_000_000 * 15 + (cs + 1) * 10);
                buffer.push(&[(cs % 30_000) as i16; 120], at)
            })
            .collect()
    }

    fn starts(slots: &[Slot]) -> Vec<u64> {
        slots.iter().map(|s| s.start_ms - 1_500_000_000).collect()
    }

    #[test]
    fn slots_start_on_utc_boundaries_and_the_partial_one_is_skipped() {
        let mut buffer = SlotBuffer::new(15_000, 15_000);
        // Start 7 s into a slot and run across two full ones.
        let slots = feed(&mut buffer, 700, 4600);
        assert_eq!(starts(&slots), [15_000, 30_000]);
        assert!(slots.iter().all(|s| s.samples.len() == 180_000));
        assert_eq!(slots[0].samples[0], 1500);
        assert_eq!(slots[1].samples[0], 3000);
    }

    #[test]
    fn an_early_cut_pads_the_rest_with_silence() {
        let mut buffer = SlotBuffer::new(7_500, 6_000);
        let slots = feed(&mut buffer, 0, 1400);
        assert_eq!(starts(&slots), [0, 7_500]);
        assert_eq!(slots[1].samples.len(), 90_000);
        assert_eq!(slots[1].samples[0], 750);
        assert_eq!(slots[1].samples[72_000 - 1], 1349);
        assert_eq!(slots[1].samples[72_000], 0);
    }

    #[test]
    fn a_gap_in_the_audio_drops_the_damaged_slot() {
        let mut buffer = SlotBuffer::new(15_000, 15_000);
        assert!(feed(&mut buffer, 0, 700).is_empty());
        let slots = feed(&mut buffer, 900, 3100);
        assert_eq!(starts(&slots), [15_000]);
    }
}
