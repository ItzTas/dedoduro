use super::{
    CallContext, CoreError, Store, Writer, Written, events, links, lock_record, name_taken,
    resolve_project, sql,
};
use crate::entity::{kinds as kind_rows, record_current, record_versions, records, type_rules};
use crate::errors;
use crate::ids::{RecordId, VersionId};
use crate::kinds::{self, KindDef};
use crate::model::{Category, NewLink, NewRecord, VersionPatch, normalize_path};
use crate::reminders;
use crate::test_runs;
use globset::GlobBuilder;
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ConnectionTrait, EntityTrait, QueryFilter};
use sea_orm::{ColumnTrait, Condition, QueryOrder};
use serde_json::{Value, json};
use uuid::Uuid;

const COMPUTED_ERROR_STATUSES: [&str; 2] = ["open", "solved"];

#[derive(Debug, Clone, PartialEq)]
struct Draft {
    path: Option<String>,
    name: Option<String>,
    title: Option<String>,
    status: Option<String>,
    type_name: Option<String>,
    body: String,
    data: Value,
}

impl Draft {
    fn of(version: &record_versions::Model) -> Self {
        Self {
            path: version.path.clone(),
            name: version.name.clone(),
            title: version.title.clone(),
            status: version.status.clone(),
            type_name: version.type_name.clone(),
            body: version.body.clone(),
            data: version.data.clone(),
        }
    }
}

impl Store {
    pub async fn add(&self, ctx: &CallContext, input: NewRecord) -> Result<Written, CoreError> {
        if input.kind == "file" {
            return Err(CoreError::FileNeedsUpload);
        }
        self.add_record(ctx, input, None).await
    }

    pub(super) async fn add_for_session(
        &self,
        ctx: &CallContext,
        input: NewRecord,
        session: &str,
    ) -> Result<Written, CoreError> {
        self.add_record(ctx, input, Some(session.to_string())).await
    }

    async fn add_record(
        &self,
        ctx: &CallContext,
        input: NewRecord,
        claude_session: Option<String>,
    ) -> Result<Written, CoreError> {
        let mut writer = self.writer(ctx).await?;
        let (id, version) = insert_record(&mut writer, ctx, input, claude_session, None).await?;
        let redacted = writer.commit().await?;
        Ok(Written {
            id,
            version,
            redacted,
            next: None,
        })
    }

    pub async fn edit(
        &self,
        ctx: &CallContext,
        id: RecordId,
        base_version: VersionId,
        patch: VersionPatch,
    ) -> Result<Written, CoreError> {
        let mut writer = self.writer(ctx).await?;
        let record = lock_record(&writer.txn, id).await?;
        if record.frozen {
            return Err(CoreError::Frozen(id));
        }
        if record.kind == "file" && patch.data.is_some() {
            return Err(CoreError::FileNeedsUpload);
        }
        let current = current_version(&record)?;
        if current != base_version {
            return Err(CoreError::StaleVersion { current });
        }
        let patch = settle_error_status(&writer, &record, patch).await?;
        let version = revise(&mut writer, &record, patch).await?;
        if record.kind == "solution" {
            links::refresh_solved_errors(&mut writer, id).await?;
        }
        let next = writer.next_occurrence.take();
        let redacted = writer.commit().await?;
        Ok(Written {
            id,
            version,
            redacted,
            next,
        })
    }
}

pub(super) async fn insert_record(
    writer: &mut Writer,
    ctx: &CallContext,
    input: NewRecord,
    claude_session: Option<String>,
    ids: Option<(RecordId, VersionId)>,
) -> Result<(RecordId, VersionId), CoreError> {
    let kind = load_kind(&writer.txn, &input.kind).await?;
    let mut data = input.data.clone();
    if input.distinct
        && input.kind == "error"
        && let Some(fields) = data.as_object_mut()
    {
        fields.insert("distinct".to_string(), Value::Bool(true));
    }
    let mut data = kinds::check(&kind, &data, writer.now)?;
    if input.kind == "reminder" {
        data = reminders::settle(&kind, &data, None, &writer.zone)?;
    }
    let project = match input.kind.as_str() {
        "project" => None,
        "comment" => comment_project(&writer.txn, &input.links).await?,
        _ => resolve_project(&writer.txn, ctx, &input.project).await?,
    };
    let path = match input.path.as_deref() {
        Some(path) => normalize_path(path)?,
        None => None,
    };
    let body = writer.text(&input.body);
    let data = writer.value(data);
    let title = writer
        .optional(input.title.as_deref())
        .or_else(|| default_title(&input.kind, &body, &data));
    let mut draft = Draft {
        path: writer.optional(path.as_deref()),
        name: writer.optional(input.name.as_deref()),
        title,
        status: input.status,
        type_name: writer.optional(input.r#type.as_deref()),
        body,
        data,
    };
    require_project_title(&input.kind, draft.title.as_deref())?;
    reject_duplicate_error(writer, &input.kind, &draft.data).await?;
    let argument = draft.type_name.take();
    draft.type_name = type_of(&writer.txn, &input.kind, project, argument, &draft).await?;
    let category = settle_status(&writer.txn, &input.kind, project, &mut draft).await?;
    if input.kind == "test_run" {
        draft.data = test_runs::settle_value(&draft.data, category, writer.now)?;
    }

    let (id, version) = ids.unwrap_or_else(|| (RecordId::new(), VersionId::new()));
    let record = records::ActiveModel {
        id: Set(id.into()),
        kind: Set(input.kind.clone()),
        project: Set(project),
        created_at: Set(writer.now),
        author: Set(writer.author.clone()),
        pinned: Set(false),
        frozen: Set(false),
        current_version_id: Set(Some(version.into())),
        claude_session: Set(claude_session),
    }
    .insert(&writer.txn)
    .await?;
    write_version(writer, &record, version, &draft, category).await?;
    if input.kind == "test_run" {
        test_runs::rewrite_case_refs(writer, record.id, &draft.data).await?;
    }
    for tag in &input.tags {
        let tag = writer.tag(tag);
        writer
            .txn
            .execute_raw(sql(
                "INSERT INTO record_tags (record_id, key, value) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
                vec![record.id.into(), tag.key.into(), tag.value.into()],
            ))
            .await?;
    }
    for reference in &input.refs {
        let reference = writer.reference(reference);
        links::insert_reference(writer, record.id, &reference).await?;
    }
    for link in &input.links {
        links::insert_link(writer, id, link.to, &link.kind).await?;
    }
    Ok((id, version))
}

async fn reject_duplicate_error(
    writer: &Writer,
    kind: &str,
    data: &Value,
) -> Result<(), CoreError> {
    let distinct = data.get("distinct").and_then(Value::as_bool) == Some(true);
    if kind != "error" || distinct {
        return Ok(());
    }
    let message = data
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let matches = errors::find_duplicates(&writer.txn, message).await?;
    if matches.is_empty() {
        return Ok(());
    }
    Err(CoreError::DuplicateError { matches })
}

async fn current_status(writer: &Writer, id: RecordId) -> Result<Option<String>, CoreError> {
    let current = record_current::Entity::find_by_id(Uuid::from(id))
        .one(&writer.txn)
        .await?
        .ok_or(CoreError::NotFound(id))?;
    Ok(current.status)
}

fn current_version(record: &records::Model) -> Result<VersionId, CoreError> {
    record
        .current_version_id
        .map(VersionId::from)
        .ok_or(CoreError::NotFound(record.id.into()))
}

pub(crate) async fn revise(
    writer: &mut Writer,
    record: &records::Model,
    patch: VersionPatch,
) -> Result<VersionId, CoreError> {
    revise_as(writer, record, patch, VersionId::new()).await
}

pub(super) async fn revise_as(
    writer: &mut Writer,
    record: &records::Model,
    patch: VersionPatch,
    version: VersionId,
) -> Result<VersionId, CoreError> {
    let current_id = current_version(record)?;
    let current = record_versions::Entity::find_by_id(Uuid::from(current_id))
        .one(&writer.txn)
        .await?
        .ok_or(CoreError::NotFound(record.id.into()))?;
    let previous = Draft::of(&current);
    let mut draft = previous.clone();
    if let Some(path) = patch.path {
        let path = match path.as_deref() {
            Some(path) => normalize_path(path)?,
            None => None,
        };
        draft.path = writer.optional(path.as_deref());
    }
    if let Some(name) = patch.name {
        draft.name = writer.optional(name.as_deref());
    }
    if let Some(body) = patch.body {
        draft.body = writer.text(&body);
    }
    if let Some(data) = patch.data {
        let kind = load_kind(&writer.txn, &record.kind).await?;
        let mut data = kinds::check(&kind, &data, writer.now)?;
        if record.kind == "reminder" {
            data = reminders::settle(&kind, &data, Some(&previous.data), &writer.zone)?;
        }
        draft.data = writer.value(data);
    }
    if let Some(status) = patch.status {
        draft.status = Some(status);
    }
    draft.title = match patch.title {
        Some(title) => writer
            .optional(title.as_deref())
            .or_else(|| default_title(&record.kind, &draft.body, &draft.data)),
        None if previous.title == default_title(&record.kind, &previous.body, &previous.data) => {
            default_title(&record.kind, &draft.body, &draft.data)
        }
        None => previous.title.clone(),
    };
    require_project_title(&record.kind, draft.title.as_deref())?;
    let explicit = patch.r#type.is_some();
    let argument = writer.optional(patch.r#type.flatten().as_deref());
    let worked_out = type_of(&writer.txn, &record.kind, record.project, argument, &draft).await?;
    draft.type_name = worked_out.or(previous.type_name.clone().filter(|_| !explicit));
    let mut category = settle_status(&writer.txn, &record.kind, record.project, &mut draft).await?;
    if record.kind == "test_run" {
        draft.data = test_runs::settle_value(&draft.data, category, writer.now)?;
    }
    let mut completion = None;
    if record.kind == "reminder" && category == Some(Category::Done) {
        completion = reminders::complete(&draft.data, &writer.zone, writer.now)?;
    }
    if let Some(done) = &completion {
        draft.data = done.data.clone();
        draft.status = Some(reminders::WAITING.to_string());
        category = status_category(
            &writer.txn,
            &record.kind,
            record.project,
            reminders::WAITING,
        )
        .await?;
    }
    if draft == previous {
        return Ok(current_id);
    }
    write_version(writer, record, version, &draft, category).await?;
    if let Some(done) = completion {
        events::record_detail(
            writer,
            record.id.into(),
            reminders::COMPLETED_ACTION,
            json!({"occurrence": events::stamp(done.occurrence)?}),
        )
        .await?;
        writer.next_occurrence = Some(writer.zone.format_local(done.next)?);
    }
    if record.kind == "test_run" {
        test_runs::rewrite_case_refs(writer, record.id, &draft.data).await?;
    }
    writer
        .txn
        .execute_raw(sql(
            "UPDATE records SET current_version_id = $2 WHERE id = $1",
            vec![record.id.into(), Uuid::from(version).into()],
        ))
        .await?;
    Ok(version)
}

async fn write_version(
    writer: &Writer,
    record: &records::Model,
    version: VersionId,
    draft: &Draft,
    category: Option<Category>,
) -> Result<(), CoreError> {
    record_versions::ActiveModel {
        id: Set(version.into()),
        record_id: Set(record.id),
        created_at: Set(writer.now),
        author: Set(writer.author.clone()),
        path: Set(draft.path.clone()),
        name: Set(draft.name.clone()),
        title: Set(draft.title.clone()),
        status: Set(draft.status.clone()),
        type_name: Set(draft.type_name.clone()),
        body: Set(draft.body.clone()),
        data: Set(draft.data.clone()),
    }
    .insert(&writer.txn)
    .await?;
    writer
        .txn
        .execute_raw(sql(
            "INSERT INTO record_current (record_id, project, kind, path, name, title, status, category, type, pinned, frozen, updated_at, search_text, trgm_text)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8::status_category, $9, $10, $11, $12, $13, $14)
             ON CONFLICT (record_id) DO UPDATE SET project = excluded.project, kind = excluded.kind,
               path = excluded.path, name = excluded.name, title = excluded.title, status = excluded.status,
               category = excluded.category, type = excluded.type, pinned = excluded.pinned,
               frozen = excluded.frozen, updated_at = excluded.updated_at,
               search_text = excluded.search_text, trgm_text = excluded.trgm_text",
            vec![
                record.id.into(),
                record.project.into(),
                record.kind.clone().into(),
                draft.path.clone().into(),
                draft.name.clone().into(),
                draft.title.clone().into(),
                draft.status.clone().into(),
                category.into(),
                draft.type_name.clone().into(),
                record.pinned.into(),
                record.frozen.into(),
                writer.now.into(),
                search_text(draft).into(),
                trgm_text(&record.kind, draft).into(),
            ],
        ))
        .await
        .map_err(|error| name_taken(
            error,
            draft.path.as_deref(),
            draft.name.as_deref(),
            draft.title.as_deref(),
        ))?;
    Ok(())
}

fn search_text(draft: &Draft) -> String {
    let fields = ["message", "cause"]
        .into_iter()
        .filter_map(|field| draft.data.get(field).and_then(Value::as_str));
    [draft.title.as_deref(), Some(draft.body.as_str())]
        .into_iter()
        .flatten()
        .chain(fields)
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn trgm_text(kind: &str, draft: &Draft) -> String {
    let message = draft.data.get("message").and_then(Value::as_str);
    match (kind, message) {
        ("error", Some(message)) => errors::normalize_message(message),
        _ => draft.title.clone().unwrap_or_default(),
    }
}

pub(super) async fn load_kind<C: ConnectionTrait>(
    conn: &C,
    name: &str,
) -> Result<KindDef, CoreError> {
    let kind = kind_rows::Entity::find_by_id(name)
        .one(conn)
        .await?
        .ok_or_else(|| CoreError::UnknownKind(name.to_string()))?;
    Ok(KindDef {
        name: kind.name,
        builtin: kind.builtin,
        summary: kind.summary,
        schema: kind.schema,
    })
}

async fn comment_project<C: ConnectionTrait>(
    conn: &C,
    links: &[NewLink],
) -> Result<Option<Uuid>, CoreError> {
    let target = links
        .iter()
        .find(|link| link.kind == "comments_on")
        .ok_or(CoreError::CommentWithoutTarget)?;
    let record = super::find_record(conn, target.to).await?;
    if record.kind == "project" {
        return Ok(Some(record.id));
    }
    Ok(record.project)
}

fn default_title(kind: &str, body: &str, data: &Value) -> Option<String> {
    match kind {
        "document" => first_heading(body),
        "error" => first_line(data.get("message").and_then(Value::as_str)?),
        _ => None,
    }
}

fn first_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
}

fn first_heading(body: &str) -> Option<String> {
    body.lines()
        .find_map(|line| line.strip_prefix("# "))
        .map(|heading| heading.trim().to_string())
        .filter(|heading| !heading.is_empty())
}

fn front_matter_type(body: &str) -> Option<String> {
    let mut lines = body.lines();
    if lines.next()?.trim_end() != "---" {
        return None;
    }
    lines
        .take_while(|line| line.trim_end() != "---")
        .find_map(|line| line.strip_prefix("type:"))
        .map(|value| value.trim().trim_matches(['"', '\'']).to_string())
        .filter(|value| !value.is_empty())
}

pub(super) fn glob(pattern: &str) -> Result<globset::GlobMatcher, CoreError> {
    GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()
        .map(|glob| glob.compile_matcher())
        .map_err(|error| CoreError::InvalidArgument(format!("pattern {pattern}: {error}")))
}

async fn type_of<C: ConnectionTrait>(
    conn: &C,
    kind: &str,
    project: Option<Uuid>,
    argument: Option<String>,
    draft: &Draft,
) -> Result<Option<String>, CoreError> {
    if kind != "document" || argument.is_some() {
        return Ok(argument);
    }
    if let Some(declared) = front_matter_type(&draft.body) {
        return Ok(Some(declared));
    }
    let target = format!(
        "{}{}",
        draft.path.as_deref().unwrap_or_default(),
        draft.name.as_deref().unwrap_or_default()
    );
    let rules = type_rules::Entity::find()
        .filter(
            Condition::any()
                .add(type_rules::Column::Project.is_null())
                .add(type_rules::Column::Project.eq(project)),
        )
        .order_by_asc(type_rules::Column::Project.is_null())
        .order_by_asc(type_rules::Column::Id)
        .all(conn)
        .await?;
    for rule in rules {
        if glob(&rule.pattern)?.is_match(&target) {
            return Ok(Some(rule.type_name));
        }
    }
    Ok(None)
}

async fn allowed_statuses<C: ConnectionTrait>(
    conn: &C,
    kind: &str,
    project: Option<Uuid>,
) -> Result<Vec<(String, Category)>, CoreError> {
    let rows = conn
        .query_all_raw(sql(
            "SELECT name, category::text FROM statuses WHERE kind = $1 AND (project IS NULL OR project = $2)
             ORDER BY project IS NOT NULL, position",
            vec![kind.into(), project.into()],
        ))
        .await?;
    let mut allowed = Vec::with_capacity(rows.len());
    for row in rows {
        let name: String = row.try_get_by_index(0)?;
        let category: Category = row.try_get_by_index(1)?;
        allowed.push((name, category));
    }
    Ok(allowed)
}

pub(super) async fn status_category<C: ConnectionTrait>(
    conn: &C,
    kind: &str,
    project: Option<Uuid>,
    status: &str,
) -> Result<Option<Category>, CoreError> {
    let allowed = allowed_statuses(conn, kind, project).await?;
    if let Some((_, category)) = allowed.iter().find(|(name, _)| name == status) {
        return Ok(Some(*category));
    }
    Err(CoreError::UnknownStatus {
        kind: kind.to_string(),
        status: status.to_string(),
        allowed: allowed.into_iter().map(|(name, _)| name).collect(),
    })
}

async fn settle_status<C: ConnectionTrait>(
    conn: &C,
    kind: &str,
    project: Option<Uuid>,
    draft: &mut Draft,
) -> Result<Option<Category>, CoreError> {
    if let Some(wanted) = draft.status.as_deref() {
        return status_category(conn, kind, project, wanted).await;
    }
    let first = allowed_statuses(conn, kind, project)
        .await?
        .into_iter()
        .next();
    draft.status = first.as_ref().map(|(name, _)| name.clone());
    Ok(first.map(|(_, category)| category))
}

fn require_project_title(kind: &str, title: Option<&str>) -> Result<(), CoreError> {
    if kind != "project" || title.is_some_and(|title| !title.trim().is_empty()) {
        return Ok(());
    }
    Err(CoreError::InvalidArgument(
        "a project needs a title: the title is the project's name".to_string(),
    ))
}

async fn settle_error_status(
    writer: &Writer,
    record: &records::Model,
    mut patch: VersionPatch,
) -> Result<VersionPatch, CoreError> {
    let Some(wanted) = patch.status.as_deref() else {
        return Ok(patch);
    };
    if record.kind != "error" || !COMPUTED_ERROR_STATUSES.contains(&wanted) {
        return Ok(patch);
    }
    let id = RecordId::from(record.id);
    let current = current_status(writer, id).await?;
    if current.as_deref() == Some(wanted) {
        return Ok(patch);
    }
    if current.as_deref() == Some("ignored") && wanted == "open" {
        patch.status = Some(errors::computed_status(&writer.txn, id).await?.to_string());
        return Ok(patch);
    }
    Err(CoreError::InvalidArgument(format!(
        "the server sets an error's {wanted} status from its solutions; edit may set ignored, open on an ignored error, or a project status"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn front_matter_type_reads_only_the_leading_block() {
        assert_eq!(
            front_matter_type("---\ntitle: x\ntype: \"plan\"\n---\n# Body"),
            Some("plan".to_string())
        );
        assert_eq!(front_matter_type("# Body\n---\ntype: plan\n---"), None);
        assert_eq!(front_matter_type("---\ntitle: x\n---\ntype: plan"), None);
        assert_eq!(front_matter_type("---\ntype:\n---"), None);
    }

    #[test]
    fn glob_star_stays_in_one_folder() {
        let plans = glob("docs/**").unwrap();
        let markdown = glob("*.md").unwrap();

        assert!(plans.is_match("docs/superpowers/plans/x.md"));
        assert!(!plans.is_match("notes/docs/x.md"));
        assert!(markdown.is_match("x.md"));
        assert!(!markdown.is_match("misc/x.md"));
    }
}
