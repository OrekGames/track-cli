//! Backend schema-DDL administration models for [`crate::ports::SchemaAdminPort`].

use serde::{Deserialize, Serialize};

/// Command payload for creating a new project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateProject {
    /// Human-readable project name.
    pub name: String,
    /// Project key / short name (e.g. `"PROJ"`).
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Optional project leader / owner (user ID, handle, or `"me"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader: Option<String>,
}

/// Custom field type for schema DDL creation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CustomFieldType {
    SingleEnum,
    MultiEnum,
    State,
    Text,
    Date,
    Integer,
    Float,
    Period,
}

impl CustomFieldType {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "enum" | "single-enum" | "single_enum" | "singleenum" => Some(Self::SingleEnum),
            "multi-enum" | "multi_enum" | "multienum" => Some(Self::MultiEnum),
            "state" => Some(Self::State),
            "text" => Some(Self::Text),
            "date" => Some(Self::Date),
            "integer" | "int" => Some(Self::Integer),
            "float" => Some(Self::Float),
            "period" => Some(Self::Period),
            _ => None,
        }
    }
}

impl std::str::FromStr for CustomFieldType {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| {
            format!(
                "unknown custom field type '{s}'; expected one of: enum, multi-enum, state, text, date, integer, float, period"
            )
        })
    }
}

/// Type of value bundle backing enum/state/owned/version/build custom fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BundleType {
    Enum,
    State,
    OwnedField,
    Version,
    Build,
}

impl BundleType {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "enum" => Some(Self::Enum),
            "state" => Some(Self::State),
            "ownedfield" | "owned" | "owned-field" | "owned_field" => Some(Self::OwnedField),
            "version" => Some(Self::Version),
            "build" => Some(Self::Build),
            _ => None,
        }
    }
}

impl std::str::FromStr for BundleType {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| {
            format!(
                "unknown bundle type '{s}'; expected one of: enum, state, owned-field, version, build"
            )
        })
    }
}

/// Command payload for creating a global custom field definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateCustomField {
    pub name: String,
    pub field_type: CustomFieldType,
}

/// Command payload for creating a bundle value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateBundleValue {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_resolved: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordinal: Option<i32>,
}

/// Command payload for creating a custom field value bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateBundle {
    pub name: String,
    pub bundle_type: BundleType,
    #[serde(default)]
    pub values: Vec<CreateBundleValue>,
}

/// Command payload for attaching an existing global custom field to a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachFieldToProject {
    pub field_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    pub can_be_empty: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub empty_field_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field_type: Option<CustomFieldType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_type: Option<BundleType>,
}

/// Global custom field definition returned by [`crate::ports::SchemaAdminPort`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomFieldDefinition {
    pub id: String,
    pub name: String,
    pub field_type: String,
    #[serde(default)]
    pub instances_count: i32,
}

/// Single value inside a [`BundleDefinition`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleValueDefinition {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_resolved: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordinal: Option<i32>,
}

/// Value bundle definition returned by [`crate::ports::SchemaAdminPort`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleDefinition {
    pub id: String,
    pub name: String,
    pub bundle_type: String,
    #[serde(default)]
    pub values: Vec<BundleValueDefinition>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admin_type_parsers_accept_cli_variants() {
        assert_eq!(
            CustomFieldType::parse("enum"),
            Some(CustomFieldType::SingleEnum)
        );
        assert_eq!(
            CustomFieldType::parse("multi-enum"),
            Some(CustomFieldType::MultiEnum)
        );
        assert_eq!(
            CustomFieldType::parse("int"),
            Some(CustomFieldType::Integer)
        );
        assert_eq!(CustomFieldType::parse("bogus"), None);

        assert_eq!(BundleType::parse("state"), Some(BundleType::State));
        assert_eq!(
            BundleType::parse("owned-field"),
            Some(BundleType::OwnedField)
        );
        assert_eq!(BundleType::parse("bogus"), None);

        assert_eq!(
            "int".parse::<CustomFieldType>().unwrap(),
            CustomFieldType::Integer
        );
        assert!("bogus".parse::<CustomFieldType>().is_err());
        assert_eq!(
            "owned-field".parse::<BundleType>().unwrap(),
            BundleType::OwnedField
        );
        assert!("bogus".parse::<BundleType>().is_err());
    }
}
