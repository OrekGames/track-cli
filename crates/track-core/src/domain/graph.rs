//! Work item relationship graph types and canonical link type mapping.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;

/// Canonical relationship kind between two work items.
///
/// Serializes as a snake_case string (`"blocks"`, `"blocked_by"`, `"parent_of"`,
/// `"child_of"`, `"relates_to"`, `"duplicates"`, `"duplicated_by"`, or any
/// backend-specific custom string). Defaults to [`RelationKind::RelatesTo`].
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RelationKind {
    Blocks,
    BlockedBy,
    ParentOf,
    ChildOf,
    #[default]
    RelatesTo,
    Duplicates,
    DuplicatedBy,
    Custom(String),
}

impl RelationKind {
    /// Resolve a user's spelling from the source item's perspective. A canonical
    /// name is never an alias, even if an adapter accidentally lists it.
    pub(crate) fn resolve(input: &str, aliases: &[(&str, Self)]) -> Result<Self, String> {
        let input = input.trim();
        let fallback = input.parse::<Self>()?;
        if !matches!(fallback, Self::Custom(_)) && input.eq_ignore_ascii_case(fallback.as_str()) {
            return Ok(fallback);
        }
        let mut matches = aliases
            .iter()
            .filter(|(alias, _)| input.eq_ignore_ascii_case(alias))
            .map(|(_, kind)| kind);
        let Some(kind) = matches.next() else {
            return Ok(fallback);
        };
        if matches.any(|other| other != kind) {
            return Err(format!(
                "Ambiguous relation kind '{input}', use a canonical name"
            ));
        }
        Ok(kind.clone())
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Blocks => "blocks",
            Self::BlockedBy => "blocked_by",
            Self::ParentOf => "parent_of",
            Self::ChildOf => "child_of",
            Self::RelatesTo => "relates_to",
            Self::Duplicates => "duplicates",
            Self::DuplicatedBy => "duplicated_by",
            Self::Custom(s) => s.as_str(),
        }
    }
}

impl fmt::Display for RelationKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RelationKind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err("relation kind cannot be empty".to_string());
        }
        Ok(match trimmed.to_ascii_lowercase().as_str() {
            "blocks" | "depends" | "depend" | "dep" => Self::Blocks,
            "blocked_by" | "blocked-by" | "required" | "required-for" => Self::BlockedBy,
            "parent" | "parent_of" | "parent-of" => Self::ParentOf,
            "subtask" | "subtask-of" | "child" | "child_of" | "child-of" => Self::ChildOf,
            "relates" | "relates_to" | "relates-to" | "related" => Self::RelatesTo,
            "duplicates" | "duplicate" | "dup" => Self::Duplicates,
            "duplicated_by" | "duplicated-by" => Self::DuplicatedBy,
            _ => Self::Custom(trimmed.to_string()),
        })
    }
}

impl Serialize for RelationKind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for RelationKind {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        s.parse::<Self>().map_err(serde::de::Error::custom)
    }
}

/// Directed or undirected relationship edge attached to a work item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Relation {
    pub id: String,
    pub kind: RelationKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
    pub target_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_type: Option<String>,
}

/// Backend link type definition returned by [`crate::ports::GraphPort::list_link_types`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkTypeDef {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outward: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inward: Option<String>,
    pub directed: bool,
}

/// Maps canonical link type names to one backend's native names.
///
/// A name resolves to the user's override from `[<backend>.link_mappings]`,
/// else the backend's default, else itself, so admin-defined types pass
/// through verbatim. Lookups are exact and case-sensitive.
#[derive(Debug, Clone)]
pub struct LinkTypeMap {
    defaults: &'static [(&'static str, &'static str)],
    overrides: HashMap<String, String>,
}

impl LinkTypeMap {
    pub fn new(
        defaults: &'static [(&'static str, &'static str)],
        overrides: HashMap<String, String>,
    ) -> Self {
        Self {
            defaults,
            overrides,
        }
    }

    /// Translate v2 configuration keys using the same policy as user input.
    /// Explicit canonical mappings win, followed by the original v2 mapping
    /// keys, then their alternate command spellings. Custom keys stay intact.
    pub fn normalize_overrides(
        mut mappings: HashMap<String, String>,
        aliases: &[(&str, RelationKind)],
    ) -> HashMap<String, String> {
        for name in [
            "depends",
            "required",
            "relates",
            "duplicated-by",
            "required-for",
            "depend",
            "dep",
            "duplicate",
        ] {
            if let Some(native) = mappings.remove(name)
                && let Ok(kind) = RelationKind::resolve(name, aliases)
            {
                mappings.entry(kind.as_str().to_owned()).or_insert(native);
            }
        }
        mappings
    }

    /// Identify a configured type independently of its direction. Adapters
    /// read the direction from the returned edge, never from the first key
    /// encountered in the configuration map. Ignore ambiguous reverse maps.
    pub fn configured_family(&self, native_name: &str) -> Option<RelationKind> {
        let mut kinds = self
            .overrides
            .iter()
            .filter(|(_, native)| super::strings::unicode_eq_ignore_case(native, native_name))
            .filter_map(|(name, _)| name.parse::<RelationKind>().ok())
            .map(|kind| match kind {
                RelationKind::BlockedBy => RelationKind::Blocks,
                RelationKind::DuplicatedBy => RelationKind::Duplicates,
                RelationKind::ChildOf => RelationKind::ParentOf,
                kind => kind,
            });
        let first = kinds.next()?;
        kinds.all(|kind| kind == first).then_some(first)
    }

    /// Resolve `canonical` to its native backend link type name.
    pub fn resolve(&self, canonical: &str) -> String {
        if let Some(native) = self.overrides.get(canonical) {
            return native.clone();
        }
        self.defaults
            .iter()
            .find(|(name, _)| *name == canonical)
            .map_or(canonical, |&(_, native)| native)
            .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relation_kind_round_trip_and_custom() {
        let cases = [
            (RelationKind::Blocks, "\"blocks\""),
            (RelationKind::BlockedBy, "\"blocked_by\""),
            (RelationKind::ParentOf, "\"parent_of\""),
            (RelationKind::ChildOf, "\"child_of\""),
            (RelationKind::RelatesTo, "\"relates_to\""),
            (RelationKind::Duplicates, "\"duplicates\""),
            (RelationKind::DuplicatedBy, "\"duplicated_by\""),
            (RelationKind::Custom("clones".into()), "\"clones\""),
        ];
        for (kind, expected_json) in cases {
            assert_eq!(serde_json::to_string(&kind).unwrap(), expected_json);
            assert_eq!(
                serde_json::from_str::<RelationKind>(expected_json).unwrap(),
                kind
            );
        }
        assert!(serde_json::from_str::<RelationKind>("\"\"").is_err());
        assert_eq!(RelationKind::default(), RelationKind::RelatesTo);

        assert_eq!(
            "subtask".parse::<RelationKind>().unwrap(),
            RelationKind::ChildOf
        );
        assert_eq!(
            "parent".parse::<RelationKind>().unwrap(),
            RelationKind::ParentOf
        );
        assert_eq!("dep".parse::<RelationKind>().unwrap(), RelationKind::Blocks);
        assert_eq!(
            "depend".parse::<RelationKind>().unwrap(),
            RelationKind::Blocks
        );
        assert_eq!(
            "depends".parse::<RelationKind>().unwrap(),
            RelationKind::Blocks
        );
        assert_eq!(
            "dup".parse::<RelationKind>().unwrap(),
            RelationKind::Duplicates
        );
        assert_eq!(
            "relates".parse::<RelationKind>().unwrap(),
            RelationKind::RelatesTo
        );
    }

    #[test]
    fn canonical_directions_win_over_aliases_and_custom_names_keep_case() {
        let aliases = [
            ("blocks", RelationKind::BlockedBy),
            ("blocked_by", RelationKind::Blocks),
            ("waits", RelationKind::BlockedBy),
        ];
        for (name, kind) in [
            (" Blocks ", RelationKind::Blocks),
            ("BLOCKED_BY", RelationKind::BlockedBy),
            (" WaItS ", RelationKind::BlockedBy),
            (" Custom Name ", RelationKind::Custom("Custom Name".into())),
        ] {
            assert_eq!(RelationKind::resolve(name, &aliases).unwrap(), kind);
        }
    }

    #[test]
    fn link_type_map_override_default_passthrough() {
        let overrides = HashMap::from([
            ("blocks".to_string(), "Custom Block".to_string()),
            ("clones".to_string(), "Cloners".to_string()),
        ]);
        let map = LinkTypeMap::new(
            &[("relates_to", "Relates"), ("blocks", "Depend")],
            overrides,
        );
        assert_eq!(map.resolve("blocks"), "Custom Block");
        assert_eq!(map.resolve("clones"), "Cloners");
        assert_eq!(map.resolve("relates_to"), "Relates");
        assert_eq!(map.resolve("nonexistent"), "nonexistent");
        assert_eq!(map.resolve("BLOCKS"), "BLOCKS");
    }
}
