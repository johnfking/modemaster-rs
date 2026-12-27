//! Settings. Anything not yet set is taken from the WSJT-X configuration.

use std::path::PathBuf;

use crate::auto::{Filter, Show};
use crate::band::Proto;
use crate::log::band_for;
use crate::style::Styles;
use crate::watch::Watch;
use crate::waterfall::Look;

#[derive(Clone, PartialEq)]
pub struct Config {
    pub proto: Proto,
    pub my_call: String,
    pub my_grid: String,
    pub radio: String,
    pub input: String,
    pub output: String,
    pub tx_hz: f32,
    pub level: f32,
    /// Seconds a station being worked has to move the contact on.
    pub watchdog_s: u32,
    pub log_path: PathBuf,
    pub wsjtx_log: Option<PathBuf>,
    pub cty: Option<PathBuf>,
    pub filter: Filter,
    /// Bands to hop between, as names separated by spaces.
    pub hop_bands: String,
    pub hop_min: u32,
    /// The word after "CQ" when calling, or empty.
    pub cq_to: String,
    /// Move the transmit tone to a quiet spot before each contact.
    pub auto_tx: bool,
    /// Stop transmitting above this SWR.
    pub swr_guard: bool,
    /// Hold back while the station being called works someone else.
    pub wait_busy: bool,
    /// Ask PSK Reporter who has heard us.
    pub psk_query: bool,
    /// What the activity list is narrowed to.
    pub show: Show,
    /// Frequencies the operator added to the usual ones, in MHz.
    pub freqs: Vec<(Proto, f64)>,
    pub swr_limit: f32,
    pub look: Look,
    /// Stations to announce when heard.
    pub watch: Watch,
    /// US states by callsign.
    pub states_db: Option<PathBuf>,
    /// Colors and tags of the activity list.
    pub styles: Styles,
    /// Speak the WSJT-X UDP protocol to this `host:port`.
    pub udp_on: bool,
    pub udp_server: String,
    /// Let a click in GridTracker2 start a reply.
    pub udp_accept: bool,
    /// Send what we hear to PSK Reporter.
    pub psk_on: bool,
}

/// `FT8:14.090000 FT4:7.047000`; anything outside the amateur bands is dropped.
fn parse_freqs(saved: &str) -> Vec<(Proto, f64)> {
    saved
        .split_whitespace()
        .filter_map(|item| {
            let (mode, mhz) = item.split_once(':')?;
            let proto = [Proto::Ft8, Proto::Ft4].into_iter().find(|p| p.label() == mode)?;
            let mhz: f64 = mhz.parse().ok()?;
            band_for(mhz).map(|_| (proto, mhz))
        })
        .collect()
}

fn ini_value(ini: &str, key: &str) -> Option<String> {
    ini.lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix('=').map(|v| v.trim().to_string()))
        .filter(|v| !v.is_empty())
}

impl Config {
    /// The frequencies for a band in the current mode: the usual one first.
    pub fn choices(&self, band: &str) -> Vec<f64> {
        let usual = self.proto.dials().iter().filter(|d| d.0 == band).map(|d| d.1);
        let added = self.freqs.iter().filter(|(p, mhz)| *p == self.proto && band_for(*mhz) == Some(band)).map(|f| f.1);
        let mut out: Vec<f64> = Vec::new();
        for mhz in usual.chain(added) {
            if !out.iter().any(|seen| (seen - mhz).abs() < 0.0005) {
                out.push(mhz);
            }
        }
        out
    }

    pub fn load(storage: Option<&dyn eframe::Storage>) -> Self {
        let local = data_dir();
        let wsjtx = local.join("WSJT-X");
        // Windows keeps the settings beside the log; Linux keeps them apart.
        let ini = std::fs::read_to_string(wsjtx.join("WSJT-X.ini"))
            .or_else(|_| std::fs::read_to_string(home().join(".config").join("WSJT-X.ini")))
            .unwrap_or_default();
        let get = |key: &str, ini_key: &str, default: &str| {
            storage
                .and_then(|s| s.get_string(key))
                .or_else(|| ini_value(&ini, ini_key))
                .unwrap_or_else(|| default.into())
        };
        let number = |key: &str, default: f32| storage.and_then(|s| s.get_string(key)).and_then(|v| v.parse().ok()).unwrap_or(default);
        let ft4 = storage.and_then(|s| s.get_string("proto")).as_deref() == Some("FT4");
        Self {
            proto: if ft4 { Proto::Ft4 } else { Proto::Ft8 },
            my_call: get("call", "MyCall", ""),
            my_grid: get("grid", "MyGrid", ""),
            radio: get("radio", "CATNetworkPort", ""),
            input: get("input_device", "-", "DAX RX 1"),
            output: get("output_device", "-", "DAX TX"),
            tx_hz: number("tx_hz", 1500.0),
            level: number("level", 0.5),
            watchdog_s: (number("watchdog_s", 60.0) as u32).clamp(15, 300),
            log_path: local.join("modemaster-rs").join("log.adi"),
            wsjtx_log: Some(wsjtx.join("wsjtx_log.adi")),
            cty: [wsjtx.join("cty.dat"), r"D:\WSJT\wsjtz\share\wsjtx\cty.dat".into(), r"C:\WSJT\wsjtx\share\wsjtx\cty.dat".into(), "/usr/share/wsjtx/cty.dat".into()]
                .into_iter()
                .find(|p| p.exists()),
            filter: Filter::load(|key| storage.and_then(|s| s.get_string(key))),
            hop_bands: storage.and_then(|s| s.get_string("hop_bands")).unwrap_or_default(),
            hop_min: number("hop_min", 5.0) as u32,
            cq_to: storage.and_then(|s| s.get_string("cq_to")).unwrap_or_default(),
            auto_tx: get("auto_tx", "-", "false") == "true",
            swr_guard: get("swr_guard", "-", "true") == "true",
            wait_busy: get("wait_busy", "-", "true") == "true",
            psk_query: get("psk_query", "-", "false") == "true",
            show: Show::load(|key| storage.and_then(|s| s.get_string(key))),
            freqs: storage.and_then(|s| s.get_string("freqs")).map(|v| parse_freqs(&v)).unwrap_or_default(),
            swr_limit: number("swr_limit", 2.5),
            look: Look::load(|key| storage.and_then(|s| s.get_string(key))),
            watch: Watch::load(|key| storage.and_then(|s| s.get_string(key))),
            states_db: [wsjtx.join("USState.db"), r"D:\WSJT\wsjtz\share\wsjtx\USState.db".into(), r"C:\WSJT\wsjtx\share\wsjtx\USState.db".into(), "/usr/share/wsjtx/USState.db".into()]
                .into_iter()
                .find(|p| p.exists()),
            styles: Styles::load(|key| storage.and_then(|s| s.get_string(key))),
            udp_on: get("udp_on", "-", "true") == "true",
            udp_server: storage.and_then(|s| s.get_string("udp_server")).unwrap_or_else(|| {
                let host = ini_value(&ini, "UDPServer").unwrap_or_else(|| "127.0.0.1".into());
                format!("{host}:{}", ini_value(&ini, "UDPServerPort").unwrap_or_else(|| "2237".into()))
            }),
            udp_accept: get("udp_accept", "AcceptUDPRequests", "false") == "true",
            // Publishing is only ever turned on by the operator here.
            psk_on: get("psk_on", "-", "false") == "true",
        }
    }

    pub fn save(&self, storage: &mut dyn eframe::Storage) {
        storage.set_string("proto", self.proto.label().into());
        storage.set_string("call", self.my_call.clone());
        storage.set_string("grid", self.my_grid.clone());
        storage.set_string("radio", self.radio.clone());
        storage.set_string("input_device", self.input.clone());
        storage.set_string("output_device", self.output.clone());
        storage.set_string("tx_hz", self.tx_hz.to_string());
        storage.set_string("level", self.level.to_string());
        storage.set_string("watchdog_s", self.watchdog_s.to_string());
        self.filter.save(|key, value| storage.set_string(key, value));
        storage.set_string("hop_bands", self.hop_bands.clone());
        storage.set_string("hop_min", self.hop_min.to_string());
        storage.set_string("cq_to", self.cq_to.clone());
        storage.set_string("auto_tx", self.auto_tx.to_string());
        storage.set_string("swr_guard", self.swr_guard.to_string());
        storage.set_string("wait_busy", self.wait_busy.to_string());
        storage.set_string("psk_query", self.psk_query.to_string());
        self.show.save(|key, value| storage.set_string(key, value));
        let freqs: Vec<String> = self.freqs.iter().map(|(p, mhz)| format!("{}:{mhz:.6}", p.label())).collect();
        storage.set_string("freqs", freqs.join(" "));
        storage.set_string("swr_limit", self.swr_limit.to_string());
        self.watch.save(|key, value| storage.set_string(key, value));
        self.look.save(|key, value| storage.set_string(key, value));
        self.styles.save(|key, value| storage.set_string(key, value));
        storage.set_string("udp_on", self.udp_on.to_string());
        storage.set_string("udp_server", self.udp_server.clone());
        storage.set_string("udp_accept", self.udp_accept.to_string());
        storage.set_string("psk_on", self.psk_on.to_string());
    }
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| ".".into()))
}

/// Where logs live: the local app data folder on Windows, the XDG one elsewhere.
fn data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("XDG_DATA_HOME"))
        .map_or_else(|| home().join(".local").join("share"), PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn added_frequencies_join_the_usual_one() {
        let mut config = Config::load(None);
        config.proto = Proto::Ft8;
        config.freqs = parse_freqs("FT8:14.090000 FT8:14.074000 FT4:14.082000 FT8:1.0 junk FT8:1.908");
        assert_eq!(config.freqs.len(), 4);
        assert_eq!(config.choices("20m"), [14.074, 14.09]);
        assert_eq!(config.choices("160m"), [1.84, 1.908]);
    }
}
