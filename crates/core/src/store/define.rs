use super::{CallContext, CoreError, Definition, Store, Writer, ensure_project, sql, write};
use crate::entity::{kinds, link_kinds, secret_exceptions, type_rules};
use crate::ids::RecordId;
use crate::model::Category;
use crate::redact::{Redactor, exception_hash};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ConnectionTrait, EntityTrait};
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Defined {
    pub kinds_changed: bool,
    pub redacted: Vec<&'static str>,
}

impl Store {
    pub async fn define(&self, ctx: &CallContext, def: Definition) -> Result<Defined, CoreError> {
        let mut writer = self.writer(ctx).await?;
        let changed = match def {
            Definition::Kind {
                name,
                summary,
                schema,
            } => kind(&mut writer, name, summary, schema).await?,
            Definition::Status {
                kind,
                project,
                name,
                category,
            } => {
                status(&writer, &kind, project, &name, category).await?;
                false
            }
            Definition::LinkKind {
                name,
                from_kinds,
                to_kinds,
            } => {
                link_kind(&writer, name, from_kinds, to_kinds).await?;
                false
            }
            Definition::TypeRule {
                project,
                pattern,
                r#type,
            } => {
                type_rule(&mut writer, project, pattern, r#type).await?;
                false
            }
            Definition::SecretException { rule, value } => {
                secret_exception(&writer, &rule, &value).await?;
                false
            }
        };
        let redacted = writer.commit().await?;
        Ok(Defined {
            kinds_changed: changed,
            redacted,
        })
    }
}

fn refuse_secret(writer: &Writer, what: &str, name: &str) -> Result<(), CoreError> {
    let hits = writer.redactor.redact(name).hits;
    if hits.is_empty() {
        return Ok(());
    }
    Err(CoreError::InvalidArgument(format!(
        "the {what} name looks like a secret ({}); pick another name",
        hits.join(", ")
    )))
}

fn check_name(what: &str, name: &str) -> Result<(), CoreError> {
    let mut chars = name.chars();
    let starts_with_letter = chars.next().is_some_and(|first| first.is_ascii_lowercase());
    if starts_with_letter
        && chars.all(|char| char.is_ascii_lowercase() || char.is_ascii_digit() || char == '_')
    {
        return Ok(());
    }
    Err(CoreError::InvalidArgument(format!(
        "{what} {name:?} must be lowercase letters, digits and _, starting with a letter"
    )))
}

async fn kind(
    writer: &mut Writer,
    name: String,
    summary: String,
    schema: Value,
) -> Result<bool, CoreError> {
    refuse_secret(writer, "kind", &name)?;
    check_name("kind", &name)?;
    let summary = writer.text(&summary);
    let schema = writer.value(schema);
    jsonschema::validator_for(&schema)
        .map_err(|error| CoreError::InvalidArgument(format!("schema of {name}: {error}")))?;
    let existing = kinds::Entity::find_by_id(name.as_str())
        .one(&writer.txn)
        .await?;
    let Some(existing) = existing else {
        kinds::ActiveModel {
            name: Set(name),
            builtin: Set(false),
            summary: Set(summary),
            schema: Set(Some(schema)),
            created_at: Set(writer.now),
        }
        .insert(&writer.txn)
        .await?;
        return Ok(true);
    };
    if existing.builtin {
        return Err(CoreError::InvalidArgument(format!(
            "kind {name} is built in"
        )));
    }
    if existing.summary == summary && existing.schema.as_ref() == Some(&schema) {
        return Ok(false);
    }
    let mut changed: kinds::ActiveModel = existing.into();
    changed.summary = Set(summary);
    changed.schema = Set(Some(schema));
    changed.update(&writer.txn).await?;
    Ok(true)
}

async fn status(
    writer: &Writer,
    kind: &str,
    project: Option<RecordId>,
    name: &str,
    category: Category,
) -> Result<(), CoreError> {
    refuse_secret(writer, "status", name)?;
    write::load_kind(&writer.txn, kind).await?;
    if let Some(project) = project {
        ensure_project(&writer.txn, project).await?;
    }
    if name.trim().is_empty() || name.contains(char::is_whitespace) {
        return Err(CoreError::InvalidArgument(format!(
            "status {name:?} must be one word"
        )));
    }
    writer
        .txn
        .execute_raw(sql(
            "INSERT INTO statuses (kind, project, name, category, position)
             SELECT $1, $2, $3, $4::status_category, COALESCE(max(position) + 1, 0) FROM statuses
             WHERE kind = $1 AND project IS NOT DISTINCT FROM $2
             ON CONFLICT (kind, project, name) DO UPDATE SET category = excluded.category",
            vec![
                kind.into(),
                project.map(Uuid::from).into(),
                name.into(),
                category.into(),
            ],
        ))
        .await?;
    Ok(())
}

async fn link_kind(
    writer: &Writer,
    name: String,
    from_kinds: Option<Vec<String>>,
    to_kinds: Option<Vec<String>>,
) -> Result<(), CoreError> {
    refuse_secret(writer, "link kind", &name)?;
    check_name("link kind", &name)?;
    let named: Vec<String> = from_kinds
        .iter()
        .chain(to_kinds.iter())
        .flatten()
        .cloned()
        .collect();
    for kind in &named {
        write::load_kind(&writer.txn, kind).await?;
    }
    let existing = link_kinds::Entity::find_by_id(name.as_str())
        .one(&writer.txn)
        .await?;
    let Some(existing) = existing else {
        link_kinds::ActiveModel {
            name: Set(name),
            from_kinds: Set(from_kinds),
            to_kinds: Set(to_kinds),
            builtin: Set(false),
        }
        .insert(&writer.txn)
        .await?;
        return Ok(());
    };
    if existing.builtin {
        return Err(CoreError::InvalidArgument(format!(
            "link kind {name} is built in"
        )));
    }
    let mut changed: link_kinds::ActiveModel = existing.into();
    changed.from_kinds = Set(from_kinds);
    changed.to_kinds = Set(to_kinds);
    changed.update(&writer.txn).await?;
    Ok(())
}

async fn type_rule(
    writer: &mut Writer,
    project: Option<RecordId>,
    pattern: String,
    type_name: String,
) -> Result<(), CoreError> {
    let pattern = writer.text(&pattern);
    let type_name = writer.text(&type_name);
    write::glob(&pattern)?;
    if type_name.trim().is_empty() {
        return Err(CoreError::InvalidArgument(
            "a type rule needs a type".to_string(),
        ));
    }
    if let Some(project) = project {
        ensure_project(&writer.txn, project).await?;
    }
    type_rules::ActiveModel {
        id: Set(Uuid::now_v7()),
        project: Set(project.map(Uuid::from)),
        pattern: Set(pattern),
        type_name: Set(type_name),
        author: Set(writer.author.clone()),
        created_at: Set(writer.now),
    }
    .insert(&writer.txn)
    .await?;
    Ok(())
}

async fn secret_exception(writer: &Writer, rule: &str, value: &str) -> Result<(), CoreError> {
    if !Redactor::new(Vec::new()).redact(value).hits.contains(&rule) {
        return Err(CoreError::InvalidArgument(format!(
            "the value is not something rule {rule} redacts"
        )));
    }
    secret_exceptions::ActiveModel {
        id: Set(Uuid::now_v7()),
        rule: Set(rule.to_string()),
        value_hash: Set(exception_hash(value).to_vec()),
        author: Set(writer.author.clone()),
        created_at: Set(writer.now),
    }
    .insert(&writer.txn)
    .await?;
    Ok(())
}
