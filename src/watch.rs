//! Stations the operator wants to hear about.

use std::path::Path;

use rusqlite::{Connection, OpenFlags};

/// What to look out for: each a list separated by commas.
#[derive(Clone, Default, PartialEq)]
pub struct Watch {
    pub calls: String,
    pub grids: String,
    pub countries: String,
    pub states: String,
}

fn items(list: &str) -> impl Iterator<Item = String> + '_ {
    list.split(',').map(|i| i.trim().to_ascii_uppercase()).filter(|i| !i.is_empty())
}

impl Watch {
    pub fn load(get: impl Fn(&str) -> Option<String>) -> Self {
        let get = |key| get(key).unwrap_or_default();
        Self { calls: get("watch_calls"), grids: get("watch_grids"), countries: get("watch_countries"), states: get("watch_states") }
    }

    pub fn save(&self, mut set: impl FnMut(&str, String)) {
        set("watch_calls", self.calls.clone());
        set("watch_grids", self.grids.clone());
        set("watch_countries", self.countries.clone());
        set("watch_states", self.states.clone());
    }

    /// Why this station is wanted, or nothing. A call ending in `*` is a prefix,
    /// a grid matches from the left, and a country by any part of its name.
    pub fn reasons(&self, call: &str, grid: Option<&str>, country: Option<&str>, state: Option<&str>) -> Vec<String> {
        let mut out = Vec::new();
        if items(&self.calls).any(|w| match w.strip_suffix('*') {
            Some(prefix) => call.starts_with(prefix),
            None => call == w,
        }) {
            out.push(format!("Call {call}"));
        }
        if let Some(grid) = grid.filter(|g| items(&self.grids).any(|w| g.to_ascii_uppercase().starts_with(&w))) {
            out.push(format!("Grid {grid}"));
        }
        if let Some(country) = country.filter(|c| items(&self.countries).any(|w| c.to_ascii_uppercase().contains(&w))) {
            out.push(format!("Country {country}"));
        }
        if let Some(state) = state.filter(|s| items(&self.states).any(|w| w == *s)) {
            out.push(format!("State {state}"));
        }
        out
    }
}

/// US states by callsign, from the database that WSJT-Z ships.
pub struct States(Connection);

impl States {
    pub fn open(path: &Path) -> Option<Self> {
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok().map(Self)
    }

    pub fn lookup(&self, call: &str) -> Option<String> {
        // In a compound call the longest part is the licensed one.
        let base = call.split('/').max_by_key(|p| p.len())?;
        self.0.query_row("select state from USState where call = ?1", [base], |row| row.get(0)).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_what_is_asked_for() {
        let watch = Watch { calls: "k1abc, VP8*".into(), grids: "em4".into(), countries: "japan".into(), states: "wy, ND".into() };
        let why = |call, grid, country, state| watch.reasons(call, grid, country, state);
        assert_eq!(why("K1ABC", None, None, None), ["Call K1ABC"]);
        assert_eq!(why("VP8XYZ", Some("GD18"), None, None), ["Call VP8XYZ"]);
        assert_eq!(why("W9XYZ", Some("EM48"), Some("Japan"), Some("WY")), ["Grid EM48", "Country Japan", "State WY"]);
        assert!(why("K1ABD", Some("FN42"), Some("Italy"), Some("CO")).is_empty());
        assert!(Watch::default().reasons("K1ABC", Some("FN42"), Some("Japan"), Some("WY")).is_empty());
    }
}
