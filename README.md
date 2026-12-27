![ModeMaster RS](assets/banner.png)

**Work the band without fighting your software.** ModeMaster RS is an FT8 and
FT4 station app for FlexRadio transceivers, built in Rust, that puts the
waterfall, the band activity and the contact in hand in one window.

> Early software. It keys your transmitter and can work stations on its own, so
> stay at the controls, follow your licence conditions, and try it into a dummy
> load first. Several transmit features have not yet been proven on air.

## Highlights

**Run a pileup, not a scramble.** Stations calling you wait in a numbered
waiting room. They are worked in the order they arrived, or drag them into your
own order, skip one for later, or remove it.

**See what is worth calling.** Each decode is tagged and coloured: new DXCC, new
band, new grid, new call, on your watch list, in a park (CQ POTA, or spotted on
pota.app while that filter is ticked), or heard you already. Filter the
list by any of those, by continent, or to CQs only. CQs aimed elsewhere, such
as CQ DX from your own continent, are marked, can be hidden, and are never
answered by Auto Call. Anyone calling you always
shows.

**Keep your eyes on the contact.** A separate pane follows the exchange in hand,
marks it when it is logged, and links each callsign to QRZ.com. For a weak
station among strong ones, **Focus** narrows the radio's filter to it until the
contact ends. If the station you call answers someone else, the app waits until
they are free.

**Let it help.** Auto CQ and Auto Call, with stations that have heard you first
if you wish. A per-contact watchdog moves on from stations that stop answering.

**Protect the radio.** Transmit stops if SWR passes your limit.

**Play well with others.** ADIF logging, WSJT-X UDP messages for GridTracker and
similar, and optional PSK Reporter upload and lookup.

## Roadmap

CW and RTTY are planned. Today it does FT8 and FT4.

## What you need

- Windows 10 or 11, 64-bit. A Linux build is experimental: see below
- A FlexRadio running SmartSDR, with DAX audio
- An accurate PC clock
- Optional: an installed copy of WSJT-X. Its callsign, grid and radio address are
  used as starting values, and its `cty.dat` and `USState.db` supply country,
  continent and state information. Its log is read to mark stations worked.

## Getting started

1. Download the latest zip from the Releases page and unpack it.
2. In SmartSDR, start DAX and give your slice a DAX RX and TX channel.
3. Run `modemaster-rs.exe`. Windows may warn you, because the program is not
   signed.
4. Open **Settings** and check your callsign, grid, radio address and audio input.

## Linux (experimental)

The Linux build has not been tried with a radio. SmartSDR and DAX are Windows
only, so you need something else to run the slice and to carry its audio, such
as a third-party DAX client like nDAX.

The app reaches PulseAudio or PipeWire through ALSA's `pulse` device. Set both
the audio input and output to `pulse` in **Settings**, and name the radio's
devices when you start it, so transmit audio cannot go to your speakers:

```
PULSE_SOURCE=<radio receive source> PULSE_SINK=<radio transmit sink> ./modemaster-rs
```

`pactl list short sources` and `pactl list short sinks` show the names.

## Building

With a current stable Rust toolchain (on Linux, install the ALSA and xkbcommon
development packages first):

```
cargo build --release
```

## Credits and licence

Decoding and encoding come from [mfsk-core](https://crates.io/crates/mfsk-core).
The app is inspired by WSJT-Z and WSJT-X and is not affiliated with either.

GPL-3.0-only. See [LICENSE](LICENSE).
