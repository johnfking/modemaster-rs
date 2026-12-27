//! The automation choices, kept free of audio and radio: which stations pass the
//! filters, who to work next, and who is waiting.

use std::collections::{HashMap, HashSet};

use crate::seq::{Parsed, Payload};

pub const CONTINENTS: [&str; 7] = ["NA", "SA", "EU", "AF", "AS", "OC", "AN"];
/// How long a caller stays in the queue without being heard again.
const QUEUE_MS: u64 = 5 * 60_000;
/// How recently a waiting station must have been heard to be called unasked.
const FRESH_MS: u64 = 2 * 60_000;
/// How long a station that did not answer is left alone.
const SKIP_MS: u64 = 30 * 60_000;
/// How long after a contact a repeated report is treated as part of it.
const RECENT_MS: u64 = 10 * 60_000;

/// What makes one station more wanted than another, compared left to right.
pub type Rank = (bool, bool, bool, bool, bool, bool, i32);

/// How a station compares with the log.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tags {
    /// Worked on this band.
    pub worked: bool,
    /// Has heard us on this band and mode lately.
    pub heard_me: bool,
    /// On the watch list.
    pub watched: bool,
    /// Activating a park, by its own CQ or a pota.app spot.
    pub pota: bool,
    /// A CQ aimed somewhere we are not, such as "CQ DX" from our continent.
    pub not_for_us: bool,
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
    pub fn rank(&self, snr: i32) -> Rank {
        (!self.worked, self.heard_me, self.new_entity, self.new_entity_band, self.new_grid, self.new_call, snr)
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
    /// Auto Call answers those who have heard us before anyone else.
    pub prefer_heard: bool,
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
            prefer_heard: true,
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
            prefer_heard: get("prefer_heard").map_or(d.prefer_heard, |v| v == "true"),
        }
    }

    pub fn save(&self, mut set: impl FnMut(&str, String)) {
        set("min_snr", self.min_snr.to_string());
        set("continents", self.continents.to_string());
        set("only_new_call", self.only_new_call.to_string());
        set("only_new_entity", self.only_new_entity.to_string());
        set("only_new_grid", self.only_new_grid.to_string());
        set("ignore", self.ignore.clone());
        set("prefer_heard", self.prefer_heard.to_string());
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
        cq.to.is_none()
            && cq_for_us(text, &cq.from, tags.continent.as_deref(), home)
            && wanted_continent
            && !tags.worked
            && !self.ignores(&cq.from)
            && snr >= self.min_snr
            && (!self.only_new_call || tags.new_call)
            && (!self.only_new_entity || tags.new_entity)
            && (!self.only_new_grid || tags.new_grid)
    }
}

/// "CQ DX" wants another continent; "CQ EU" and the like want that one.
/// `theirs` is the caller's continent and `home` ours.
pub fn cq_for_us(text: &str, from: &str, theirs: Option<&str>, home: Option<&str>) -> bool {
    match (text.split_whitespace().nth(1).filter(|w| *w != from), home) {
        (Some("DX"), Some(home)) => theirs != Some(home),
        (Some(area), Some(home)) if CONTINENTS.contains(&area) => area == home,
        _ => true,
    }
}

/// The things the activity list can be narrowed to.
pub const WANTS: [&str; 7] = ["Hears Me", "New DXCC", "New Band DXCC", "New Grid", "New Call", "Watched", "POTA"];
/// The bit of [`Show::wants`] for POTA, which also turns on fetching spots.
pub const WANT_POTA: u8 = 1 << 6;

/// What the activity list is narrowed to. Nothing ticked shows everything.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Show {
    pub cq_only: bool,
    /// Leave out CQs aimed somewhere we are not.
    pub for_us: bool,
    /// Bits in the order of [`WANTS`]: a station needs any one of those ticked.
    pub wants: u8,
    /// Bits in the order of [`CONTINENTS`]: a station must be on one of them.
    pub continents: u8,
}

impl Show {
    pub fn load(get: impl Fn(&str) -> Option<String>) -> Self {
        let bits = |key| get(key).and_then(|v| v.parse().ok()).unwrap_or(0);
        let on = |key| get(key).as_deref() == Some("true");
        Self { cq_only: on("cq_only"), for_us: on("show_for_us"), wants: bits("show_wants"), continents: bits("show_continents") }
    }

    pub fn save(&self, mut set: impl FnMut(&str, String)) {
        set("cq_only", self.cq_only.to_string());
        set("show_for_us", self.for_us.to_string());
        set("show_wants", self.wants.to_string());
        set("show_continents", self.continents.to_string());
    }

    /// How many boxes are ticked.
    pub fn ticked(&self) -> u32 {
        u32::from(self.cq_only) + u32::from(self.for_us) + self.wants.count_ones() + self.continents.count_ones()
    }

    /// Whether a message from a station like this passes.
    pub fn passes(&self, is_cq: bool, tags: &Tags) -> bool {
        let has = [tags.heard_me, tags.new_entity, tags.new_entity_band, tags.new_grid, tags.new_call, tags.watched, tags.pota];
        let wanted = self.wants == 0 || has.iter().enumerate().any(|(i, on)| *on && self.wants & (1 << i) != 0);
        let here = self.continents == 0
            || tags.continent.as_deref().and_then(|c| CONTINENTS.iter().position(|x| *x == c)).is_some_and(|i| self.continents & (1 << i) != 0);
        (is_cq || !self.cq_only) && !(self.for_us && tags.not_for_us) && wanted && here
    }
}

/// A station waiting to be worked.
#[derive(Clone, Debug)]
pub struct Waiting<L> {
    pub call: String,
    /// The decode it was last heard in.
    pub line: L,
    /// Put there by the operator, so worked even with automation off.
    pub manual: bool,
    /// Sent to the back of the line: stays until worked or removed.
    pub skipped: bool,
    /// Just skipped, so not called again before someone else has had a turn.
    pub resting: bool,
    heard: u64,
}

pub struct Auto<L> {
    /// Call CQ whenever idle.
    pub cq: bool,
    /// Answer wanted CQs whenever idle.
    pub call: bool,
    pub queue: Vec<Waiting<L>>,
    skip: HashMap<String, u64>,
    /// Taken out by the operator, and left alone until picked again.
    removed: HashSet<String>,
    recent: HashMap<String, u64>,
}

impl<L: Clone> Default for Auto<L> {
    fn default() -> Self {
        Self { cq: false, call: false, queue: Vec::new(), skip: HashMap::new(), removed: HashSet::new(), recent: HashMap::new() }
    }
}

impl<L: Clone> Auto<L> {
    pub fn on(&self) -> bool {
        self.cq || self.call
    }

    /// Join the back of the line, or be heard again. The operator's picks go
    /// to the front, in the order picked.
    pub fn wait(&mut self, call: &str, line: L, manual: bool, now: u64) {
        match self.queue.iter_mut().find(|w| w.call == call) {
            Some(w) => {
                w.line = line;
                w.heard = now;
            }
            None => self.queue.push(Waiting { call: call.into(), line, manual: false, skipped: false, resting: false, heard: now }),
        }
        if manual && let Some(at) = self.queue.iter().position(|w| w.call == call) {
            let mut w = self.queue.remove(at);
            w.manual = true;
            w.resting = false;
            let front = self.queue.iter().take_while(|w| w.manual).count();
            self.queue.insert(front, w);
        }
    }

    /// Send a station to the back of the line, to be worked later.
    pub fn later(&mut self, call: &str) {
        if let Some(at) = self.queue.iter().position(|w| w.call == call) {
            let mut w = self.queue.remove(at);
            (w.manual, w.skipped, w.resting) = (false, true, true);
            self.queue.push(w);
        }
    }

    /// Someone else is being worked, so those skipped may be called again.
    pub fn wake(&mut self) {
        self.queue.iter_mut().for_each(|w| w.resting = false);
    }

    pub fn resting(&self, call: &str) -> bool {
        self.queue.iter().any(|w| w.call == call && w.resting)
    }

    /// Move one station to where another is.
    pub fn move_to(&mut self, call: &str, target: &str) {
        let place = |c: &str| self.queue.iter().position(|w| w.call == c);
        if let (Some(from), Some(to)) = (place(call), place(target)) {
            let w = self.queue.remove(from);
            self.queue.insert(to, w);
        }
    }

    pub fn remove(&mut self, call: &str) {
        self.queue.retain(|w| w.call != call);
    }

    pub fn expire(&mut self, now: u64) {
        self.queue.retain(|w| w.manual || w.skipped || now.saturating_sub(w.heard) < QUEUE_MS);
    }

    /// The first in line that may be worked now: the operator's picks always,
    /// the others under automation or while working through the line.
    pub fn next(&mut self, now: u64, running: bool) -> Option<Waiting<L>> {
        self.expire(now);
        let all = running || self.on();
        let fresh = |w: &Waiting<L>| now.saturating_sub(w.heard) < FRESH_MS;
        let at = self.queue.iter().position(|w| w.manual || (all && !w.resting && fresh(w) && !self.skipped(&w.call, now)))?;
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
        self.removed.contains(call) || self.skip.get(call).is_some_and(|until| now < *until)
    }

    /// The operator wants this one left alone.
    pub fn ban(&mut self, call: &str) {
        self.removed.insert(call.into());
        self.remove(call);
    }

    /// The operator has picked this one, whatever was said before.
    pub fn allow(&mut self, call: &str) {
        self.removed.remove(call);
        self.skip.remove(call);
    }

    /// Skipped and still in the room, so only worked from there.
    pub fn passed_over(&self, call: &str) -> bool {
        self.queue.iter().any(|w| w.call == call && w.skipped)
    }

    /// A waiting station was heard calling.
    pub fn heard(&mut self, call: &str, line: L, now: u64) {
        if let Some(w) = self.queue.iter_mut().find(|w| w.call == call) {
            (w.line, w.heard) = (line, now);
        }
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
        let order = |a: &Auto<u8>| a.queue.iter().map(|w| w.call.clone()).collect::<Vec<_>>();
        for call in ["FIRST", "SECOND", "THIRD"] {
            a.wait(call, 0, false, 0);
        }
        assert!(a.next(1, false).is_none(), "nothing is worked unasked");
        a.wait("FIRST", 1, false, 1);
        assert_eq!(order(&a), ["FIRST", "SECOND", "THIRD"], "calling again keeps the place");
        a.move_to("THIRD", "FIRST");
        assert_eq!(order(&a), ["THIRD", "FIRST", "SECOND"]);
        a.wait("SECOND", 0, true, 1);
        assert_eq!(a.next(2, false).unwrap().call, "SECOND", "a pick goes first");
        assert_eq!(a.next(3, true).unwrap().call, "THIRD", "then the line in order");
        a.give_up("FIRST", 3);
        a.wait("FIRST", 0, false, 4);
        assert!(a.next(5, true).is_none());
        a.wait("OLD", 0, false, 0);
        assert!(a.next(QUEUE_MS + 1, true).is_none());

        a.queue.clear();
        a.wait("A", 0, false, 0);
        a.wait("B", 0, false, 0);
        a.later("A");
        assert_eq!(order(&a), ["B", "A"]);
        assert_eq!(a.next(1, true).unwrap().call, "B");
        assert!(a.next(1, true).is_none(), "not straight back to the one skipped");
        a.wake();
        a.expire(QUEUE_MS * 2);
        assert_eq!(order(&a), ["A"], "it stays in the room");
        assert!(a.next(QUEUE_MS * 2, true).is_none(), "but is not called out of the blue");
        a.heard("A", 0, QUEUE_MS * 2);
        assert_eq!(a.next(QUEUE_MS * 2 + 1, true).unwrap().call, "A");

        a.ban("A");
        assert!(a.skipped("A", u64::MAX), "removed for good");
        a.allow("A");
        assert!(!a.skipped("A", 0));
    }
}
