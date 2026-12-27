//! Parks On The Air: who is activating, from a CQ POTA or from pota.app's spots.

use std::collections::HashSet;
use std::time::Duration;

use crate::log::band_for;

/// How often the spot list is fetched.
pub const EVERY: Duration = Duration::from_secs(120);
const URL: &str = "https://api.pota.app/spot/activator";

#[derive(serde::Deserialize, Debug, PartialEq)]
pub struct Spot {
    activator: String,
    /// Kilohertz.
    frequency: String,
    mode: Option<String>,
}

/// The part of a call that names the operator, without "/P" and the like.
fn base(call: &str) -> String {
    call.split('/').max_by_key(|part| part.len()).unwrap_or(call).to_ascii_uppercase()
}

/// The activators on the air, by call, band and mode.
#[derive(Default)]
pub struct Activators(HashSet<(String, &'static str, String)>);

impl Activators {
    pub fn new(spots: &[Spot]) -> Self {
        let on = spots.iter().filter_map(|s| {
            let band = band_for(s.frequency.parse::<f64>().ok()? / 1000.0)?;
            Some((base(&s.activator), band, s.mode.as_deref()?.to_ascii_uppercase()))
        });
        Self(on.collect())
    }

    /// Whether this message is from a park: it says so, or its sender is spotted.
    pub fn is(&self, text: &str, from: &str, band: &str, mode: &str) -> bool {
        text.starts_with("CQ POTA ") || self.0.iter().any(|(c, b, m)| *c == base(from) && *b == band && m == mode)
    }

    pub fn count(&self, band: &str, mode: &str) -> usize {
        self.0.iter().filter(|(_, b, m)| *b == band && m == mode).count()
    }
}

pub fn parse(json: &str) -> Result<Vec<Spot>, String> {
    serde_json::from_str(json).map_err(|e| e.to_string())
}

/// The current spots. Blocks; call from its own thread.
pub fn query() -> Result<Vec<Spot>, String> {
    let body = ureq::get(URL)
        .set("User-Agent", "modemaster-rs")
        .timeout(Duration::from_secs(30))
        .call()
        .map_err(|e| e.to_string())?
        .into_string()
        .map_err(|e| e.to_string())?;
    parse(&body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_who_is_in_a_park() {
        let spots = parse(
            r#"[{"activator":"k1abc/p","frequency":"7074","mode":"FT8","reference":"US-0070"},
                {"activator":"W9XYZ","frequency":"14285","mode":"SSB"},
                {"activator":"N0AAA","frequency":"","mode":null}]"#,
        )
        .unwrap();
        let on = Activators::new(&spots);
        assert!(on.is("K1ABC W9XYZ -05", "K1ABC", "40m", "FT8"));
        assert!(!on.is("CQ K1ABC FN42", "K1ABC", "20m", "FT8") && !on.is("CQ W9XYZ EM48", "W9XYZ", "20m", "FT8"));
        assert!(on.is("CQ POTA N0AAA DM79", "N0AAA", "20m", "FT8"));
        assert_eq!(on.count("40m", "FT8"), 1);
    }
}
