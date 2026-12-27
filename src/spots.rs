//! Who has heard us: stations that sent us something, and PSK Reporter's
//! reception reports of our call (pskreporter.info/pskdev.html).

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use crate::log::band_for;

/// The least time between queries that PSK Reporter asks for.
pub const EVERY: Duration = Duration::from_secs(300);
/// A report older than this says nothing about conditions now.
const FRESH_S: u64 = 30 * 60;

#[derive(Debug, PartialEq)]
pub struct Report {
    pub call: String,
    pub hz: u64,
    /// Unix seconds.
    pub time: u64,
}

#[derive(Default)]
pub struct Heard(HashMap<(String, &'static str, &'static str), u64>);

impl Heard {
    pub fn add(&mut self, call: &str, band: &'static str, mode: &'static str, time: u64) {
        let at = self.0.entry((call.into(), band, mode)).or_default();
        *at = time.max(*at);
    }

    pub fn has(&self, call: &str, band: &'static str, mode: &'static str, now: u64) -> bool {
        self.0.get(&(call.to_string(), band, mode)).is_some_and(|at| now.saturating_sub(*at) < FRESH_S)
    }

    /// Stations that hear us on this band and mode.
    pub fn count(&self, band: &str, mode: &str, now: u64) -> usize {
        let calls: HashSet<&str> = self.0.iter().filter(|((_, b, m), at)| *b == band && *m == mode && now.saturating_sub(**at) < FRESH_S).map(|(k, _)| k.0.as_str()).collect();
        calls.len()
    }

    pub fn add_report(&mut self, r: &Report, mode: &'static str) {
        if let Some(band) = band_for(r.hz as f64 / 1e6) {
            self.add(&r.call, band, mode, r.time);
        }
    }
}

/// The value of an attribute, quoted or not.
fn attribute<'a>(element: &'a str, name: &str) -> Option<&'a str> {
    let at = element.find(&format!(" {name}="))? + name.len() + 2;
    let rest = &element[at..];
    match rest.strip_prefix('"') {
        Some(quoted) => quoted.split('"').next(),
        None => rest.split([' ', '/', '>']).next(),
    }
}

pub fn parse(xml: &str) -> Vec<Report> {
    xml.split("<receptionReport ")
        .skip(1)
        .filter_map(|rest| {
            // Put back the space that attribute names are found by.
            let element = format!(" {}", rest.split('>').next()?);
            Some(Report {
                call: attribute(&element, "receiverCallsign")?.to_ascii_uppercase(),
                hz: attribute(&element, "frequency")?.parse().ok()?,
                time: attribute(&element, "flowStartSeconds")?.parse().ok()?,
            })
        })
        .collect()
}

fn url(my_call: &str, mode: &str) -> String {
    let call = my_call.replace('/', "%2F");
    format!("https://retrieve.pskreporter.info/query?senderCallsign={call}&mode={mode}&flowStartSeconds=-{FRESH_S}&rronly=1&noactive=1")
}

/// Ask who has heard us lately. Blocks; call from its own thread.
pub fn query(my_call: &str, mode: &str) -> Result<Vec<Report>, String> {
    let body = ureq::get(&url(my_call, mode))
        .set("User-Agent", "modemaster-rs")
        .timeout(Duration::from_secs(30))
        .call()
        .map_err(|e| e.to_string())?
        .into_string()
        .map_err(|e| e.to_string())?;
    Ok(parse(&body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_reports_and_forgets_old_ones() {
        let xml = r#"<receptionReports><lastSequenceNumber value="1"/>
            <receptionReport receiverCallsign="dl1abc" receiverLocator="JO31" senderCallsign="K1ABC" frequency="14075200" flowStartSeconds="1000" mode="FT8" />
            <receptionReport receiverCallsign="W9XYZ" senderCallsign="K1ABC" frequency=7074900 flowStartSeconds=1200 />
            </receptionReports>"#;
        let reports = parse(xml);
        assert_eq!(reports[0], Report { call: "DL1ABC".into(), hz: 14_075_200, time: 1000 });
        assert_eq!(reports.len(), 2);
        let mut heard = Heard::default();
        reports.iter().for_each(|r| heard.add_report(r, "FT8"));
        assert!(heard.has("DL1ABC", "20m", "FT8", 1100) && !heard.has("DL1ABC", "40m", "FT8", 1100));
        assert!(!heard.has("DL1ABC", "20m", "FT4", 1100) && !heard.has("DL1ABC", "20m", "FT8", 1000 + FRESH_S));
        assert_eq!(heard.count("40m", "FT8", 1300), 1);
        assert!(url("W1AW/P", "FT4").contains("senderCallsign=W1AW%2FP&mode=FT4"));
    }
}
