//! uid -> user name via `/etc/passwd`.
use std::collections::HashMap;

pub fn parse_passwd(text: &str) -> HashMap<u32, String> {
    let mut m = HashMap::new();
    for l in text.lines() {
        let mut f = l.split(':');
        if let (Some(name), Some(_), Some(uid)) = (f.next(), f.next(), f.next().and_then(|u| u.parse::<u32>().ok())) {
            // The first entry for a uid wins (e.g. `root` before aliases).
            m.entry(uid).or_insert_with(|| name.to_string());
        }
    }
    m
}

#[derive(Default, Clone)]
pub struct Users(HashMap<u32, String>);

impl Users {
    pub fn load() -> Self {
        Self(std::fs::read_to_string("/etc/passwd").map(|t| parse_passwd(&t)).unwrap_or_default())
    }
    /// The user's name, or the numeric uid when unknown.
    pub fn name(&self, uid: u32) -> String {
        self.0.get(&uid).cloned().unwrap_or_else(|| uid.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_falls_back() {
        let u = Users(parse_passwd("root:x:0:0:root:/root:/bin/bash\n# c\nbroken\nanthony:x:1000:1000::/home/a:/bin/bash\ntoor:x:0:0::/:/bin/sh\n"));
        assert_eq!(u.name(0), "root");
        assert_eq!(u.name(1000), "anthony");
        assert_eq!(u.name(4242), "4242");
    }

    #[test]
    fn live_root_exists() {
        assert_eq!(Users::load().name(0), "root");
    }
}
