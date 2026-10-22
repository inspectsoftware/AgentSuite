use std::str::FromStr;

use crate::Error;

macro_rules! str_enum {
    ($(#[$meta:meta])* $name:ident, $what:literal { $($variant:ident = $s:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($variant),+ }

        impl $name {
            pub const ALL: &'static [$name] = &[$(Self::$variant),+];

            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $s),+ }
            }
        }

        impl FromStr for $name {
            type Err = Error;
            fn from_str(s: &str) -> Result<Self, Error> {
                match s.trim().to_ascii_lowercase().as_str() {
                    $($s => Ok(Self::$variant),)+
                    other => Err(Error::invalid(format!(
                        concat!("unknown ", $what, " '{}'. Allowed: {}"),
                        other,
                        [$($s),+].join(", ")
                    ))),
                }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

str_enum!(
    /// What a memory is. `profile`, `preference` and `focus` (plus anything pinned) form the
    /// always-loaded core layer; `digest` is written by the daemon.
    MemoryKind, "memory kind" {
        Fact = "fact",
        Decision = "decision",
        Lesson = "lesson",
        Howto = "howto",
        Profile = "profile",
        Preference = "preference",
        Focus = "focus",
        Digest = "digest",
    }
);

impl MemoryKind {
    /// Kinds that belong to the core layer of the boot briefing.
    pub fn is_core(self) -> bool {
        matches!(self, Self::Profile | Self::Preference | Self::Focus)
    }
}

str_enum!(
    EntityKind, "entity kind" {
        Project = "project",
        Person = "person",
        Topic = "topic",
        File = "file",
        Tool = "tool",
        Environment = "environment",
    }
);

str_enum!(
    LinkRel, "link type" {
        RelatesTo = "relates_to",
        DependsOn = "depends_on",
        PartOf = "part_of",
        DecidedIn = "decided_in",
        AuthoredBy = "authored_by",
    }
);

str_enum!(
    /// Who vouches for a memory's text. `untrusted` text (web pages, files, plugin output) is
    /// returned wrapped in delimiters and never enters the core layer.
    Source, "source" {
        Agent = "agent",
        Human = "human",
        Untrusted = "untrusted",
    }
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_teach() {
        assert_eq!("Decision".parse::<MemoryKind>().unwrap(), MemoryKind::Decision);
        assert_eq!("part_of".parse::<LinkRel>().unwrap(), LinkRel::PartOf);
        let e = "company".parse::<EntityKind>().unwrap_err();
        assert!(e.message.contains("project, person, topic"), "{}", e.message);
        assert_eq!(serde_json::to_string(&LinkRel::DependsOn).unwrap(), "\"depends_on\"");
    }
}
