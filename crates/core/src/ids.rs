use std::fmt;
use std::str::FromStr;

use crate::Error;

/// Short, typed, token-cheap id for anything in the brain: `m42` (memory), `e7` (entity),
/// `l3` (link), `t9` (timeline event), `s5` (session), `k12` (task), `a7` (approval), `i30`
/// (inbox item), `j5` (job: an environment's creation or one command). The number is the SQLite rowid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemId {
    Memory(i64),
    Entity(i64),
    Link(i64),
    Event(i64),
    Session(i64),
    Task(i64),
    Approval(i64),
    Inbox(i64),
    Job(i64),
}

impl ItemId {
    pub fn num(self) -> i64 {
        match self {
            Self::Memory(n)
            | Self::Entity(n)
            | Self::Link(n)
            | Self::Event(n)
            | Self::Session(n)
            | Self::Task(n)
            | Self::Approval(n)
            | Self::Inbox(n)
            | Self::Job(n) => n,
        }
    }

    fn prefix(self) -> char {
        match self {
            Self::Memory(_) => 'm',
            Self::Entity(_) => 'e',
            Self::Link(_) => 'l',
            Self::Event(_) => 't',
            Self::Session(_) => 's',
            Self::Task(_) => 'k',
            Self::Approval(_) => 'a',
            Self::Inbox(_) => 'i',
            Self::Job(_) => 'j',
        }
    }
}

impl fmt::Display for ItemId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", self.prefix(), self.num())
    }
}

impl FromStr for ItemId {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Error> {
        let s = s.trim();
        let bad = || {
            Error::invalid(format!("'{s}' is not an AgentSuite id. Ids look like m42 (memory), e7 (entity), l3 (link), t9 (event), s5 (session), k12 (task), a7 (approval), i30 (inbox), j5 (job)."))
                .fix("brain_search({\"query\":\"...\"}) returns ids you can use")
        };
        let mut chars = s.chars();
        let p = chars.next().ok_or_else(bad)?;
        let n: i64 = chars.as_str().parse().map_err(|_| bad())?;
        if n <= 0 {
            return Err(bad());
        }
        Ok(match p.to_ascii_lowercase() {
            'm' => Self::Memory(n),
            'e' => Self::Entity(n),
            'l' => Self::Link(n),
            't' => Self::Event(n),
            's' => Self::Session(n),
            'k' => Self::Task(n),
            'a' => Self::Approval(n),
            'i' => Self::Inbox(n),
            'j' => Self::Job(n),
            _ => return Err(bad()),
        })
    }
}

impl serde::Serialize for ItemId {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for ItemId {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        for s in ["m42", "e7", "l3", "t9", "s5", "k12", "a7", "i30", "j5"] {
            assert_eq!(s.parse::<ItemId>().unwrap().to_string(), s);
        }
        assert_eq!("M42".parse::<ItemId>().unwrap(), ItemId::Memory(42));
        assert!("x1".parse::<ItemId>().is_err());
        assert!("m0".parse::<ItemId>().is_err());
        assert!("m".parse::<ItemId>().is_err());
        assert!("42".parse::<ItemId>().is_err());
    }
}
