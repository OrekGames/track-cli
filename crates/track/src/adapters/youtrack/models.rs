//! Private YouTrack REST API wire models.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

// ============================================================================
// Issues, Custom Fields, Tags, Links, Comments, Attachments
// ============================================================================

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
    State {
        name: String,
        value: Option<YtStateValue>,
    },
    SingleUser {
        name: String,
        value: Option<YtUserValue>,
    },
    Text {
        name: String,
        value: Option<YtTextValue>,
    },
    MultiEnum {
        name: String,
        value: Vec<YtEnumValue>,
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

#[derive(Deserialize)]
struct SingleEnumData {
    name: String,
    #[serde(default)]
    value: Option<YtEnumValue>,
}

#[derive(Deserialize)]
struct StateData {
    name: String,
    #[serde(default)]
    value: Option<YtStateValue>,
}

#[derive(Deserialize)]
struct UserData {
    name: String,
    #[serde(default)]
    value: Option<YtUserValue>,
}

#[derive(Deserialize)]
struct TextData {
    name: String,
    #[serde(default)]
    value: Option<YtTextValue>,
}

#[derive(Deserialize)]
struct MultiEnumData {
    name: String,
    #[serde(default)]
    value: Vec<YtEnumValue>,
}

#[derive(Deserialize)]
struct PeriodData {
    name: String,
    #[serde(default)]
    value: Option<YtPeriodValue>,
}

#[derive(Deserialize)]
struct SimpleData {
    name: String,
    #[serde(default)]
    value: Option<Value>,
}

#[derive(Deserialize)]
struct DateData {
    name: String,
    #[serde(default)]
    value: Option<i64>,
}

impl<'de> Deserialize<'de> for YtCustomField {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;

        let raw = Value::deserialize(d)?;
        let ty = raw.get("$type").and_then(Value::as_str);
        match ty {
            Some("SingleEnumIssueCustomField") => {
                let d: SingleEnumData = serde_json::from_value(raw).map_err(D::Error::custom)?;
                Ok(Self::SingleEnum {
                    name: d.name,
                    value: d.value,
                })
            }
            Some("StateIssueCustomField") => {
                let d: StateData = serde_json::from_value(raw).map_err(D::Error::custom)?;
                Ok(Self::State {
                    name: d.name,
                    value: d.value,
                })
            }
            Some("SingleUserIssueCustomField") => {
                let d: UserData = serde_json::from_value(raw).map_err(D::Error::custom)?;
                Ok(Self::SingleUser {
                    name: d.name,
                    value: d.value,
                })
            }
            Some("TextIssueCustomField") => {
                let d: TextData = serde_json::from_value(raw).map_err(D::Error::custom)?;
                Ok(Self::Text {
                    name: d.name,
                    value: d.value,
                })
            }
            Some("MultiEnumIssueCustomField") => {
                let d: MultiEnumData = serde_json::from_value(raw).map_err(D::Error::custom)?;
                Ok(Self::MultiEnum {
                    name: d.name,
                    value: d.value,
                })
            }
            Some("PeriodIssueCustomField") => {
                let d: PeriodData = serde_json::from_value(raw).map_err(D::Error::custom)?;
                Ok(Self::Period {
                    name: d.name,
                    value: d.value,
                })
            }
            Some("SimpleIssueCustomField") => {
                let d: SimpleData = serde_json::from_value(raw).map_err(D::Error::custom)?;
                Ok(Self::Simple {
                    name: d.name,
                    value: d.value,
                })
            }
            Some("DateIssueCustomField") => {
                let d: DateData = serde_json::from_value(raw).map_err(D::Error::custom)?;
                Ok(Self::Date {
                    name: d.name,
                    value: d.value,
                })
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
    #[serde(rename = "SingleUserIssueCustomField")]
    SingleUser {
        name: String,
        value: Option<YtLoginInput>,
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

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct YtCreateArticle {
    pub project: YtIdRef,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_article: Option<YtIdRef>,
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
    pub instances: i32,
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
