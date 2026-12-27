//! The standard FT8/FT4 QSO, as a pure state machine: decoded text in, next
//! message out. It never touches audio or the radio.

/// A decoded (or about to be sent) message split into its parts.
#[derive(Debug, PartialEq)]
pub struct Parsed {
    /// `None` for a CQ.
    pub to: Option<String>,
    pub from: String,
    pub payload: Payload,
}

#[derive(Debug, PartialEq, Clone)]
pub enum Payload {
    Grid(String),
    Report(i32),
    RReport(i32),
    Rrr,
    Rr73,
    Bye,
    None,
}

fn is_grid(w: &str) -> bool {
    let b = w.as_bytes();
    b.len() == 4 && w != "RR73" && (b'A'..=b'R').contains(&b[0]) && (b'A'..=b'R').contains(&b[1]) && b[2].is_ascii_digit() && b[3].is_ascii_digit()
}

fn is_call(w: &str) -> bool {
    w.len() >= 3 && w.chars().any(|c| c.is_ascii_digit()) && w.chars().any(|c| c.is_ascii_alphabetic())
}

/// Whether a call fits the standard message, with or without /P or /R. Others,
/// such as PJ4/K1ABC, can only be sent in full in some messages.
pub fn is_standard(call: &str) -> bool {
    let base = call.strip_suffix("/P").or_else(|| call.strip_suffix("/R")).unwrap_or(call);
    mfsk_core::msg::wsjt77::pack28(base).is_some()
}

/// The word after CQ (DX, POTA, NA, a 3-digit frequency), if it can be sent.
pub fn cq_word(text: &str) -> Option<String> {
    let w = text.trim().to_ascii_uppercase();
    let letters = (1..=4).contains(&w.len()) && w.bytes().all(|b| b.is_ascii_uppercase());
    let number = w.len() == 3 && w.bytes().all(|b| b.is_ascii_digit());
    (letters || number).then_some(w)
}

fn payload(w: Option<&str>) -> Option<Payload> {
    let Some(w) = w else { return Some(Payload::None) };
    let signed = |s: &str| (s.starts_with('+') || s.starts_with('-')).then(|| s.parse::<i32>().ok()).flatten();
    Some(match w {
        "RRR" => Payload::Rrr,
        "RR73" => Payload::Rr73,
        "73" => Payload::Bye,
        _ if is_grid(w) => Payload::Grid(w.into()),
        _ => match w.strip_prefix('R').and_then(signed) {
            Some(n) => Payload::RReport(n),
            None => Payload::Report(signed(w)?),
        },
    })
}

pub fn parse(text: &str) -> Option<Parsed> {
    let words: Vec<&str> = text.split_whitespace().map(|w| w.trim_matches(['<', '>'])).collect();
    if words.first() == Some(&"CQ") {
        // "CQ [DX|POTA|...] CALL [GRID]"
        let at = words.iter().skip(1).position(|w| is_call(w) && !is_grid(w))? + 1;
        let grid = words.get(at + 1).filter(|w| is_grid(w));
        let payload = grid.map_or(Payload::None, |g| Payload::Grid((*g).into()));
        return Some(Parsed { to: None, from: words[at].into(), payload });
    }
    if words.len() < 2 || words.len() > 3 || words[1] == "..." {
        return None;
    }
    Some(Parsed { to: Some(words[0].into()), from: words[1].into(), payload: payload(words.get(2).copied())? })
}

pub fn report(snr: i32) -> String {
    format!("{:+03}", snr.clamp(-30, 30))
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Partner {
    pub call: String,
    pub grid: String,
    pub sent: Option<i32>,
    pub received: Option<i32>,
    /// Unix seconds of the first exchange.
    pub started: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Cq,
    /// My grid.
    Tx1,
    /// Report.
    Tx2,
    /// Roger and report.
    Tx3,
    /// RR73.
    Tx4,
    /// 73.
    Tx5,
}

#[derive(Clone)]
pub struct Qso {
    pub my_call: String,
    pub my_grid: String,
    pub step: Step,
    pub partner: Partner,
    logged: bool,
    /// Directed CQ: the word after "CQ".
    pub cq_to: Option<String>,
}

/// What to do after a period.
#[derive(Debug, PartialEq, Default)]
pub struct Outcome {
    /// A contact to write to the log, once.
    pub log: Option<Partner>,
    /// Nothing more to send.
    pub finished: bool,
}

impl Qso {
    pub fn call_cq(my_call: &str, my_grid: &str) -> Self {
        Self { my_call: my_call.into(), my_grid: my_grid.into(), step: Step::Cq, partner: Partner::default(), logged: false, cq_to: None }
    }

    /// Start from a message the operator picked. `snr` is how we heard it.
    pub fn answer(my_call: &str, my_grid: &str, heard: &Parsed, snr: i32, now: u64) -> Self {
        let mut qso = Self::call_cq(my_call, my_grid);
        qso.partner = Partner { call: heard.from.clone(), started: now, ..Partner::default() };
        qso.step = Step::Tx1;
        if let Payload::Grid(g) = &heard.payload {
            qso.partner.grid = g.clone();
        }
        // If it is addressed to us, continue from where they are.
        if heard.to.as_deref() == Some(my_call) {
            qso.advance(&heard.payload, snr);
        }
        qso
    }

    /// The contact is in the log already; finish it without logging it twice.
    pub fn already_logged(&mut self) {
        self.logged = true;
    }

    /// The operator says the contact is made: what to log, unless it already is.
    pub fn log_now(&mut self) -> Option<Partner> {
        if self.logged || self.partner.call.is_empty() {
            return None;
        }
        self.logged = true;
        Some(self.partner.clone())
    }

    /// The message for our next transmit period.
    pub fn message(&self) -> String {
        let (me, him) = (&self.my_call, &self.partner.call);
        let grid = &self.my_grid[..self.my_grid.len().min(4)];
        let sent = report(self.partner.sent.unwrap_or(0));
        // A non-standard call goes in full only in CQ, sign-offs and its own first
        // call; reports are standard messages that carry it as a hash, "<...>".
        let (mine_odd, his_odd) = (!is_standard(me), self.step != Step::Cq && !is_standard(him));
        let report = match self.step {
            Step::Tx2 => sent,
            Step::Tx3 => format!("R{sent}"),
            _ => String::new(),
        };
        match self.step {
            Step::Cq if mine_odd => format!("CQ {me}"),
            Step::Cq => match &self.cq_to {
                Some(to) => format!("CQ {to} {me} {grid}"),
                None => format!("CQ {me} {grid}"),
            },
            Step::Tx1 if mine_odd => format!("<{him}> {me}"),
            Step::Tx1 if his_odd => format!("<{him}> {me} {grid}"),
            Step::Tx1 => format!("{him} {me} {grid}"),
            Step::Tx2 | Step::Tx3 if mine_odd => format!("{him} <{me}> {report}"),
            Step::Tx2 | Step::Tx3 if his_odd => format!("<{him}> {me} {report}"),
            Step::Tx2 | Step::Tx3 => format!("{him} {me} {report}"),
            Step::Tx4 | Step::Tx5 => {
                let end = if self.step == Step::Tx4 { "RR73" } else { "73" };
                match () {
                    _ if mine_odd => format!("<{him}> {me} {end}"),
                    _ if his_odd => format!("{him} <{me}> {end}"),
                    _ => format!("{him} {me} {end}"),
                }
            }
        }
    }

    fn advance(&mut self, payload: &Payload, snr: i32) {
        match *payload {
            Payload::Grid(ref g) => {
                self.partner.grid = g.clone();
                self.partner.sent.get_or_insert(snr);
                self.step = Step::Tx2;
            }
            Payload::None => {
                self.partner.sent.get_or_insert(snr);
                self.step = Step::Tx2;
            }
            Payload::Report(r) => {
                self.partner.received = Some(r);
                self.partner.sent.get_or_insert(snr);
                self.step = Step::Tx3;
            }
            Payload::RReport(r) => {
                self.partner.received = Some(r);
                self.partner.sent.get_or_insert(snr);
                self.step = Step::Tx4;
            }
            Payload::Rrr | Payload::Rr73 => self.step = Step::Tx5,
            Payload::Bye => {}
        }
    }

    /// Feed the messages decoded in one of the partner's periods, with their SNRs.
    pub fn heard(&mut self, messages: &[(Parsed, i32)], now: u64) -> Outcome {
        let mine = |p: &Parsed| p.to.as_deref() == Some(self.my_call.as_str());
        if self.step == Step::Cq {
            // The strongest of those answering.
            let Some((p, snr)) = messages.iter().filter(|(p, _)| mine(p)).max_by_key(|(_, snr)| *snr) else {
                return Outcome::default();
            };
            self.partner = Partner { call: p.from.clone(), started: now, ..Partner::default() };
            self.advance(&p.payload, *snr);
            return Outcome::default();
        }
        let from_partner = |p: &Parsed| p.from == self.partner.call;
        if let Some((p, snr)) = messages.iter().find(|(p, _)| mine(p) && from_partner(p)) {
            // Their sign-off: the contact is complete.
            let done = p.payload == Payload::Bye || (self.step == Step::Tx5 && matches!(p.payload, Payload::Rr73));
            if matches!(p.payload, Payload::Bye | Payload::Rr73 | Payload::Rrr) {
                let log = self.take_log();
                if done {
                    return Outcome { log, finished: true };
                }
                self.advance(&p.payload, *snr);
                return Outcome { log, finished: false };
            }
            self.advance(&p.payload, *snr);
            return Outcome::default();
        }
        // Once logged, their turning to someone else ends it. Before that we
        // keep calling, and the watchdog decides when to give up.
        let elsewhere = messages.iter().any(|(p, _)| from_partner(p) && p.to.is_some() && !mine(p));
        Outcome { log: None, finished: elsewhere && self.logged }
    }

    /// Call after each of our transmissions.
    pub fn sent(&mut self) -> Outcome {
        match self.step {
            // RR73 and 73 complete our side.
            Step::Tx4 => Outcome { log: self.take_log(), finished: false },
            Step::Tx5 => Outcome { log: self.take_log(), finished: true },
            _ => Outcome::default(),
        }
    }

    /// After RR73, silence from the partner means they have it.
    pub fn quiet_after_rr73(&self) -> bool {
        self.step == Step::Tx4 && self.logged
    }

    fn take_log(&mut self) -> Option<Partner> {
        // Both reports must have passed.
        let complete = self.partner.sent.is_some() && self.partner.received.is_some();
        if self.logged || !complete {
            return None;
        }
        self.logged = true;
        Some(self.partner.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rx(text: &str, snr: i32) -> Vec<(Parsed, i32)> {
        vec![(parse(text).unwrap(), snr)]
    }

    #[test]
    fn parses_the_common_forms() {
        let cq = parse("CQ DX K1ABC FN42").unwrap();
        assert_eq!((cq.to, cq.from.as_str(), cq.payload), (None, "K1ABC", Payload::Grid("FN42".into())));
        assert_eq!(parse("W9XYZ K1ABC R-07").unwrap().payload, Payload::RReport(-7));
        assert_eq!(parse("W9XYZ <K1ABC> +03").unwrap().payload, Payload::Report(3));
        assert_eq!(parse("W9XYZ K1ABC RR73").unwrap().payload, Payload::Rr73);
        assert_eq!(parse("TNX BOB 73 GL"), None);
    }

    #[test]
    fn answering_a_cq_runs_to_73_and_logs_once() {
        let mut q = Qso::answer("W9XYZ", "EM48xx", &parse("CQ K1ABC FN42").unwrap(), -5, 100);
        assert_eq!(q.message(), "K1ABC W9XYZ EM48");
        assert_eq!(q.sent(), Outcome::default());
        q.heard(&rx("W9XYZ K1ABC -12", -8), 115);
        assert_eq!(q.message(), "K1ABC W9XYZ R-08");
        let out = q.heard(&rx("W9XYZ K1ABC RR73", -9), 130);
        assert_eq!(q.message(), "K1ABC W9XYZ 73");
        let logged = out.log.unwrap();
        assert_eq!((logged.call.as_str(), logged.grid.as_str(), logged.sent, logged.received), ("K1ABC", "FN42", Some(-8), Some(-12)));
        assert_eq!(q.sent(), Outcome { log: None, finished: true });
    }

    #[test]
    fn calling_cq_takes_the_strongest_and_logs_on_rr73() {
        let mut q = Qso::call_cq("K1ABC", "FN42");
        assert_eq!(q.message(), "CQ K1ABC FN42");
        let mut two = rx("K1ABC W9XYZ EM48", -15);
        two.extend(rx("K1ABC N0AAA DM79", -2));
        q.heard(&two, 100);
        assert_eq!(q.message(), "N0AAA K1ABC -02");
        q.heard(&rx("K1ABC N0AAA R-11", -3), 130);
        assert_eq!(q.message(), "N0AAA K1ABC RR73");
        assert_eq!(q.sent().log.unwrap().received, Some(-11));
        assert!(q.quiet_after_rr73());
        assert_eq!(q.heard(&rx("K1ABC N0AAA 73", -3), 160), Outcome { log: None, finished: true });
    }

    #[test]
    fn keeps_calling_when_the_partner_answers_someone_else() {
        let mut q = Qso::answer("W9XYZ", "EM48", &parse("CQ K1ABC FN42").unwrap(), -5, 100);
        assert!(!q.heard(&[], 115).finished);
        assert!(!q.heard(&rx("N0AAA K1ABC -10", -5), 145).finished);
        assert_eq!(q.step, Step::Tx1);
    }

    #[test]
    fn standard_and_compound_calls() {
        for call in ["K1ABC", "W9XYZ/P", "G4AAA/R", "VK9XY"] {
            assert!(is_standard(call), "{call}");
        }
        for call in ["PJ4/K1ABC", "W1AW/7", "K1ABC/QRP"] {
            assert!(!is_standard(call), "{call}");
        }
        assert_eq!(cq_word(" pota "), Some("POTA".into()));
        assert_eq!((cq_word("TOOLONG"), cq_word("A1"), cq_word("")), (None, None, None));
    }

    /// Every message of a contact with one compound call can be encoded, and
    /// reads back with the same sender and recipient.
    #[test]
    fn compound_call_messages_encode() {
        use mfsk_core::msg::wsjt77::{pack77_message, Pack77Options};
        for (me, him) in [("PJ4/K1ABC", "W9XYZ"), ("W9XYZ", "PJ4/K1ABC")] {
            let mut q = Qso::answer(me, "FK52", &parse(&format!("CQ {him}")).unwrap(), -5, 1);
            q.partner.sent = Some(-5);
            for step in [Step::Tx1, Step::Tx2, Step::Tx3, Step::Tx4, Step::Tx5] {
                q.step = step;
                let text = q.message();
                assert!(pack77_message(&text, &Pack77Options::new()).is_ok(), "{text}");
                let p = parse(&text).unwrap();
                assert_eq!((p.to.as_deref(), p.from.as_str()), (Some(him), me), "{text}");
            }
            let cq = Qso::call_cq(me, "FK52").message();
            assert!(pack77_message(&cq, &Pack77Options::new()).is_ok(), "{cq}");
        }
        let mut q = Qso::call_cq("K1ABC", "FN42");
        q.cq_to = Some("POTA".into());
        assert_eq!(q.message(), "CQ POTA K1ABC FN42");
        assert!(pack77_message(&q.message(), &Pack77Options::new()).is_ok());
    }

    #[test]
    fn picking_a_reply_addressed_to_us_continues_the_exchange() {
        let q = Qso::answer("K1ABC", "FN42", &parse("K1ABC W9XYZ EM48").unwrap(), 4, 1);
        assert_eq!(q.message(), "W9XYZ K1ABC +04");
    }
}
