//! Private YouTrack REST API wire models.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

// ============================================================================
// Issues, Custom Fields, Tags, Links, Comments, Attachments
// ============================================================================

// Count nested references without retaining an entire list of issue IDs.
fn collection_len<'de, D: Deserializer<'de>>(d: D) -> Result<Option<usize>, D::Error> {
    Ok(Option::<Vec<serde::de::IgnoredAny>>::deserialize(d)?.map(|items| items.len()))
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtIssue {
    pub id: String,
    pub id_readable: String,
    pub summary: String,
    #[serde(default)]
    pub description: Option<String>,
    pub project: YtProjectRef,
    #[serde(default)]
    pub custom_fields: Vec<YtCustomField>,
    #[serde(default)]
    pub tags: Vec<YtTag>,
    #[serde(with = "chrono::serde::ts_milliseconds")]
    pub created: DateTime<Utc>,
    #[serde(with = "chrono::serde::ts_milliseconds")]
    pub updated: DateTime<Utc>,
    #[serde(default, with = "chrono::serde::ts_milliseconds_option")]
    pub resolved: Option<DateTime<Utc>>,
    #[serde(default)]
    pub parent: Option<YtIssueParent>,
}

#[derive(Debug, Deserialize, Clone)]
pub(super) struct YtIssueParent {
    #[serde(default)]
    pub issues: Vec<YtParentIssue>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtParentIssue {
    #[serde(default)]
    pub id_readable: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
pub(super) struct YtTag {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Serialize, Clone)]
pub(super) struct YtTagIdentifier {
    #[serde(rename = "$type")]
    pub entity_type: &'static str,
    pub name: String,
}

impl YtTagIdentifier {
    pub fn from_name(name: String) -> Self {
        Self {
            entity_type: "IssueTag",
            name,
        }
    }
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtProjectRef {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub short_name: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum YtFieldKind {
    SingleEnum,
    MultiEnum,
    State,
    SingleUser,
    MultiUser,
    SingleOwned,
    MultiOwned,
    SingleVersion,
    MultiVersion,
    SingleBuild,
    MultiBuild,
    Text,
    Period,
    Date,
    Simple,
}

impl YtFieldKind {
    pub(super) fn from_type_id(id: &str) -> Option<Self> {
        match id.trim().to_ascii_lowercase().as_str() {
            "enum[1]" => Some(Self::SingleEnum),
            "enum[*]" => Some(Self::MultiEnum),
            "state[1]" => Some(Self::State),
            "user[1]" => Some(Self::SingleUser),
            "user[*]" => Some(Self::MultiUser),
            "ownedfield[1]" => Some(Self::SingleOwned),
            "ownedfield[*]" => Some(Self::MultiOwned),
            "version[1]" => Some(Self::SingleVersion),
            "version[*]" => Some(Self::MultiVersion),
            "build[1]" => Some(Self::SingleBuild),
            "build[*]" => Some(Self::MultiBuild),
            "text[1]" | "text" => Some(Self::Text),
            "period" => Some(Self::Period),
            "date" | "date and time" => Some(Self::Date),
            "integer" | "float" | "string" => Some(Self::Simple),
            _ => None,
        }
    }
}

/// Hand-written `$type` dispatch for YouTrack issue custom fields.
///
/// Known `$type`s propagate parse errors instead of silently degrading;
/// unknown `$type`s are preserved verbatim in `Unknown { name, value }`.
#[derive(Debug, Clone)]
pub(super) enum YtCustomField {
    SingleEnum {
        name: String,
        value: Option<YtEnumValue>,
    },
    MultiEnum {
        name: String,
        value: Vec<YtEnumValue>,
    },
    State {
        name: String,
        value: Option<YtStateValue>,
    },
    SingleUser {
        name: String,
        value: Option<YtUserValue>,
    },
    MultiUser {
        name: String,
        value: Vec<YtUserValue>,
    },
    SingleOwned {
        name: String,
        value: Option<YtEnumValue>,
    },
    MultiOwned {
        name: String,
        value: Vec<YtEnumValue>,
    },
    SingleVersion {
        name: String,
        value: Option<YtEnumValue>,
    },
    MultiVersion {
        name: String,
        value: Vec<YtEnumValue>,
    },
    SingleBuild {
        name: String,
        value: Option<YtEnumValue>,
    },
    MultiBuild {
        name: String,
        value: Vec<YtEnumValue>,
    },
    Text {
        name: String,
        value: Option<YtTextValue>,
    },
    Period {
        name: String,
        value: Option<YtPeriodValue>,
    },
    Simple {
        name: String,
        value: Option<Value>,
    },
    Date {
        name: String,
        value: Option<i64>,
    },
    Unknown {
        name: String,
        value: Value,
    },
}

impl YtCustomField {
    pub(super) fn name(&self) -> &str {
        match self {
            Self::SingleEnum { name, .. }
            | Self::MultiEnum { name, .. }
            | Self::State { name, .. }
            | Self::SingleUser { name, .. }
            | Self::MultiUser { name, .. }
            | Self::SingleOwned { name, .. }
            | Self::MultiOwned { name, .. }
            | Self::SingleVersion { name, .. }
            | Self::MultiVersion { name, .. }
            | Self::SingleBuild { name, .. }
            | Self::MultiBuild { name, .. }
            | Self::Text { name, .. }
            | Self::Period { name, .. }
            | Self::Simple { name, .. }
            | Self::Date { name, .. }
            | Self::Unknown { name, .. } => name,
        }
    }

    pub(super) fn field_kind(&self) -> Option<YtFieldKind> {
        Some(match self {
            Self::SingleEnum { .. } => YtFieldKind::SingleEnum,
            Self::MultiEnum { .. } => YtFieldKind::MultiEnum,
            Self::State { .. } => YtFieldKind::State,
            Self::SingleUser { .. } => YtFieldKind::SingleUser,
            Self::MultiUser { .. } => YtFieldKind::MultiUser,
            Self::SingleOwned { .. } => YtFieldKind::SingleOwned,
            Self::MultiOwned { .. } => YtFieldKind::MultiOwned,
            Self::SingleVersion { .. } => YtFieldKind::SingleVersion,
            Self::MultiVersion { .. } => YtFieldKind::MultiVersion,
            Self::SingleBuild { .. } => YtFieldKind::SingleBuild,
            Self::MultiBuild { .. } => YtFieldKind::MultiBuild,
            Self::Text { .. } => YtFieldKind::Text,
            Self::Period { .. } => YtFieldKind::Period,
            Self::Simple { .. } => YtFieldKind::Simple,
            Self::Date { .. } => YtFieldKind::Date,
            Self::Unknown { .. } => return None,
        })
    }
}

fn decode_val<T: serde::de::DeserializeOwned + Default, E: serde::de::Error>(
    raw: Value,
) -> Result<(String, T), E> {
    #[derive(Deserialize)]
    struct FieldData<V> {
        name: String,
        #[serde(default)]
        value: V,
    }

    let d: FieldData<T> = serde_json::from_value(raw).map_err(E::custom)?;
    Ok((d.name, d.value))
}

impl<'de> Deserialize<'de> for YtCustomField {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = Value::deserialize(d)?;
        let ty = raw.get("$type").and_then(Value::as_str);
        match ty {
            Some("SingleEnumIssueCustomField") => {
                let (name, value) = decode_val(raw)?;
                Ok(Self::SingleEnum { name, value })
            }
            Some("MultiEnumIssueCustomField") => {
                let (name, value) = decode_val(raw)?;
                Ok(Self::MultiEnum { name, value })
            }
            Some("StateIssueCustomField") => {
                let (name, value) = decode_val(raw)?;
                Ok(Self::State { name, value })
            }
            Some("SingleUserIssueCustomField") => {
                let (name, value) = decode_val(raw)?;
                Ok(Self::SingleUser { name, value })
            }
            Some("MultiUserIssueCustomField") => {
                let (name, value) = decode_val(raw)?;
                Ok(Self::MultiUser { name, value })
            }
            Some("SingleOwnedIssueCustomField") => {
                let (name, value) = decode_val(raw)?;
                Ok(Self::SingleOwned { name, value })
            }
            Some("MultiOwnedIssueCustomField") => {
                let (name, value) = decode_val(raw)?;
                Ok(Self::MultiOwned { name, value })
            }
            Some("SingleVersionIssueCustomField") => {
                let (name, value) = decode_val(raw)?;
                Ok(Self::SingleVersion { name, value })
            }
            Some("MultiVersionIssueCustomField") => {
                let (name, value) = decode_val(raw)?;
                Ok(Self::MultiVersion { name, value })
            }
            Some("SingleBuildIssueCustomField") => {
                let (name, value) = decode_val(raw)?;
                Ok(Self::SingleBuild { name, value })
            }
            Some("MultiBuildIssueCustomField") => {
                let (name, value) = decode_val(raw)?;
                Ok(Self::MultiBuild { name, value })
            }
            Some("TextIssueCustomField") => {
                let (name, value) = decode_val(raw)?;
                Ok(Self::Text { name, value })
            }
            Some("PeriodIssueCustomField") => {
                let (name, value) = decode_val(raw)?;
                Ok(Self::Period { name, value })
            }
            Some("SimpleIssueCustomField") => {
                let (name, value) = decode_val(raw)?;
                Ok(Self::Simple { name, value })
            }
            Some("DateIssueCustomField") => {
                let (name, value) = decode_val(raw)?;
                Ok(Self::Date { name, value })
            }
            _ => {
                let name = raw
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| ty.map(str::to_string))
                    .unwrap_or_else(|| "custom field".to_string());
                Ok(Self::Unknown { name, value: raw })
            }
        }
    }
}

#[derive(Debug, Deserialize, Clone)]
pub(super) struct YtEnumValue {
    pub name: String,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtStateValue {
    pub name: String,
    #[serde(default)]
    pub is_resolved: bool,
}

#[derive(Debug, Deserialize, Clone)]
pub(super) struct YtUserValue {
    pub login: String,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
pub(super) struct YtTextValue {
    pub text: String,
}

#[derive(Debug, Deserialize, Clone)]
pub(super) struct YtPeriodValue {
    #[serde(default)]
    pub presentation: Option<String>,
    #[serde(default)]
    pub minutes: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub(super) struct YtIssueCountResponse {
    pub count: i64,
}

#[derive(Debug, Serialize, Clone)]
#[serde(tag = "$type")]
pub(super) enum YtCustomFieldUpdate {
    #[serde(rename = "SingleEnumIssueCustomField")]
    SingleEnum {
        name: String,
        value: Option<YtNameInput>,
    },
    #[serde(rename = "MultiEnumIssueCustomField")]
    MultiEnum {
        name: String,
        value: Vec<YtNameInput>,
    },
    #[serde(rename = "StateIssueCustomField")]
    State {
        name: String,
        value: Option<YtNameInput>,
    },
    #[serde(rename = "SingleUserIssueCustomField")]
    SingleUser {
        name: String,
        value: Option<YtLoginInput>,
    },
    #[serde(rename = "MultiUserIssueCustomField")]
    MultiUser {
        name: String,
        value: Vec<YtLoginInput>,
    },
    #[serde(rename = "SingleOwnedIssueCustomField")]
    SingleOwned {
        name: String,
        value: Option<YtNameInput>,
    },
    #[serde(rename = "MultiOwnedIssueCustomField")]
    MultiOwned {
        name: String,
        value: Vec<YtNameInput>,
    },
    #[serde(rename = "SingleVersionIssueCustomField")]
    SingleVersion {
        name: String,
        value: Option<YtNameInput>,
    },
    #[serde(rename = "MultiVersionIssueCustomField")]
    MultiVersion {
        name: String,
        value: Vec<YtNameInput>,
    },
    #[serde(rename = "SingleBuildIssueCustomField")]
    SingleBuild {
        name: String,
        value: Option<YtNameInput>,
    },
    #[serde(rename = "MultiBuildIssueCustomField")]
    MultiBuild {
        name: String,
        value: Vec<YtNameInput>,
    },
    #[serde(rename = "TextIssueCustomField")]
    Text {
        name: String,
        value: Option<YtTextInput>,
    },
    #[serde(rename = "PeriodIssueCustomField")]
    Period {
        name: String,
        value: Option<YtPeriodInput>,
    },
    #[serde(rename = "DateIssueCustomField")]
    Date { name: String, value: Option<i64> },
    #[serde(rename = "SimpleIssueCustomField")]
    Simple { name: String, value: Option<Value> },
}

impl YtCustomFieldUpdate {
    pub(super) fn clear(name: &str, kind: Option<YtFieldKind>) -> Self {
        let name = name.to_string();
        match kind.unwrap_or(YtFieldKind::SingleEnum) {
            YtFieldKind::SingleEnum => Self::SingleEnum { name, value: None },
            YtFieldKind::MultiEnum => Self::MultiEnum {
                name,
                value: Vec::new(),
            },
            YtFieldKind::State => Self::State { name, value: None },
            YtFieldKind::SingleUser => Self::SingleUser { name, value: None },
            YtFieldKind::MultiUser => Self::MultiUser {
                name,
                value: Vec::new(),
            },
            YtFieldKind::SingleOwned => Self::SingleOwned { name, value: None },
            YtFieldKind::MultiOwned => Self::MultiOwned {
                name,
                value: Vec::new(),
            },
            YtFieldKind::SingleVersion => Self::SingleVersion { name, value: None },
            YtFieldKind::MultiVersion => Self::MultiVersion {
                name,
                value: Vec::new(),
            },
            YtFieldKind::SingleBuild => Self::SingleBuild { name, value: None },
            YtFieldKind::MultiBuild => Self::MultiBuild {
                name,
                value: Vec::new(),
            },
            YtFieldKind::Text => Self::Text { name, value: None },
            YtFieldKind::Period => Self::Period { name, value: None },
            YtFieldKind::Date => Self::Date { name, value: None },
            YtFieldKind::Simple => Self::Simple { name, value: None },
        }
    }
}

#[derive(Debug, Serialize, Clone)]
pub(super) struct YtNameInput {
    pub name: String,
}

#[derive(Debug, Serialize, Clone)]
pub(super) struct YtLoginInput {
    pub login: String,
}

#[derive(Debug, Serialize, Clone)]
pub(super) struct YtTextInput {
    pub text: String,
}

#[derive(Debug, Serialize, Clone)]
pub(super) struct YtPeriodInput {
    pub presentation: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtCreateIssue {
    pub project: YtIdRef,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub custom_fields: Vec<YtCustomFieldUpdate>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<YtTagIdentifier>,
}

#[derive(Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtUpdateIssue {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<Option<String>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub custom_fields: Vec<YtCustomFieldUpdate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<YtTagIdentifier>>,
}

#[derive(Debug, Serialize, Clone)]
pub(super) struct YtIdRef {
    pub id: String,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtIssueLinkType {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub source_to_target: Option<String>,
    #[serde(default)]
    pub target_to_source: Option<String>,
    #[serde(default)]
    pub directed: bool,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtIssueLink {
    pub id: String,
    #[serde(default)]
    pub direction: Option<String>,
    pub link_type: YtIssueLinkType,
    #[serde(default)]
    pub issues: Vec<YtLinkedIssue>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtLinkedIssue {
    pub id: String,
    #[serde(default)]
    pub id_readable: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtComment {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub author: Option<YtCommentAuthor>,
    #[serde(default, with = "chrono::serde::ts_milliseconds_option")]
    pub created: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize, Clone)]
pub(super) struct YtCommentAuthor {
    pub login: String,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtAttachment {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub size: i64,
    #[serde(default)]
    pub mime_type: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default, with = "chrono::serde::ts_milliseconds_option")]
    pub created: Option<DateTime<Utc>>,
    #[serde(default)]
    pub author: Option<YtCommentAuthor>,
    #[serde(default)]
    pub comment: Option<YtIdOnly>,
}

#[derive(Debug, Deserialize, Clone)]
pub(super) struct YtIdOnly {
    pub id: String,
}

// ============================================================================
// Projects, Users, Tags, Schema
// ============================================================================

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtProject {
    pub id: String,
    pub name: String,
    pub short_name: String,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtUser {
    pub id: String,
    pub login: String,
    #[serde(default, rename = "fullName")]
    pub full_name: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtIssueTag {
    #[serde(default, rename = "issues", deserialize_with = "collection_len")]
    pub issues_count: Option<usize>,
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub color: Option<YtTagColor>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtTagColor {
    #[serde(default)]
    pub background: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtUpsertTagRequest {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<YtTagColorRequest>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtTagColorRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtCreateProject {
    pub name: String,
    pub short_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leader: Option<YtIdRef>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtProjectCustomFieldExt {
    #[serde(default, rename = "defaultValues", deserialize_with = "collection_len")]
    pub default_count: Option<usize>,
    pub id: String,
    pub field: YtCustomFieldInfo,
    #[serde(default)]
    pub can_be_empty: bool,
    #[serde(default)]
    pub bundle: Option<YtBundle>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtCustomFieldInfo {
    pub name: String,
    #[serde(default)]
    pub field_type: Option<YtFieldType>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtFieldType {
    pub id: String,
    #[serde(default)]
    pub presentation: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtBundle {
    #[serde(default)]
    pub values: Vec<YtBundleValue>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtBundleValue {
    pub name: String,
    #[serde(default)]
    pub is_resolved: Option<bool>,
    #[serde(default)]
    pub ordinal: Option<i32>,
}

// ============================================================================
// Activities (History)
// ============================================================================

#[derive(Debug, Clone, Deserialize)]
pub(super) struct YtActivity {
    #[serde(default)]
    pub timestamp: Option<i64>,
    #[serde(default)]
    pub author: Option<YtCommentAuthor>,
    #[serde(default)]
    pub field: Option<YtActivityField>,
    #[serde(default, deserialize_with = "one_or_many")]
    pub added: Vec<YtActivityValue>,
    #[serde(default, deserialize_with = "one_or_many")]
    pub removed: Vec<YtActivityValue>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct YtActivityField {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub presentation: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct YtActivityValue {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub login: Option<String>,
    #[serde(default)]
    pub presentation: Option<String>,
}

fn one_or_many<'de, D>(deserializer: D) -> Result<Vec<YtActivityValue>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        Many(Vec<YtActivityValue>),
        One(YtActivityValue),
    }

    match Option::<OneOrMany>::deserialize(deserializer)? {
        None => Ok(Vec::new()),
        Some(OneOrMany::Many(v)) => Ok(v),
        Some(OneOrMany::One(v)) => Ok(vec![v]),
    }
}

// ============================================================================
// Knowledge Base Articles
// ============================================================================

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtArticle {
    pub id: String,
    #[serde(default)]
    pub id_readable: Option<String>,
    pub summary: String,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub project: Option<YtProjectRef>,
    #[serde(default)]
    pub parent_article: Option<YtArticleRef>,
    #[serde(default)]
    pub has_children: Option<bool>,
    #[serde(default)]
    pub tags: Vec<YtTag>,
    #[serde(default, with = "chrono::serde::ts_milliseconds_option")]
    pub created: Option<DateTime<Utc>>,
    #[serde(default, with = "chrono::serde::ts_milliseconds_option")]
    pub updated: Option<DateTime<Utc>>,
    #[serde(default)]
    pub reporter: Option<YtCommentAuthor>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtArticleRef {
    pub id: String,
    #[serde(default)]
    pub id_readable: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
}

#[derive(Debug, Serialize, Clone)]
#[serde(untagged)]
pub(super) enum YtArticleIdRef {
    Id {
        id: String,
    },
    #[serde(rename_all = "camelCase")]
    IdReadable {
        id_readable: String,
    },
}

impl YtArticleIdRef {
    pub(super) fn new(key_or_id: String, is_internal_id: bool) -> Self {
        if is_internal_id {
            Self::Id { id: key_or_id }
        } else {
            Self::IdReadable {
                id_readable: key_or_id,
            }
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtCreateArticle {
    pub project: YtIdRef,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_article: Option<YtArticleIdRef>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<YtTagIdentifier>,
}

#[derive(Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtUpdateArticle {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<YtTagIdentifier>>,
}

// ============================================================================
// Admin DDL Models
// ============================================================================

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtCreateCustomFieldRequest {
    pub name: String,
    pub field_type: YtIdRef,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtCreateBundleRequest {
    pub name: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<YtCreateBundleValueRequest>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtCreateBundleValueRequest {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_resolved: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ordinal: Option<i32>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtAttachFieldRequest {
    #[serde(rename = "$type")]
    pub type_name: String,
    pub field: YtIdRef,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bundle: Option<YtBundleRef>,
    pub can_be_empty: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub empty_field_text: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtBundleRef {
    #[serde(rename = "$type")]
    pub type_name: String,
    pub id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtCustomFieldResponse {
    pub id: String,
    pub name: String,
    pub field_type: YtFieldType,
    #[serde(default)]
    pub instances: Vec<YtIdOnly>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtBundleResponse {
    pub id: String,
    pub name: String,
    #[serde(rename = "$type")]
    pub bundle_type: String,
    #[serde(default)]
    pub values: Vec<YtBundleValueResponse>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtBundleValueResponse {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub is_resolved: Option<bool>,
    #[serde(default)]
    pub ordinal: Option<i32>,
}
