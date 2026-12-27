# wsjtz-rs

An FT8 and FT4 station app for FlexRadio transceivers, written in Rust. It is
inspired by WSJT-Z and WSJT-X but is not affiliated with either. Decoding and
encoding come from [mfsk-core](https://crates.io/crates/mfsk-core).

This is early software. It keys your transmitter and can work stations on its
own, so stay at the controls, follow your licence conditions, and try it into a
dummy load first. Several transmit features have not yet been proven on air.

## What you need

- Windows 10 or 11, 64-bit
- A FlexRadio running SmartSDR, with DAX audio
- An accurate PC clock
- Optional: an installed copy of WSJT-X. Its callsign, grid and radio address are
  used as starting values, and its `cty.dat` and `USState.db` supply country,
  continent and state information. Its log is read to mark stations worked.

## Getting started

1. Download the latest zip from the Releases page and unpack it.
2. In SmartSDR, start DAX and give your slice a DAX RX and TX channel.
3. Run `wsjtz-rs.exe`. Windows may warn you, because the program is not signed.
4. Open **Settings** and check your callsign, grid, radio address and audio input.

## Features

- Waterfall, decode list with filters and tags, and a view of the contact in hand
- Call CQ, answer, or let Auto CQ and Auto Call work stations
- Waiting room for stations calling you, with reordering, skip and remove
- Per-contact watchdog and a high SWR cut-off
- ADIF logging, WSJT-X UDP messages (for GridTracker and similar), and optional
  PSK Reporter upload and lookup

## Building

With a current stable Rust toolchain:

```
cargo build --release
```

## Licence

GPL-3.0-only. See [LICENSE](LICENSE).
