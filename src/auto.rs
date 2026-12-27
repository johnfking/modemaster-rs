//! The automation choices, kept free of audio and radio: which stations pass the
//! filters, who to work next, and who is waiting.

use std::collections::HashMap;

use crate::seq::{Parsed, Payload};

pub const CONTINENTS: [&str; 7] = ["NA", "SA", "EU", "AF", "AS", "OC", "AN"];
/// How long a caller stays in the queue without being heard again.
const QUEUE_MS: u64 = 5 * 60_000;
/// How long a station that did not answer is left alone.
const SKIP_MS: u64 = 30 * 60_000;
/// How long after a contact a repeated report is treated as part of it.
const RECENT_MS: u64 = 10 * 60_000;

/// How a station compares with the log.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tags {
    /// Worked on this band.
    pub worked: bool,
    /// Never worked on any band.
    pub new_call: bool,
    pub new_entity: bool,
    pub new_entity_band: bool,
    /// Grid not worked on this band.
    pub new_grid: bool,
    pub entity: Option<String>,
    pub continent: Option<String>,
}

impl Tags {
    /// Bigger is more wanted.
    pub fn rank(&self, snr: i32) -> (bool, bool, bool, bool, bool, i32) {
        (!self.worked, self.new_entity, self.new_entity_band, self.new_grid, self.new_call, snr)
    }

    /// The most notable thing about the station, for the decode list.
    pub fn alert(&self) -> Option<&'static str> {
        match () {
            _ if self.worked => None,
            _ if self.new_entity => Some("NEW DXCC"),
            _ if self.new_entity_band => Some("DXCC new on band"),
            _ if self.new_grid => Some("new grid"),
            _ => None,
        }
    }
}

/// Limits on what Auto Call picks. Stations worked on the band are never picked.
#[derive(Clone, Debug, PartialEq)]
pub struct Filter {
    pub min_snr: i32,
    /// Continents wanted, one bit for each of [`CONTINENTS`].
    pub continents: u8,
    pub only_new_call: bool,
    pub only_new_entity: bool,
    pub only_new_grid: bool,
    /// Calls never to work, separated by spaces or commas; `XX*` is a prefix.
    pub ignore: String,
    /// Transmissions of one message before giving up, under automation.
    pub retries: u32,
}

impl Default for Filter {
    fn default() -> Self {
        Self {
            min_snr: -20,
            continents: 0x7f,
            only_new_call: false,
            only_new_entity: false,
            only_new_grid: false,
            ignore: String::new(),
            retries: 5,
        }
    }
}

impl Filter {
    pub fn load(get: impl Fn(&str) -> Option<String>) -> Self {
        let d = Self::default();
        let flag = |key| get(key).as_deref() == Some("true");
        Self {
            min_snr: get("min_snr").and_then(|v| v.parse().ok()).unwrap_or(d.min_snr),
            continents: get("continents").and_then(|v| v.parse().ok()).unwrap_or(d.continents),
            only_new_call: flag("only_new_call"),
            only_new_entity: flag("only_new_entity"),
            only_new_grid: flag("only_new_grid"),
            ignore: get("ignore").unwrap_or_default(),
            retries: get("retries").and_then(|v| v.parse().ok()).unwrap_or(d.retries),
        }
    }

    pub fn save(&self, mut set: impl FnMut(&str, String)) {
        set("min_snr", self.min_snr.to_string());
        set("continents", self.continents.to_string());
        set("only_new_call", self.only_new_call.to_string());
        set("only_new_entity", self.only_new_entity.to_string());
        set("only_new_grid", self.only_new_grid.to_string());
        set("ignore", self.ignore.clone());
        set("retries", self.retries.to_string());
    }

    pub fn ignores(&self, call: &str) -> bool {
        self.ignore.split([' ', ',']).filter(|w| !w.is_empty()).any(|w| {
            let w = w.to_ascii_uppercase();
            match w.strip_suffix('*') {
                Some(prefix) => call.starts_with(prefix),
                None => call.split('/').any(|part| part == w) || call == w,
            }
        })
    }

    /// Whether Auto Call may answer this CQ. `home` is our continent.
    pub fn wants_cq(&self, text: &str, cq: &Parsed, snr: i32, tags: &Tags, home: Option<&str>) -> bool {
        let wanted_continent = match &tags.continent {
            Some(c) => CONTINENTS.iter().position(|x| x == c).is_none_or(|i| self.continents & (1 << i) != 0),
            // Unknown places pass only when nothing is excluded.
            None => self.continents == 0x7f,
        };
        // "CQ DX" wants another continent; "CQ EU" and the like want that one.
        let directed = text.split_whitespace().nth(1).filter(|w| *w != cq.from);
        let for_us = match (directed, home) {
            (Some("DX"), Some(home)) => tags.continent.as_deref() != Some(home),
            (Some(area), Some(home)) if CONTINENTS.contains(&area) => area == home,
            _ => true,
        };
        cq.to.is_none()
            && for_us
            && wanted_continent
            && !tags.worked
            && !self.ignores(&cq.from)
            && snr >= self.min_snr
            && (!self.only_new_call || tags.new_call)
            && (!self.only_new_entity || tags.new_entity)
            && (!self.only_new_grid || tags.new_grid)
    }
}

/// A station waiting to be worked.
#[derive(Clone, Debug)]
pub struct Waiting<L> {
    pub call: String,
    /// The decode it was last heard in.
    pub line: L,
    pub rank: (bool, bool, bool, bool, bool, i32),
    /// Put there by the operator, so worked even with automation off.
    pub manual: bool,
    heard: u64,
}

pub struct Auto<L> {
    /// Call CQ whenever idle.
    pub cq: bool,
    /// Answer wanted CQs whenever idle.
    pub call: bool,
    pub queue: Vec<Waiting<L>>,
    skip: HashMap<String, u64>,
    recent: HashMap<String, u64>,
}

impl<L: Clone> Default for Auto<L> {
    fn default() -> Self {
        Self { cq: false, call: false, queue: Vec::new(), skip: HashMap::new(), recent: HashMap::new() }
    }
}

impl<L: Clone> Auto<L> {
    pub fn on(&self) -> bool {
        self.cq || self.call
    }

    pub fn wait(&mut self, call: &str, line: L, rank: (bool, bool, bool, bool, bool, i32), manual: bool, now: u64) {
        match self.queue.iter_mut().find(|w| w.call == call) {
            Some(w) => {
                w.line = line;
                w.rank = rank;
                w.manual |= manual;
                w.heard = now;
            }
            None => self.queue.push(Waiting { call: call.into(), line, rank, manual, heard: now }),
        }
    }

    pub fn remove(&mut self, call: &str) {
        self.queue.retain(|w| w.call != call);
    }

    pub fn expire(&mut self, now: u64) {
        self.queue.retain(|w| w.manual || now.saturating_sub(w.heard) < QUEUE_MS);
    }

    /// The operator's picks in order, then, under automation, the best caller.
    pub fn next(&mut self, now: u64) -> Option<Waiting<L>> {
        self.expire(now);
        let at = self.queue.iter().position(|w| w.manual).or_else(|| {
            let on = self.on();
            let free = |w: &Waiting<L>| on && !self.skipped(&w.call, now);
            self.queue.iter().enumerate().filter(|(_, w)| free(w)).max_by_key(|(_, w)| w.rank).map(|(i, _)| i)
        })?;
        Some(self.queue.remove(at))
    }

    pub fn has_manual(&self) -> bool {
        self.queue.iter().any(|w| w.manual)
    }

    pub fn give_up(&mut self, call: &str, now: u64) {
        self.skip.insert(call.into(), now + SKIP_MS);
        self.remove(call);
    }

    pub fn skipped(&self, call: &str, now: u64) -> bool {
        self.skip.get(call).is_some_and(|until| now < *until)
    }

    pub fn logged(&mut self, call: &str, now: u64) {
        self.recent.insert(call.into(), now + RECENT_MS);
        self.remove(call);
    }

    /// Logged so recently that a report from them is a repeat.
    pub fn just_logged(&self, call: &str, now: u64) -> bool {
        self.recent.get(call).is_some_and(|until| now < *until)
    }
}

/// Whether a message addressed to us is someone wanting a contact.
pub fn is_calling(p: &Parsed) -> bool {
    !matches!(p.payload, Payload::Rrr | Payload::Rr73 | Payload::Bye)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seq::parse;

    fn tags(continent: &str) -> Tags {
        Tags { new_call: true, continent: Some(continent.into()), ..Tags::default() }
    }

    fn wants(f: &Filter, text: &str, t: &Tags) -> bool {
        f.wants_cq(text, &parse(text).unwrap(), -10, t, Some("NA"))
    }

    #[test]
    fn filters_cqs() {
        let mut f = Filter::default();
        assert!(wants(&f, "CQ K1ABC FN42", &tags("NA")));
        assert!(!wants(&f, "CQ DX K1ABC FN42", &tags("NA")));
        assert!(wants(&f, "CQ DX DL1ABC JO31", &tags("EU")));
        assert!(!wants(&f, "CQ EU DL1ABC JO31", &tags("EU")));
        assert!(!wants(&f, "W9XYZ K1ABC -10", &tags("NA")));
        assert!(!wants(&f, "CQ K1ABC FN42", &Tags { worked: true, ..tags("NA") }));
        f.ignore = "n0*, K1ABC".into();
        assert!(!wants(&f, "CQ K1ABC FN42", &tags("NA")));
        assert!(!wants(&f, "CQ N0AAA DM79", &tags("NA")));
        f.continents = 1 << 2; // Europe only
        assert!(!wants(&f, "CQ W9XYZ EM48", &tags("NA")) && wants(&f, "CQ DL1ABC JO31", &tags("EU")));
        f.only_new_entity = true;
        assert!(!wants(&f, "CQ DL1ABC JO31", &tags("EU")));
        f.min_snr = -5;
        f.only_new_entity = false;
        assert!(!wants(&f, "CQ DL1ABC JO31", &tags("EU")));
    }

    #[test]
    fn queue_order_skipping_and_expiry() {
        let mut a: Auto<u8> = Auto::default();
        a.wait("WEAK", 0, Tags::default().rank(-20), false, 0);
        a.wait("LOUD", 0, Tags::default().rank(0), false, 0);
        assert!(a.next(1).is_none(), "nothing is worked unasked with automation off");
        a.wait("PICKED", 0, Tags::default().rank(-24), true, 1);
        assert_eq!(a.next(2).unwrap().call, "PICKED");
        a.cq = true;
        assert_eq!(a.next(3).unwrap().call, "LOUD");
        a.give_up("WEAK", 3);
        a.wait("WEAK", 0, Tags::default().rank(-20), false, 4);
        assert!(a.next(5).is_none());
        a.wait("OLD", 0, Tags::default().rank(0), false, 0);
        assert!(a.next(QUEUE_MS + 1).is_none());
    }
}
