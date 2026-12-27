//! The two modes and their timing.

use mfsk_core::prelude::Mode;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Proto {
    #[default]
    Ft8,
    Ft4,
}

impl Proto {
    pub fn label(self) -> &'static str {
        match self {
            Proto::Ft8 => "FT8",
            Proto::Ft4 => "FT4",
        }
    }

    pub fn mode(self) -> Mode {
        match self {
            Proto::Ft8 => Mode::Ft8,
            Proto::Ft4 => Mode::Ft4,
        }
    }

    /// The usual dial frequency on each band, in MHz.
    pub fn dials(self) -> &'static [(&'static str, f64)] {
        match self {
            Proto::Ft8 => &[
                ("160m", 1.840), ("80m", 3.573), ("60m", 5.357), ("40m", 7.074), ("30m", 10.136), ("20m", 14.074),
                ("17m", 18.100), ("15m", 21.074), ("12m", 24.915), ("10m", 28.074), ("6m", 50.313),
            ],
            Proto::Ft4 => &[
                ("80m", 3.575), ("40m", 7.0475), ("30m", 10.140), ("20m", 14.080), ("17m", 18.104),
                ("15m", 21.140), ("12m", 24.919), ("10m", 28.180), ("6m", 50.318),
            ],
        }
    }

    /// Length of one T/R period.
    pub fn period_ms(self) -> u64 {
        match self {
            Proto::Ft8 => 15_000,
            Proto::Ft4 => 7_500,
        }
    }

    /// When in the period to start decoding. Early, so that a reply can be chosen
    /// before the next period begins; still after a slightly late signal ends.
    pub fn decode_at_ms(self) -> u64 {
        match self {
            Proto::Ft8 => 14_200,
            Proto::Ft4 => 6_600,
        }
    }

    /// The latest point in a period at which starting to transmit is still worthwhile.
    pub fn late_limit_ms(self) -> u64 {
        match self {
            Proto::Ft8 => 2_000,
            Proto::Ft4 => 900,
        }
    }
}
