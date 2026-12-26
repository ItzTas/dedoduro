use crate::ids::{RecordId, TokenId};
use sea_orm::{DeriveActiveEnum, EnumIter};
use serde::de::{Deserializer, Error as _};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;
use std::str::FromStr;
use time::OffsetDateTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, EnumIter, DeriveActiveEnum)]
#[serde(rename_all = "lowercase")]
#[sea_orm(rs_type = "String", db_type = "Enum", enum_name = "status_category")]
pub enum Category {
    #[sea_orm(string_value = "open")]
    Open,
    #[sea_orm(string_value = "active")]
    Active,
    #[sea_orm(string_value = "done")]
    Done,
    #[sea_orm(string_value = "dropped")]
    Dropped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Author {
    pub token: TokenId,
    pub label: String,
    pub session: Option<String>,
    pub agent: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("tag must look like key:value with a non-empty key")]
pub struct TagError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Tag {
    pub key: String,
    pub value: String,
}

impl FromStr for Tag {
    type Err = TagError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (key, value) = text.split_once(':').ok_or(TagError)?;
        if key.is_empty() {
            return Err(TagError);
        }
        Ok(Self {
            key: key.to_string(),
            value: value.to_string(),
        })
    }
}

impl TryFrom<String> for Tag {
    type Error = TagError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<Tag> for String {
    fn from(tag: Tag) -> Self {
        format!("{}:{}", tag.key, tag.value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reference {
    pub kind: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra: Option<Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ProjectArg {
    #[default]
    FromContext,
    None,
    Named(String),
    Id(RecordId),
}

impl Serialize for ProjectArg {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::FromContext => serializer.serialize_none(),
            Self::None => serializer.serialize_str("none"),
            Self::Named(name) => serializer.serialize_str(name),
            Self::Id(id) => serializer.collect_str(id),
        }
    }
}

impl<'de> Deserialize<'de> for ProjectArg {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let Some(text) = Option::<String>::deserialize(deserializer)? else {
            return Ok(Self::FromContext);
        };
        if text.is_empty() {
            return Err(D::Error::custom("project must not be empty"));
        }
        if text == "none" {
            return Ok(Self::None);
        }
        Ok(text.parse().map_or(Self::Named(text), Self::Id))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallContext {
    pub author: Author,
    pub cwd: Option<String>,
    pub git_remote: Option<String>,
    pub project: ProjectArg,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewLink {
    pub kind: String,
    pub to: RecordId,
}

fn empty_object() -> Value {
    Value::Object(serde_json::Map::new())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewRecord {
    pub kind: String,
    #[serde(default)]
    pub project: ProjectArg,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default, rename = "type")]
    pub r#type: Option<String>,
    #[serde(default)]
    pub body: String,
    #[serde(default = "empty_object")]
    pub data: Value,
    #[serde(default)]
    pub tags: Vec<Tag>,
    #[serde(default)]
    pub refs: Vec<Reference>,
    #[serde(default)]
    pub links: Vec<NewLink>,
    #[serde(default)]
    pub distinct: bool,
}

pub fn present<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VersionPatch {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub path: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub name: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub title: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(
        default,
        rename = "type",
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub r#type: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorMatch {
    pub id: RecordId,
    pub project: Option<String>,
    pub title: Option<String>,
    pub status: Option<String>,
    pub working_solutions: Vec<String>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub solved_at: Option<OffsetDateTime>,
}

pub const MAX_SYNC_CHANGES: usize = 100;
pub const MAX_SYNC_FILE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum FileChange {
    Present {
        path: String,
        name: String,
        body: String,
        #[serde(default)]
        keep_existing: bool,
    },
    Deleted {
        path: String,
        name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SyncBatch {
    pub changes: Vec<FileChange>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyncOutcome {
    pub path: String,
    pub name: String,
    pub record: Option<RecordId>,
    #[serde(flatten)]
    pub result: SyncResult,
    pub redacted: Vec<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum SyncResult {
    Added,
    Updated,
    Unchanged,
    Moved {
        from_path: String,
        from_name: String,
    },
    Obsolete,
    Frozen,
    Missing,
    Kept,
    Refused {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyncedDocument {
    pub path: String,
    pub name: String,
    pub record: RecordId,
    pub body: String,
    pub redacted: bool,
    pub obsolete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyncedDocuments {
    pub documents: Vec<SyncedDocument>,
    pub obsolete: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PathError {
    #[error("path has an empty segment")]
    EmptySegment,
    #[error("path has a . or .. segment")]
    RelativeSegment,
    #[error("the project root cannot be moved")]
    Root,
}

pub fn normalize_path(path: &str) -> Result<Option<String>, PathError> {
    let trimmed = path.strip_prefix('/').unwrap_or(path);
    if trimmed.is_empty() {
        return Ok(None);
    }
    let trimmed = trimmed.strip_suffix('/').unwrap_or(trimmed);
    for segment in trimmed.split('/') {
        if segment.is_empty() {
            return Err(PathError::EmptySegment);
        }
        if segment == "." || segment == ".." {
            return Err(PathError::RelativeSegment);
        }
    }
    Ok(Some(format!("{trimmed}/")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[derive(Deserialize)]
    struct Holder {
        #[serde(default)]
        project: ProjectArg,
    }

    fn parse(value: Value) -> ProjectArg {
        serde_json::from_value::<Holder>(value).unwrap().project
    }

    #[test]
    fn project_arg_parses_none_uuid_and_name() {
        let id = RecordId::new();

        assert_eq!(parse(json!({})), ProjectArg::FromContext);
        assert_eq!(parse(json!({"project": "none"})), ProjectArg::None);
        assert_eq!(
            parse(json!({"project": id.to_string()})),
            ProjectArg::Id(id)
        );
        assert_eq!(
            parse(json!({"project": "dedoduro"})),
            ProjectArg::Named("dedoduro".to_string())
        );
    }

    #[test]
    fn version_patch_tells_absent_from_cleared() {
        let patch: VersionPatch = serde_json::from_value(json!({
            "title": null,
            "type": "plan",
            "body": "text"
        }))
        .unwrap();

        assert_eq!(
            patch,
            VersionPatch {
                title: Some(None),
                r#type: Some(Some("plan".to_string())),
                body: Some("text".to_string()),
                ..VersionPatch::default()
            }
        );
        assert_eq!(
            serde_json::to_value(&patch).unwrap(),
            json!({"title": null, "type": "plan", "body": "text"})
        );
    }

    #[test]
    fn normalize_path_rejects_dotdot() {
        assert_eq!(normalize_path("a/../b"), Err(PathError::RelativeSegment));
        assert_eq!(normalize_path("./a"), Err(PathError::RelativeSegment));
        assert_eq!(normalize_path("a//b"), Err(PathError::EmptySegment));
    }

    #[test]
    fn normalize_path_adds_trailing_slash() {
        assert_eq!(normalize_path("plans"), Ok(Some("plans/".to_string())));
        assert_eq!(
            normalize_path("/plans/x/"),
            Ok(Some("plans/x/".to_string()))
        );
        assert_eq!(normalize_path(""), Ok(None));
        assert_eq!(normalize_path("/"), Ok(None));
    }

    #[test]
    fn tag_requires_colon() {
        assert_eq!(
            "milestone:v1".parse::<Tag>(),
            Ok(Tag {
                key: "milestone".to_string(),
                value: "v1".to_string()
            })
        );
        assert_eq!("milestone".parse::<Tag>(), Err(TagError));
        assert_eq!(":v1".parse::<Tag>(), Err(TagError));
    }
}
