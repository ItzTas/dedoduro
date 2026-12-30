use dedoduro_core::error::CoreError;
use dedoduro_core::files::UploadRequest;
use dedoduro_core::ids::{RecordId, UploadId, VersionId};
use dedoduro_core::model::{Category, NewLink, NewRecord, ProjectArg, Reference, Tag, present};
use rmcp::model::JsonObject;
use rmcp::schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use std::sync::Arc;
use time::OffsetDateTime;

#[derive(Debug, Default, Deserialize)]
pub struct Hook {
    pub session: Option<String>,
    pub agent: Option<String>,
    pub cwd: Option<String>,
    pub git_remote: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct RefParam {
    kind: String,
    value: String,
    extra: Option<Value>,
}

impl From<RefParam> for Reference {
    fn from(param: RefParam) -> Self {
        Self {
            kind: param.kind,
            value: param.value,
            extra: param.extra,
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct LinkParam {
    kind: String,
    #[schemars(with = "String")]
    to: RecordId,
}

fn references(params: Vec<RefParam>) -> Vec<Reference> {
    params.into_iter().map(Reference::from).collect()
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct AddParams {
    pub kind: String,
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub project: ProjectArg,
    pub path: Option<String>,
    pub name: Option<String>,
    pub title: Option<String>,
    pub status: Option<String>,
    #[serde(rename = "type")]
    pub type_name: Option<String>,
    pub body: Option<String>,
    pub data: Option<Value>,
    #[serde(default)]
    #[schemars(with = "Vec<String>")]
    pub tags: Vec<Tag>,
    #[serde(default)]
    pub refs: Vec<RefParam>,
    #[serde(default)]
    pub links: Vec<LinkParam>,
    #[serde(default)]
    pub distinct: bool,
    #[schemars(with = "Option<String>")]
    pub junit: Option<UploadId>,
    #[schemars(skip)]
    pub junit_xml: Option<String>,
    #[serde(flatten)]
    #[schemars(skip)]
    pub hook: Hook,
}

impl AddParams {
    pub fn record(self) -> NewRecord {
        NewRecord {
            kind: self.kind,
            project: self.project,
            path: self.path,
            name: self.name,
            title: self.title,
            status: self.status,
            r#type: self.type_name,
            body: self.body.unwrap_or_default(),
            data: self
                .data
                .unwrap_or_else(|| Value::Object(serde_json::Map::new())),
            tags: self.tags,
            refs: references(self.refs),
            links: self
                .links
                .into_iter()
                .map(|link| NewLink {
                    kind: link.kind,
                    to: link.to,
                })
                .collect(),
            distinct: self.distinct,
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct EditParams {
    pub id: String,
    #[schemars(with = "String")]
    pub base_version: VersionId,
    #[serde(default, deserialize_with = "present")]
    #[schemars(with = "Option<String>")]
    pub path: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    #[schemars(with = "Option<String>")]
    pub name: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    #[schemars(with = "Option<String>")]
    pub title: Option<Option<String>>,
    pub status: Option<String>,
    #[serde(default, rename = "type", deserialize_with = "present")]
    #[schemars(with = "Option<String>")]
    pub type_name: Option<Option<String>>,
    pub body: Option<String>,
    pub data: Option<Value>,
    #[serde(flatten)]
    #[schemars(skip)]
    pub hook: Hook,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct GetParams {
    pub id: String,
    #[schemars(with = "Option<String>")]
    pub version: Option<VersionId>,
    #[serde(flatten)]
    #[schemars(skip)]
    pub hook: Hook,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct IdParams {
    pub id: String,
    #[serde(flatten)]
    #[schemars(skip)]
    pub hook: Hook,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(rename_all = "lowercase")]
pub enum View {
    Report,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct ListParams {
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub project: ProjectArg,
    pub kind: Option<String>,
    pub path: Option<String>,
    #[schemars(with = "Option<String>")]
    pub status: Option<Category>,
    #[serde(default)]
    #[schemars(with = "Vec<String>")]
    pub tags: Vec<Tag>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    #[schemars(with = "Option<String>")]
    pub since: Option<OffsetDateTime>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    #[schemars(with = "Option<String>")]
    pub until: Option<OffsetDateTime>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
    pub view: Option<View>,
    #[serde(flatten)]
    #[schemars(skip)]
    pub hook: Hook,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct SearchParams {
    pub query: String,
    #[schemars(with = "Option<String>")]
    pub project: Option<ProjectArg>,
    pub kind: Option<String>,
    #[schemars(with = "Option<String>")]
    pub status: Option<Category>,
    #[serde(default)]
    #[schemars(with = "Vec<String>")]
    pub tags: Vec<Tag>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    #[schemars(with = "Option<String>")]
    pub since: Option<OffsetDateTime>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    #[schemars(with = "Option<String>")]
    pub until: Option<OffsetDateTime>,
    #[serde(default)]
    pub history: bool,
    pub limit: Option<u32>,
    #[serde(flatten)]
    #[schemars(skip)]
    pub hook: Hook,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct LinkParams {
    #[schemars(with = "String")]
    pub from: RecordId,
    #[schemars(with = "String")]
    pub to: RecordId,
    pub kind: String,
    #[serde(default)]
    pub remove: bool,
    #[serde(flatten)]
    #[schemars(skip)]
    pub hook: Hook,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct SetParams {
    pub id: String,
    pub pinned: Option<bool>,
    pub frozen: Option<bool>,
    #[serde(default)]
    #[schemars(with = "Vec<String>")]
    pub add_tags: Vec<Tag>,
    #[serde(default)]
    #[schemars(with = "Vec<String>")]
    pub remove_tags: Vec<Tag>,
    #[serde(default)]
    pub add_refs: Vec<RefParam>,
    #[serde(default)]
    pub remove_refs: Vec<RefParam>,
    #[schemars(with = "Option<String>")]
    pub project: Option<ProjectArg>,
    #[serde(flatten)]
    #[schemars(skip)]
    pub hook: Hook,
}

impl SetParams {
    pub fn tag_change(&mut self) -> Option<(Vec<Tag>, Vec<Tag>)> {
        if self.add_tags.is_empty() && self.remove_tags.is_empty() {
            return None;
        }
        Some((
            std::mem::take(&mut self.add_tags),
            std::mem::take(&mut self.remove_tags),
        ))
    }

    pub fn ref_change(&mut self) -> Option<(Vec<Reference>, Vec<Reference>)> {
        if self.add_refs.is_empty() && self.remove_refs.is_empty() {
            return None;
        }
        Some((
            references(std::mem::take(&mut self.add_refs)),
            references(std::mem::take(&mut self.remove_refs)),
        ))
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct MoveParams {
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub project: ProjectArg,
    pub from: String,
    pub to: String,
    #[serde(flatten)]
    #[schemars(skip)]
    pub hook: Hook,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct KindsParams {
    pub name: Option<String>,
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub project: ProjectArg,
    #[serde(flatten)]
    #[schemars(skip)]
    pub hook: Hook,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(rename_all = "snake_case")]
pub enum What {
    Kind,
    Status,
    LinkKind,
    TypeRule,
    SecretException,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct DefineParams {
    pub what: What,
    pub name: Option<String>,
    pub summary: Option<String>,
    pub schema: Option<Value>,
    pub kind: Option<String>,
    #[schemars(with = "Option<String>")]
    pub project: Option<ProjectArg>,
    #[schemars(with = "Option<String>")]
    pub category: Option<Category>,
    pub from_kinds: Option<Vec<String>>,
    pub to_kinds: Option<Vec<String>>,
    pub pattern: Option<String>,
    #[serde(rename = "type")]
    pub type_name: Option<String>,
    pub rule: Option<String>,
    pub value: Option<String>,
    #[serde(flatten)]
    #[schemars(skip)]
    pub hook: Hook,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct RequestUploadParams {
    #[schemars(with = "Option<String>")]
    pub record: Option<RecordId>,
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub project: ProjectArg,
    pub path: Option<String>,
    pub name: Option<String>,
    pub mime: Option<String>,
    #[schemars(with = "Option<String>")]
    pub attach_to: Option<RecordId>,
    #[serde(flatten)]
    #[schemars(skip)]
    pub hook: Hook,
}

impl RequestUploadParams {
    pub fn request(self) -> Result<UploadRequest, CoreError> {
        if let Some(record) = self.record {
            let mixed = self.name.is_some()
                || self.path.is_some()
                || self.attach_to.is_some()
                || self.project != ProjectArg::FromContext;
            if mixed {
                return Err(CoreError::InvalidArgument(
                    "record asks for a new version; leave out name, path, project and attach_to"
                        .to_string(),
                ));
            }
            return Ok(UploadRequest::Version {
                record,
                mime: self.mime,
            });
        }
        let name = self.name.ok_or_else(|| {
            CoreError::InvalidArgument("a new file needs name, or pass record".to_string())
        })?;
        let mime = self.mime.ok_or_else(|| {
            CoreError::InvalidArgument("a new file needs mime, or pass record".to_string())
        })?;
        Ok(UploadRequest::New {
            project: self.project,
            path: self.path,
            name,
            mime,
            attach_to: self.attach_to,
        })
    }
}

pub fn compact(name: &str, schema: &JsonObject) -> Arc<JsonObject> {
    let nullable: &[&str] = match name {
        "edit" => &["path", "name", "title", "type"],
        _ => &[],
    };
    let mut schema = schema.clone();
    schema.remove("$schema");
    let Some(Value::Object(properties)) = schema.get_mut("properties") else {
        return Arc::new(schema);
    };
    for (field, property) in properties.iter_mut() {
        let Value::Object(property) = property else {
            continue;
        };
        property.remove("default");
        if nullable.contains(&field.as_str()) {
            continue;
        }
        let single = match property.get("type") {
            Some(Value::Array(types)) if types.len() == 2 && types[1] == "null" => types[0].clone(),
            _ => continue,
        };
        property.insert("type".to_string(), single);
    }
    Arc::new(schema)
}
