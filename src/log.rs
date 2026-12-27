//! ADIF log. New contacts are appended to our own file; WSJT-X's log is only
//! ever read, to seed it and to know what has been worked.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::auto::Tags;
use crate::band::Proto;
use crate::cty::Cty;
use crate::seq::{report, Partner};
use crate::slot::{civil, hhmmss};
use crate::Result;

const BANDS: [(&str, f64, f64); 13] = [
    ("160m", 1.8, 2.0),
    ("80m", 3.5, 4.0),
    ("60m", 5.06, 5.45),
    ("40m", 7.0, 7.3),
    ("30m", 10.1, 10.15),
    ("20m", 14.0, 14.35),
    ("17m", 18.068, 18.168),
    ("15m", 21.0, 21.45),
    ("12m", 24.89, 24.99),
    ("10m", 28.0, 29.7),
    ("6m", 50.0, 54.0),
    ("2m", 144.0, 148.0),
    ("70cm", 420.0, 450.0),
];

pub fn band_for(mhz: f64) -> Option<&'static str> {
    BANDS.iter().find(|(_, lo, hi)| mhz >= *lo && mhz <= *hi).map(|b| b.0)
}

/// The value of one field in an ADIF record.
fn field<'a>(record: &'a str, name: &str) -> Option<&'a str> {
    let lower = record.to_ascii_lowercase();
    let at = lower.find(&format!("<{}:", name.to_ascii_lowercase()))?;
    let close = at + record[at..].find('>')?;
    let len: usize = record[at..close].split(':').nth(1)?.parse().ok()?;
    record.get(close + 1..close + 1 + len)
}

/// The records after the header.
fn records(adif: &str) -> impl Iterator<Item = &str> {
    let lower = adif.to_ascii_lowercase();
    let body = lower.find("<eoh>").map_or(0, |i| i + 5);
    let ends: Vec<usize> = lower[body..].match_indices("<eor>").map(|(i, _)| body + i).collect();
    let mut start = body;
    ends.into_iter().map(move |end| {
        let record = &adif[start..end];
        start = end + 5;
        record
    })
}

/// (call, grid, band) of every record.
fn contacts(adif: &str) -> impl Iterator<Item = (String, String, String)> + '_ {
    records(adif).filter_map(|record| {
        let text = |name| field(record, name).unwrap_or("").to_ascii_uppercase();
        Some((field(record, "call")?.to_ascii_uppercase(), text("gridsquare"), text("band").to_ascii_lowercase()))
    })
}

/// One logged contact, for the log window.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub date: String,
    pub time: String,
    pub call: String,
    pub band: String,
    pub mode: String,
    pub grid: String,
    pub sent: String,
    pub received: String,
}

/// Every contact in a log file, oldest first.
pub fn entries(path: &Path) -> Vec<Entry> {
    let Ok(bytes) = std::fs::read(path) else { return Vec::new() };
    records(&String::from_utf8_lossy(&bytes))
        .filter_map(|record| {
            let text = |name| field(record, name).unwrap_or("").to_string();
            let mode = field(record, "submode").map_or_else(|| text("mode"), String::from);
            let (date, time) = (text("qso_date"), text("time_on"));
            Some(Entry {
                date: match (date.get(..4), date.get(4..6), date.get(6..8)) {
                    (Some(y), Some(m), Some(d)) => format!("{y}-{m}-{d}"),
                    _ => date,
                },
                time: match (time.get(..2), time.get(2..4)) {
                    (Some(h), Some(m)) => format!("{h}:{m}"),
                    _ => time,
                },
                call: field(record, "call")?.to_ascii_uppercase(),
                band: text("band").to_ascii_lowercase(),
                mode,
                grid: text("gridsquare"),
                sent: text("rst_sent"),
                received: text("rst_rcvd"),
            })
        })
        .collect()
}

pub struct Contact<'a> {
    pub partner: &'a Partner,
    pub proto: Proto,
    pub ended: u64,
    /// Dial plus audio offset.
    pub mhz: f64,
    pub my_call: &'a str,
    pub my_grid: &'a str,
}

pub fn record(c: &Contact) -> String {
    let date = |t| {
        let (y, m, d) = civil(t);
        format!("{y:04}{m:02}{d:02}")
    };
    let time = |t| hhmmss(t).replace(':', "");
    let mut out = String::new();
    let mut add = |name: &str, value: String| {
        if !value.is_empty() {
            out.push_str(&format!("<{name}:{}>{value} ", value.len()));
        }
    };
    add("call", c.partner.call.clone());
    add("gridsquare", c.partner.grid.clone());
    // ADIF has no FT4 mode: it is a submode of MFSK.
    match c.proto {
        Proto::Ft8 => add("mode", "FT8".into()),
        Proto::Ft4 => {
            add("mode", "MFSK".into());
            add("submode", "FT4".into());
        }
    }
    add("rst_sent", c.partner.sent.map(report).unwrap_or_default());
    add("rst_rcvd", c.partner.received.map(report).unwrap_or_default());
    add("qso_date", date(c.partner.started));
    add("time_on", time(c.partner.started));
    add("qso_date_off", date(c.ended));
    add("time_off", time(c.ended));
    add("band", band_for(c.mhz).unwrap_or("").into());
    add("freq", format!("{:.6}", c.mhz));
    add("station_callsign", c.my_call.into());
    add("my_gridsquare", c.my_grid.into());
    out.push_str("<eor>\n");
    out
}

/// What has been worked, each with the bands it was worked on.
type Worked = HashMap<String, HashSet<String>>;

pub struct Logbook {
    pub path: PathBuf,
    cty: Option<Arc<Cty>>,
    calls: Worked,
    grids: Worked,
    entities: Worked,
}

fn on(worked: &Worked, key: &str, band: Option<&str>) -> bool {
    worked.get(key).is_some_and(|bands| band.is_none_or(|b| bands.contains(b)))
}

impl Logbook {
    /// Open our log, creating it from `import` the first time.
    pub fn open(path: &Path, import: Option<&Path>, cty: Option<Arc<Cty>>) -> Result<Self> {
        if !path.exists() {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            match import.filter(|p| p.exists()) {
                Some(from) => std::fs::copy(from, path).map(drop)?,
                None => std::fs::write(path, "modemaster-rs log\n<eoh>\n")?,
            }
        }
        let mut log = Self { path: path.into(), cty, calls: Worked::new(), grids: Worked::new(), entities: Worked::new() };
        for file in [Some(path), import].into_iter().flatten() {
            if let Ok(bytes) = std::fs::read(file) {
                for (call, grid, band) in contacts(&String::from_utf8_lossy(&bytes)) {
                    log.remember(&call, &grid, &band);
                }
            }
        }
        Ok(log)
    }

    fn remember(&mut self, call: &str, grid: &str, band: &str) {
        self.calls.entry(call.into()).or_default().insert(band.into());
        if let Some(square) = grid.get(..4) {
            self.grids.entry(square.to_ascii_uppercase()).or_default().insert(band.into());
        }
        if let Some(entity) = self.cty.as_ref().and_then(|c| c.lookup(call)) {
            self.entities.entry(entity.name.clone()).or_default().insert(band.into());
        }
    }

    /// Call and band pairs logged.
    pub fn len(&self) -> usize {
        self.calls.values().map(HashSet::len).sum()
    }

    /// Worked on this band (or on any, with `None`).
    pub fn worked(&self, call: &str, band: Option<&str>) -> bool {
        on(&self.calls, call, band)
    }

    /// How a station compares with the log.
    pub fn tags(&self, call: &str, grid: Option<&str>, band: Option<&str>) -> Tags {
        let entity = self.cty.as_ref().and_then(|c| c.lookup(call));
        let square = grid.and_then(|g| g.get(..4));
        Tags {
            worked: self.worked(call, band),
            heard_me: false,
            watched: false,
            pota: false,
            not_for_us: false,
            new_call: !self.worked(call, None),
            new_entity: entity.is_some_and(|e| !on(&self.entities, &e.name, None)),
            new_entity_band: entity.is_some_and(|e| !on(&self.entities, &e.name, band)),
            new_grid: square.is_some_and(|g| !on(&self.grids, g, band)),
            entity: entity.map(|e| e.name.clone()),
            continent: entity.map(|e| e.continent.clone()),
        }
    }

    pub fn add(&mut self, contact: &Contact) -> Result<()> {
        let mut file = std::fs::OpenOptions::new().append(true).open(&self.path)?;
        file.write_all(record(contact).as_bytes())?;
        self.remember(&contact.partner.call, &contact.partner.grid, band_for(contact.mhz).unwrap_or(""));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_appends_and_remembers() {
        let dir = std::env::temp_dir().join(format!("modemaster-rs-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let theirs = dir.join("wsjtx_log.adi");
        let original = "ADIF Export\n<eoh>\n<call:5>K1ABC <band:3>40m <eor>\n";
        std::fs::write(&theirs, original).unwrap();
        let ours = dir.join("sub/log.adi");
        let mut log = Logbook::open(&ours, Some(&theirs), Some(Arc::new(crate::cty::tests::sample()))).unwrap();
        assert!(log.worked("K1ABC", Some("40m")) && !log.worked("K1ABC", Some("20m")));

        let tags = log.tags("W9XYZ", Some("EM48"), Some("40m"));
        assert!(tags.new_call && tags.new_grid && !tags.new_entity && !tags.worked, "{tags:?}");

        let partner = Partner { call: "W9XYZ".into(), grid: "EM48".into(), sent: Some(-8), received: Some(3), started: 1_798_288_215 };
        log.add(&Contact { partner: &partner, proto: Proto::Ft4, ended: 1_798_288_275, mhz: 14.081_2, my_call: "N0CALL", my_grid: "AA00" }).unwrap();
        let listed = entries(&ours);
        let last = listed.last().unwrap();
        assert_eq!((last.date.as_str(), last.time.as_str(), last.call.as_str(), last.mode.as_str()), ("2026-12-26", "12:30", "W9XYZ", "FT4"));
        assert_eq!(listed.len(), 2);
        let again = Logbook::open(&ours, None, None).unwrap();
        assert!(again.worked("W9XYZ", Some("20m")) && again.worked("K1ABC", None));
        let text = std::fs::read_to_string(&ours).unwrap();
        assert!(text.contains("<mode:4>MFSK <submode:3>FT4 <rst_sent:3>-08 <rst_rcvd:3>+03 <qso_date:8>20261226 <time_on:6>123015"), "{text}");
        assert_eq!(std::fs::read_to_string(&theirs).unwrap(), original, "their log must not change");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
