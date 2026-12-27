//! Callsign to DXCC entity and continent, from the `cty.dat` that WSJT-X ships.

use std::collections::HashMap;
use std::path::Path;

#[derive(Clone, Debug, PartialEq)]
pub struct Entity {
    pub name: String,
    pub continent: String,
}

#[derive(Default)]
pub struct Cty {
    entities: Vec<Entity>,
    prefixes: HashMap<String, usize>,
    exact: HashMap<String, usize>,
}

impl Cty {
    pub fn load(path: &Path) -> Option<Self> {
        let cty = Self::parse(&String::from_utf8_lossy(&std::fs::read(path).ok()?));
        (!cty.entities.is_empty()).then_some(cty)
    }

    fn parse(text: &str) -> Self {
        let mut cty = Self::default();
        for block in text.split(';') {
            let fields: Vec<&str> = block.splitn(9, ':').map(str::trim).collect();
            if fields.len() < 9 {
                continue;
            }
            // A starred entity counts for contests only, not for DXCC.
            if fields[7].starts_with('*') {
                continue;
            }
            let index = cty.entities.len();
            cty.entities.push(Entity { name: fields[0].into(), continent: fields[3].into() });
            for alias in fields[8].split(',') {
                // Drop the per-prefix zone and position overrides.
                let alias = alias.trim().split(['(', '[', '<', '{', '~']).next().unwrap_or("");
                match alias.strip_prefix('=') {
                    Some(call) => cty.exact.insert(call.into(), index),
                    None => cty.prefixes.insert(alias.into(), index),
                };
            }
        }
        cty
    }

    pub fn lookup(&self, call: &str) -> Option<&Entity> {
        if let Some(&i) = self.exact.get(call) {
            return Some(&self.entities[i]);
        }
        // In a compound call the shorter part says where the station is.
        let part = call
            .split('/')
            .filter(|p| p.len() > 1 && !matches!(*p, "MM" | "AM" | "QRP"))
            .min_by_key(|p| p.len())?;
        (1..=part.len()).rev().find_map(|n| self.prefixes.get(part.get(..n)?)).map(|&i| &self.entities[i])
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub const SAMPLE: &str = "United States:  05: 08: NA: 37.6: 91.9: 5.0: K:\n    K,N,W,=KG4AA;\n\
        Guantanamo Bay: 08: 11: NA: 20.0: 75.0: 5.0: KG4:\n    KG4;\n\
        Sicily:  15: 28: EU: 37.5: -14.0: -1.0: *IT9:\n    IT9;\n\
        Italy:  15: 28: EU: 42.8: -12.6: -1.0: I:\n    I(15)[28];\n";

    pub fn sample() -> Cty {
        Cty::parse(SAMPLE)
    }

    #[test]
    fn longest_prefix_exact_calls_and_compounds() {
        let cty = sample();
        let name = |c| cty.lookup(c).map(|e| e.name.as_str());
        assert_eq!(name("K1ABC"), Some("United States"));
        assert_eq!(name("KG4XY"), Some("Guantanamo Bay"));
        assert_eq!(name("KG4AA"), Some("United States"));
        assert_eq!(name("IT9ABC"), Some("Italy"));
        assert_eq!(name("I/K1ABC"), Some("United States")); // one-letter parts are ignored
        assert_eq!(name("K1ABC/P"), Some("United States"));
        assert_eq!(name("ZZ9ZZ"), None);
    }
}
