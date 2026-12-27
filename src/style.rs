//! How the activity list looks: a color and a tag for each kind of message,
//! both of which the operator can change.

/// Kinds of message, most important first: a row takes the color of the first
/// kind that applies and has its color on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    MyTx,
    CurrentQso,
    CallingMe,
    Watched,
    Worked,
    HeardMe,
    NewDxcc,
    NewBandDxcc,
    NewGrid,
    Cq,
    NewCall,
    Pota,
}

pub const KINDS: [Kind; 12] = [
    Kind::MyTx,
    Kind::CurrentQso,
    Kind::CallingMe,
    Kind::Watched,
    Kind::Worked,
    Kind::HeardMe,
    Kind::NewDxcc,
    Kind::NewBandDxcc,
    Kind::NewGrid,
    Kind::Cq,
    Kind::NewCall,
    Kind::Pota,
];

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::MyTx => "My Transmission",
            Kind::CurrentQso => "Current QSO",
            Kind::CallingMe => "Calling Me",
            Kind::Worked => "Worked",
            Kind::Watched => "Watched",
            Kind::HeardMe => "Hears Me",
            Kind::NewDxcc => "New DXCC",
            Kind::NewBandDxcc => "New Band DXCC",
            Kind::NewGrid => "New Grid",
            Kind::Cq => "CQ",
            Kind::NewCall => "New Call",
            Kind::Pota => "POTA",
        }
    }

    /// Whether the kind has a tag worth showing; the rest are plain from the message.
    pub fn has_tag(self) -> bool {
        !matches!(self, Kind::MyTx | Kind::Cq)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    /// Row background.
    pub color: [u8; 3],
    pub colored: bool,
    /// Show "[Name]" beside the message.
    pub tagged: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Styles([Style; KINDS.len()]);

impl Default for Styles {
    fn default() -> Self {
        let s = |r, g, b, tagged| Style { color: [r, g, b], colored: true, tagged };
        Self([
            s(120, 95, 15, false),
            s(0, 110, 125, true),
            s(160, 35, 35, true),
            s(170, 30, 110, true),
            s(55, 55, 55, true),
            s(20, 120, 80, true),
            s(140, 25, 140, true),
            s(95, 50, 125, true),
            s(160, 85, 10, true),
            s(25, 100, 45, false),
            s(30, 70, 130, true),
            s(70, 105, 30, true),
        ])
    }
}

impl Styles {
    pub fn get(&self, kind: Kind) -> Style {
        self.0[kind as usize]
    }

    pub fn get_mut(&mut self, kind: Kind) -> &mut Style {
        &mut self.0[kind as usize]
    }

    pub fn load(get: impl Fn(&str) -> Option<String>) -> Self {
        let mut styles = Self::default();
        for kind in KINDS {
            let Some(saved) = get(&format!("style_{}", kind.label())) else { continue };
            let mut parts = saved.split(',');
            let color = parts.next().and_then(|c| u32::from_str_radix(c, 16).ok());
            let style = styles.get_mut(kind);
            if let Some(c) = color {
                style.color = [(c >> 16) as u8, (c >> 8) as u8, c as u8];
            }
            style.colored = parts.next().map_or(style.colored, |v| v == "true");
            style.tagged = parts.next().map_or(style.tagged, |v| v == "true");
        }
        styles
    }

    pub fn save(&self, mut set: impl FnMut(&str, String)) {
        for kind in KINDS {
            let s = self.get(kind);
            let [r, g, b] = s.color;
            set(&format!("style_{}", kind.label()), format!("{r:02x}{g:02x}{b:02x},{},{}", s.colored, s.tagged));
        }
    }

    /// The color for a row of these kinds, and its tags.
    pub fn apply(&self, kinds: &[Kind]) -> (Option<[u8; 3]>, String) {
        let color = KINDS.iter().filter(|k| kinds.contains(k)).map(|k| self.get(*k)).find(|s| s.colored).map(|s| s.color);
        let tags: Vec<String> = KINDS
            .iter()
            .filter(|k| kinds.contains(k) && k.has_tag() && self.get(**k).tagged)
            .map(|k| format!("[{}]", k.label()))
            .collect();
        (color, tags.join(" "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn first_kind_colors_the_row_and_all_are_tagged() {
        let mut styles = Styles::default();
        let kinds = [Kind::Cq, Kind::NewGrid, Kind::NewCall];
        assert_eq!(styles.apply(&kinds), (Some(styles.get(Kind::NewGrid).color), "[New Grid] [New Call]".into()));
        styles.get_mut(Kind::NewGrid).colored = false;
        styles.get_mut(Kind::NewCall).tagged = false;
        assert_eq!(styles.apply(&kinds), (Some(styles.get(Kind::Cq).color), "[New Grid]".into()));
        let mut saved = HashMap::new();
        styles.save(|k, v| drop(saved.insert(k.to_string(), v)));
        assert_eq!(Styles::load(|k| saved.get(k).cloned()), styles);
    }
}
