use super::{
    CallContext, CommentView, CoreError, FolderEntry, LinkView, ListItem, ListPage, ListQuery,
    RecordView, Store, VersionView, author_of, find_record, resolve_project, sql,
};
use crate::entity::{record_refs, record_tags, record_versions, records};
use crate::ids::{RecordId, VersionId};
use crate::model::{Category, ProjectArg, Reference, Tag, normalize_path};
use crate::search::leave_hook_runs_out;
use sea_orm::{ColumnTrait, EntityTrait, FromQueryResult, QueryFilter, QueryOrder};
use serde_json::Value;
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(FromQueryResult)]
struct LinkRow {
    kind: String,
    record: Uuid,
    record_kind: String,
    title: Option<String>,
    author: Value,
    created_at: OffsetDateTime,
}

#[derive(FromQueryResult)]
struct CommentRow {
    id: Uuid,
    author: Value,
    created_at: OffsetDateTime,
    body: String,
}

#[derive(FromQueryResult)]
struct ItemRow {
    record_id: Uuid,
    kind: String,
    project: Option<Uuid>,
    path: Option<String>,
    name: Option<String>,
    title: Option<String>,
    status: Option<String>,
    category: Option<Category>,
    type_name: Option<String>,
    pinned: bool,
    frozen: bool,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
}

#[derive(FromQueryResult)]
struct FolderRow {
    path: String,
    count: i64,
}

#[derive(Default)]
pub(crate) struct Query {
    pub(crate) conditions: Vec<String>,
    pub(crate) values: Vec<sea_orm::Value>,
}

impl Query {
    pub(crate) fn bind(&mut self, value: impl Into<sea_orm::Value>) -> String {
        self.values.push(value.into());
        format!("${}", self.values.len())
    }

    pub(crate) fn project(&mut self, scope: Scope) {
        let project = match scope {
            Scope::Everywhere => return,
            Scope::Project(project) => project,
        };
        let Some(project) = project else {
            self.conditions.push("c.project IS NULL".to_string());
            return;
        };
        let placeholder = self.bind(project);
        self.conditions.push(format!("c.project = {placeholder}"));
    }

    pub(crate) fn filter(&mut self, condition: &str, value: impl Into<sea_orm::Value>) {
        let placeholder = self.bind(value);
        self.conditions.push(condition.replace("{}", &placeholder));
    }

    pub(crate) fn tags(&mut self, tags: &[Tag]) {
        for tag in tags {
            let key = self.bind(tag.key.clone());
            let value = self.bind(tag.value.clone());
            self.conditions.push(format!(
                "EXISTS (SELECT 1 FROM record_tags t WHERE t.record_id = c.record_id AND t.key = {key} AND t.value = {value})"
            ));
        }
    }

    pub(crate) fn window(&mut self, since: Option<OffsetDateTime>, until: Option<OffsetDateTime>) {
        if let Some(since) = since {
            self.filter("r.created_at >= {}", since);
        }
        if let Some(until) = until {
            self.filter("r.created_at < {}", until);
        }
    }

    pub(crate) fn sql(&self) -> String {
        self.conditions.join(" AND ")
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Scope {
    Everywhere,
    Project(Option<Uuid>),
}

impl Store {
    pub(crate) async fn scope(
        &self,
        ctx: &CallContext,
        arg: &ProjectArg,
    ) -> Result<Scope, CoreError> {
        match resolve_project(&self.db, ctx, arg).await {
            Err(CoreError::NoProject { .. }) => Ok(Scope::Everywhere),
            resolved => resolved.map(Scope::Project),
        }
    }
}

impl Store {
    pub async fn get(&self, id: RecordId) -> Result<RecordView, CoreError> {
        let record = find_record(&self.db, id).await?;
        let version = record.current_version_id.ok_or(CoreError::NotFound(id))?;
        self.view(record, version).await
    }

    pub async fn get_version(
        &self,
        id: RecordId,
        version: VersionId,
    ) -> Result<RecordView, CoreError> {
        let record = find_record(&self.db, id).await?;
        self.view(record, version.into()).await
    }

    async fn view(&self, record: records::Model, version: Uuid) -> Result<RecordView, CoreError> {
        let id = RecordId::from(record.id);
        let version = record_versions::Entity::find_by_id(version)
            .filter(record_versions::Column::RecordId.eq(record.id))
            .one(&self.db)
            .await?
            .ok_or(CoreError::NotFound(id))?;
        let tags = record_tags::Entity::find()
            .filter(record_tags::Column::RecordId.eq(record.id))
            .order_by_asc(record_tags::Column::Key)
            .order_by_asc(record_tags::Column::Value)
            .all(&self.db)
            .await?
            .into_iter()
            .map(|tag| Tag {
                key: tag.key,
                value: tag.value,
            })
            .collect();
        let refs = record_refs::Entity::find()
            .filter(record_refs::Column::RecordId.eq(record.id))
            .filter(record_refs::Column::FromCase.eq(false))
            .order_by_asc(record_refs::Column::Kind)
            .order_by_asc(record_refs::Column::Value)
            .all(&self.db)
            .await?
            .into_iter()
            .map(|reference| Reference {
                kind: reference.kind,
                value: reference.value,
                extra: reference.extra,
            })
            .collect();
        let links_out = self
            .links(
                "SELECT l.kind, l.to_id AS record, c.kind AS record_kind, c.title, l.author, l.created_at
                 FROM links l JOIN record_current c ON c.record_id = l.to_id
                 WHERE l.from_id = $1 ORDER BY l.created_at, l.id",
                record.id,
            )
            .await?;
        let links_in = self
            .links(
                "SELECT l.kind, l.from_id AS record, c.kind AS record_kind, c.title, l.author, l.created_at
                 FROM links l JOIN record_current c ON c.record_id = l.from_id
                 WHERE l.to_id = $1 AND l.kind <> 'comments_on' ORDER BY l.created_at, l.id",
                record.id,
            )
            .await?;
        let comments = CommentRow::find_by_statement(sql(
            "SELECT r.id, r.author, r.created_at, v.body
             FROM links l JOIN records r ON r.id = l.from_id JOIN record_versions v ON v.id = r.current_version_id
             WHERE l.to_id = $1 AND l.kind = 'comments_on' ORDER BY r.created_at, r.id",
            vec![record.id.into()],
        ))
        .all(&self.db)
        .await?
        .into_iter()
        .map(|row| {
            Ok(CommentView {
                id: row.id.into(),
                author: author_of(row.author)?,
                created_at: row.created_at,
                body: row.body,
            })
        })
        .collect::<Result<_, CoreError>>()?;
        Ok(RecordView {
            id,
            kind: record.kind,
            project: record.project.map(RecordId::from),
            created_at: record.created_at,
            author: author_of(record.author)?,
            pinned: record.pinned,
            frozen: record.frozen,
            version: VersionView {
                id: version.id.into(),
                created_at: version.created_at,
                author: author_of(version.author)?,
                path: version.path,
                name: version.name,
                title: version.title,
                status: version.status,
                type_name: version.type_name,
                body: version.body,
                data: version.data,
            },
            tags,
            refs,
            links_out,
            links_in,
            comments,
        })
    }

    async fn links(&self, query: &str, record: Uuid) -> Result<Vec<LinkView>, CoreError> {
        LinkRow::find_by_statement(sql(query, vec![record.into()]))
            .all(&self.db)
            .await?
            .into_iter()
            .map(|row| {
                Ok(LinkView {
                    kind: row.kind,
                    record: row.record.into(),
                    record_kind: row.record_kind,
                    title: row.title,
                    author: author_of(row.author)?,
                    created_at: row.created_at,
                })
            })
            .collect()
    }

    pub async fn list(&self, ctx: &CallContext, query: ListQuery) -> Result<ListPage, CoreError> {
        let scope = self.scope(ctx, &query.project).await?;
        let folder = match query.path.as_deref() {
            Some(path) => Some(normalize_path(path)?),
            None => None,
        };
        let cursor = match query.cursor.as_deref() {
            Some(cursor) => Some(cursor.parse::<Uuid>().map_err(|_| {
                CoreError::InvalidArgument(format!("cursor {cursor} is not one this list gave"))
            })?),
            None => None,
        };
        let limit = query.limit.clamp(1, 200);
        let mut filters = Query::default();
        filters.project(scope);
        match &query.kind {
            Some(kind) => filters.filter("c.kind = {}", kind.clone()),
            None => filters.conditions.push("c.kind <> 'comment'".to_string()),
        }
        if !matches!(scope, Scope::Project(Some(_))) && query.kind.is_none() {
            filters.conditions.push("c.kind <> 'project'".to_string());
        }
        leave_hook_runs_out(&mut filters, query.kind.as_deref());
        if let Some(status) = query.status {
            filters.filter("c.category = {}::status_category", status);
        }
        filters.tags(&query.tags);
        filters.window(query.since, query.until);
        let folders = match &folder {
            Some(folder) if cursor.is_none() => {
                self.folders(scope, folder.as_deref(), query.kind.as_deref())
                    .await?
            }
            _ => Vec::new(),
        };
        match &folder {
            Some(Some(folder)) => filters.filter("c.path = {}", folder.clone()),
            Some(None) => filters.conditions.push("c.path IS NULL".to_string()),
            None => {}
        }
        if folder.is_some() && query.kind.is_none() {
            filters
                .conditions
                .push("c.kind <> 'folder' AND NOT (c.kind = 'log' AND c.path IS NULL)".to_string());
        }
        if let Some(cursor) = cursor {
            filters.filter("c.record_id < {}", cursor);
        }
        let fetch = filters.bind(i64::from(limit) + 1);
        let statement = format!(
            "SELECT c.record_id, c.kind, c.project, c.path, c.name,
                    COALESCE(c.title, NULLIF(split_part(v.body, E'\\n', 1), '')) AS title,
                    c.status, c.category::text AS category, c.type AS type_name, c.pinned, c.frozen, r.created_at, c.updated_at
             FROM record_current c JOIN records r ON r.id = c.record_id
             JOIN record_versions v ON v.id = r.current_version_id
             WHERE {} ORDER BY c.record_id DESC LIMIT {fetch}",
            filters.sql()
        );
        let mut rows = ItemRow::find_by_statement(sql(&statement, filters.values))
            .all(&self.db)
            .await?;
        let more = rows.len() > limit as usize;
        rows.truncate(limit as usize);
        let next_cursor = rows
            .last()
            .filter(|_| more)
            .map(|row| row.record_id.to_string());
        let items = rows
            .into_iter()
            .map(|row| ListItem {
                id: row.record_id.into(),
                kind: row.kind,
                project: row.project.map(RecordId::from),
                path: row.path,
                name: row.name,
                title: row.title,
                status: row.status,
                category: row.category,
                type_name: row.type_name,
                pinned: row.pinned,
                frozen: row.frozen,
                created_at: row.created_at,
                updated_at: row.updated_at,
            })
            .collect();
        Ok(ListPage {
            folders,
            items,
            next_cursor,
        })
    }

    async fn folders(
        &self,
        scope: Scope,
        folder: Option<&str>,
        kind: Option<&str>,
    ) -> Result<Vec<FolderEntry>, CoreError> {
        let mut filters = Query::default();
        filters.project(scope);
        leave_hook_runs_out(&mut filters, kind);
        let prefix = filters.bind(folder.unwrap_or_default().to_string());
        let statement = format!(
            "SELECT {prefix} || split_part(substr(c.path, length({prefix}) + 1), '/', 1) || '/' AS path,
                    count(*) FILTER (WHERE c.kind <> 'folder') AS count
             FROM record_current c JOIN records r ON r.id = c.record_id
             WHERE {} AND starts_with(c.path, {prefix}) AND c.path <> {prefix} AND c.kind <> 'comment'
             GROUP BY 1 ORDER BY 1",
            filters.sql()
        );
        FolderRow::find_by_statement(sql(&statement, filters.values))
            .all(&self.db)
            .await?
            .into_iter()
            .map(|row| {
                Ok(FolderEntry {
                    path: row.path,
                    count: u64::try_from(row.count)
                        .map_err(|error| sea_orm::DbErr::Custom(error.to_string()))?,
                })
            })
            .collect()
    }
}
