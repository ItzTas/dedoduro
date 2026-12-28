mod catalog;
mod define;
mod delete;
mod events;
mod folders;
mod links;
mod pending;
mod read;
mod session;
mod set;
mod sync;
mod upload;
mod write;

pub use catalog::KindEntry;
pub use define::Defined;
pub use delete::DeletePlan;
pub(crate) use read::{Query, Scope};
pub(crate) use write::revise;

use crate::clock::Clock;
use crate::entity::{records, secret_exceptions};
use crate::error::CoreError;
use crate::ids::{EventId, RecordId, VersionId};
use crate::model::{Author, CallContext, Category, ProjectArg, Reference, Tag};
use crate::redact::{Redacted, Redactor};
use crate::resolve;
use crate::schedule::TimeZone;
use sea_orm::{
    ConnectionTrait, DatabaseConnection, DatabaseTransaction, DbBackend, DbErr, EntityTrait,
    QuerySelect, SqlErr, Statement, TransactionTrait,
};
use serde::Serialize;
use serde_json::Value;
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Debug, Clone, Default)]
pub struct StoreConfig {
    pub time_zone: TimeZone,
}

pub struct Store {
    pub(crate) db: DatabaseConnection,
    pub(crate) clock: Clock,
    pub(crate) config: StoreConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Written {
    pub id: RecordId,
    pub version: VersionId,
    pub redacted: Vec<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VersionView {
    pub id: VersionId,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    pub author: Author,
    pub path: Option<String>,
    pub name: Option<String>,
    pub title: Option<String>,
    pub status: Option<String>,
    #[serde(rename = "type")]
    pub type_name: Option<String>,
    pub body: String,
    pub data: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LinkView {
    pub kind: String,
    pub record: RecordId,
    pub record_kind: String,
    pub title: Option<String>,
    pub author: Author,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommentView {
    pub id: RecordId,
    pub author: Author,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RecordView {
    pub id: RecordId,
    pub kind: String,
    pub project: Option<RecordId>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    pub author: Author,
    pub pinned: bool,
    pub frozen: bool,
    pub version: VersionView,
    pub tags: Vec<Tag>,
    pub refs: Vec<Reference>,
    pub links_out: Vec<LinkView>,
    pub links_in: Vec<LinkView>,
    pub comments: Vec<CommentView>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "entry", rename_all = "lowercase")]
pub enum HistoryEntry {
    Version {
        id: VersionId,
        #[serde(with = "time::serde::rfc3339")]
        at: OffsetDateTime,
        author: Author,
        path: Option<String>,
        name: Option<String>,
        title: Option<String>,
        status: Option<String>,
        #[serde(rename = "type")]
        type_name: Option<String>,
    },
    Event {
        id: EventId,
        #[serde(with = "time::serde::rfc3339")]
        at: OffsetDateTime,
        author: Author,
        action: String,
        detail: Option<Value>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ListQuery {
    pub project: ProjectArg,
    pub kind: Option<String>,
    pub path: Option<String>,
    pub status: Option<Category>,
    pub tags: Vec<Tag>,
    pub since: Option<OffsetDateTime>,
    pub until: Option<OffsetDateTime>,
    pub limit: u32,
    pub cursor: Option<String>,
}

impl Default for ListQuery {
    fn default() -> Self {
        Self {
            project: ProjectArg::FromContext,
            kind: None,
            path: None,
            status: None,
            tags: Vec::new(),
            since: None,
            until: None,
            limit: 20,
            cursor: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FolderEntry {
    pub path: String,
    pub count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListItem {
    pub id: RecordId,
    pub kind: String,
    pub project: Option<RecordId>,
    pub path: Option<String>,
    pub name: Option<String>,
    pub title: Option<String>,
    pub status: Option<String>,
    pub category: Option<Category>,
    #[serde(rename = "type")]
    pub type_name: Option<String>,
    pub pinned: bool,
    pub frozen: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListPage {
    pub folders: Vec<FolderEntry>,
    pub items: Vec<ListItem>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetChange {
    Pin(bool),
    Freeze,
    Tags {
        add: Vec<Tag>,
        remove: Vec<Tag>,
    },
    Refs {
        add: Vec<Reference>,
        remove: Vec<Reference>,
    },
    Project(ProjectArg),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkChange {
    Add {
        from: RecordId,
        to: RecordId,
        kind: String,
    },
    Remove {
        from: RecordId,
        to: RecordId,
        kind: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Definition {
    Kind {
        name: String,
        summary: String,
        schema: Value,
    },
    Status {
        kind: String,
        project: Option<RecordId>,
        name: String,
        category: Category,
    },
    LinkKind {
        name: String,
        from_kinds: Option<Vec<String>>,
        to_kinds: Option<Vec<String>>,
    },
    TypeRule {
        project: Option<RecordId>,
        pattern: String,
        r#type: String,
    },
    SecretException {
        rule: String,
        value: String,
    },
}

impl Store {
    pub fn new(db: DatabaseConnection, clock: Clock, config: StoreConfig) -> Self {
        Self { db, clock, config }
    }

    async fn writer(&self, ctx: &CallContext) -> Result<Writer, CoreError> {
        let txn = self.db.begin().await?;
        self.writer_in(txn, &ctx.author).await
    }

    async fn writer_in(
        &self,
        txn: DatabaseTransaction,
        author: &Author,
    ) -> Result<Writer, CoreError> {
        let redactor = redactor_of(&txn).await?;
        Ok(Writer {
            txn,
            author: to_json(author)?,
            now: (self.clock)(),
            zone: self.config.time_zone.clone(),
            next_occurrence: None,
            redactor,
            hits: Vec::new(),
        })
    }

    pub async fn redact_text(&self, text: &str) -> Result<Redacted, CoreError> {
        Ok(redactor_of(&self.db).await?.redact(text))
    }
}

async fn redactor_of<C: ConnectionTrait>(conn: &C) -> Result<Redactor, DbErr> {
    let mut exceptions = Vec::new();
    for exception in secret_exceptions::Entity::find().all(conn).await? {
        let hash = <[u8; 32]>::try_from(exception.value_hash.as_slice())
            .map_err(|_| DbErr::Custom("a secret exception hash is not 32 bytes".into()))?;
        exceptions.push(hash);
    }
    Ok(Redactor::new(exceptions))
}

pub(crate) struct Writer {
    pub(crate) txn: DatabaseTransaction,
    author: Value,
    now: OffsetDateTime,
    zone: TimeZone,
    next_occurrence: Option<String>,
    redactor: Redactor,
    hits: Vec<&'static str>,
}

impl Writer {
    fn note(&mut self, hits: Vec<&'static str>) {
        for hit in hits {
            if !self.hits.contains(&hit) {
                self.hits.push(hit);
            }
        }
    }

    fn text(&mut self, text: &str) -> String {
        let redacted = self.redactor.redact(text);
        self.note(redacted.hits);
        redacted.text
    }

    fn optional(&mut self, text: Option<&str>) -> Option<String> {
        text.map(|text| self.text(text))
    }

    fn value(&mut self, mut value: Value) -> Value {
        let hits = self.redactor.redact_value(&mut value);
        self.note(hits);
        value
    }

    fn tag(&mut self, tag: &Tag) -> Tag {
        Tag {
            key: self.text(&tag.key),
            value: self.text(&tag.value),
        }
    }

    fn reference(&mut self, reference: &Reference) -> Reference {
        Reference {
            kind: self.text(&reference.kind),
            value: self.text(&reference.value),
            extra: reference.extra.clone().map(|extra| self.value(extra)),
        }
    }

    async fn commit(self) -> Result<Vec<&'static str>, CoreError> {
        self.txn.commit().await?;
        Ok(self.hits)
    }
}

fn to_json<T: Serialize>(value: &T) -> Result<Value, CoreError> {
    serde_json::to_value(value).map_err(|error| DbErr::Json(error.to_string()).into())
}

pub(crate) fn author_of(value: Value) -> Result<Author, CoreError> {
    serde_json::from_value(value).map_err(|error| DbErr::Json(error.to_string()).into())
}

pub(crate) fn sql(text: &str, values: Vec<sea_orm::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, text, values)
}

async fn find_record<C: ConnectionTrait>(
    conn: &C,
    id: RecordId,
) -> Result<records::Model, CoreError> {
    records::Entity::find_by_id(Uuid::from(id))
        .one(conn)
        .await?
        .ok_or(CoreError::NotFound(id))
}

pub(crate) async fn lock_record(
    txn: &DatabaseTransaction,
    id: RecordId,
) -> Result<records::Model, CoreError> {
    records::Entity::find_by_id(Uuid::from(id))
        .lock_exclusive()
        .one(txn)
        .await?
        .ok_or(CoreError::NotFound(id))
}

async fn ensure_project<C: ConnectionTrait>(conn: &C, id: RecordId) -> Result<(), CoreError> {
    let record = find_record(conn, id).await?;
    if record.kind != "project" {
        return Err(CoreError::NotFound(id));
    }
    Ok(())
}

async fn resolve_project<C: ConnectionTrait>(
    conn: &C,
    ctx: &CallContext,
    arg: &ProjectArg,
) -> Result<Option<Uuid>, CoreError> {
    let arg = match arg {
        ProjectArg::FromContext => &ctx.project,
        named => named,
    };
    Ok(resolve::resolve_arg(conn, ctx, arg).await?.map(Uuid::from))
}

fn name_taken(
    error: DbErr,
    path: Option<&str>,
    name: Option<&str>,
    title: Option<&str>,
) -> CoreError {
    match error.sql_err() {
        Some(SqlErr::UniqueConstraintViolation(message))
            if message.contains("record_current_path_name") =>
        {
            CoreError::NameTaken {
                path: path.unwrap_or("/").to_string(),
                name: name.unwrap_or_default().to_string(),
            }
        }
        Some(SqlErr::UniqueConstraintViolation(message))
            if message.contains("record_current_project_title") =>
        {
            CoreError::NameTaken {
                path: "/".to_string(),
                name: title.unwrap_or_default().to_string(),
            }
        }
        _ => error.into(),
    }
}
