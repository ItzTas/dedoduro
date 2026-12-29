use crate::entity::{events, links, record_refs, record_tags, record_versions, records};
use crate::error::CoreError;
use crate::ids::{RecordId, VersionId};
use crate::model::{Author, Reference, Tag};
use crate::store::{author_of, sql};
use sea_orm::{
    AccessMode, ConnectionTrait, DatabaseConnection, DatabaseTransaction, DbErr, EntityTrait,
    FromQueryResult, IsolationLevel, Statement, TransactionTrait,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;
use time::{Date, OffsetDateTime, PrimitiveDateTime};
use uuid::Uuid;

const RUN_LOCK: i64 = 0x6465_646f_6172_6368;
const IN_GROUP: &str =
    "r.project IS NOT DISTINCT FROM $1 AND r.created_at >= $2 AND r.created_at < $3";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Month {
    pub year: i32,
    pub month: time::Month,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("month must look like 2026-12")]
pub struct MonthError;

impl Month {
    pub fn of(at: OffsetDateTime) -> Self {
        let date = at.to_utc().date();
        Self {
            year: date.year(),
            month: date.month(),
        }
    }

    pub fn range(self) -> (OffsetDateTime, OffsetDateTime) {
        let next = Self {
            year: self.year + i32::from(self.month == time::Month::December),
            month: self.month.next(),
        };
        (self.start(), next.start())
    }

    fn start(self) -> OffsetDateTime {
        Date::from_calendar_date(self.year, self.month, 1)
            .map_or(PrimitiveDateTime::MAX, |date| date.midnight())
            .assume_utc()
    }
}

impl fmt::Display for Month {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:04}-{:02}", self.year, u8::from(self.month))
    }
}

impl FromStr for Month {
    type Err = MonthError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (year, month) = text.split_once('-').ok_or(MonthError)?;
        let digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
        if year.len() != 4 || month.len() != 2 || !digits(year) || !digits(month) {
            return Err(MonthError);
        }
        let month: u8 = month.parse().map_err(|_| MonthError)?;
        Ok(Self {
            year: year.parse().map_err(|_| MonthError)?,
            month: time::Month::try_from(month).map_err(|_| MonthError)?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Group {
    pub project: Option<RecordId>,
    pub month: Month,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArchivedRecord {
    pub id: RecordId,
    pub kind: String,
    pub project: Option<RecordId>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    pub author: Author,
    pub pinned: bool,
    pub frozen: bool,
    pub claude_session: Option<String>,
    pub current_version: VersionId,
    #[serde(with = "tag_fields")]
    pub tags: Vec<Tag>,
    pub refs: Vec<ArchivedRef>,
    pub links: Vec<ArchivedLink>,
    pub events: Vec<ArchivedEvent>,
    pub versions: Vec<ArchivedVersion>,
}

mod tag_fields {
    use crate::model::Tag;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    struct Fields {
        key: String,
        value: String,
    }

    pub(super) fn serialize<S: Serializer>(tags: &[Tag], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(tags.iter().map(|tag| Fields {
            key: tag.key.clone(),
            value: tag.value.clone(),
        }))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<Tag>, D::Error> {
        let fields = Vec::<Fields>::deserialize(deserializer)?;
        Ok(fields
            .into_iter()
            .map(|Fields { key, value }| Tag { key, value })
            .collect())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArchivedRef {
    #[serde(flatten)]
    pub reference: Reference,
    pub from_case: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArchivedLink {
    pub kind: String,
    pub to: RecordId,
    pub author: Author,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArchivedEvent {
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    pub author: Author,
    pub action: String,
    pub detail: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArchivedVersion {
    pub id: VersionId,
    pub record_id: RecordId,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attachment {
    pub record: RecordId,
    pub version: VersionId,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushedFile {
    pub path: String,
    pub subject: String,
    pub content_hash: Vec<u8>,
    pub blob: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveState {
    pub watched_since: OffsetDateTime,
    pub succeeded_at: Option<OffsetDateTime>,
    pub last_commit: Option<String>,
    pub failed_at: Option<OffsetDateTime>,
    pub last_error: Option<String>,
    pub leftovers: Leftovers,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Leftovers {
    pub skipped_attachments: u64,
    pub unknown_files: u64,
}

pub async fn try_lock(txn: &DatabaseTransaction) -> Result<bool, CoreError> {
    let row = txn
        .query_one_raw(sql(
            "SELECT pg_try_advisory_xact_lock($1)",
            vec![RUN_LOCK.into()],
        ))
        .await?
        .ok_or_else(|| DbErr::Custom("the lock query returned no row".into()))?;
    Ok(row.try_get_by_index(0)?)
}

pub async fn groups(db: &impl ConnectionTrait) -> Result<Vec<Group>, CoreError> {
    let rows = db
        .query_all_raw(sql(
            "SELECT DISTINCT project, date_trunc('month', created_at, 'UTC') FROM records",
            vec![],
        ))
        .await?;
    let mut groups = Vec::with_capacity(rows.len());
    for row in rows {
        let project: Option<Uuid> = row.try_get_by_index(0)?;
        groups.push(Group {
            project: project.map(Into::into),
            month: Month::of(row.try_get_by_index(1)?),
        });
    }
    groups.sort();
    Ok(groups)
}

pub async fn records(
    db: &DatabaseConnection,
    group: Group,
) -> Result<Vec<ArchivedRecord>, CoreError> {
    let txn = db
        .begin_with_config(
            Some(IsolationLevel::RepeatableRead),
            Some(AccessMode::ReadOnly),
        )
        .await?;
    let found = records::Entity::find()
        .from_raw_sql(in_group(
            group,
            &format!("SELECT r.* FROM records r WHERE {IN_GROUP} ORDER BY r.id"),
        ))
        .all(&txn)
        .await?;
    let mut tags = tags_of(&txn, group).await?;
    let mut refs = refs_of(&txn, group).await?;
    let mut links = links_of(&txn, group).await?;
    let mut events = events_of(&txn, group).await?;
    let mut versions = versions_of(&txn, group).await?;
    txn.commit().await?;
    let mut archived = Vec::with_capacity(found.len());
    for record in found {
        let id = RecordId::from(record.id);
        let current = record.current_version_id.ok_or(CoreError::NotFound(id))?;
        archived.push(ArchivedRecord {
            id,
            kind: record.kind,
            project: record.project.map(Into::into),
            created_at: record.created_at,
            author: author_of(record.author)?,
            pinned: record.pinned,
            frozen: record.frozen,
            claude_session: record.claude_session,
            current_version: current.into(),
            tags: tags.remove(&record.id).unwrap_or_default(),
            refs: refs.remove(&record.id).unwrap_or_default(),
            links: links.remove(&record.id).unwrap_or_default(),
            events: events.remove(&record.id).unwrap_or_default(),
            versions: versions.remove(&record.id).unwrap_or_default(),
        });
    }
    Ok(archived)
}

fn in_group(group: Group, text: &str) -> Statement {
    let (start, end) = group.month.range();
    sql(
        text,
        vec![
            group.project.map(Uuid::from).into(),
            start.into(),
            end.into(),
        ],
    )
}

async fn rows_of<E: EntityTrait>(
    conn: &impl ConnectionTrait,
    group: Group,
    table: &str,
    owner: &str,
    order: &str,
) -> Result<Vec<E::Model>, DbErr>
where
    E::Model: FromQueryResult + Send + Sync,
{
    let text = format!(
        "SELECT t.* FROM {table} t JOIN records r ON r.id = t.{owner} WHERE {IN_GROUP} ORDER BY {order}"
    );
    E::find()
        .from_raw_sql(in_group(group, &text))
        .all(conn)
        .await
}

async fn tags_of(
    conn: &impl ConnectionTrait,
    group: Group,
) -> Result<HashMap<Uuid, Vec<Tag>>, CoreError> {
    let order = r#"t.key COLLATE "C", t.value COLLATE "C""#;
    let rows =
        rows_of::<record_tags::Entity>(conn, group, "record_tags", "record_id", order).await?;
    let mut tags: HashMap<Uuid, Vec<Tag>> = HashMap::new();
    for row in rows {
        tags.entry(row.record_id).or_default().push(Tag {
            key: row.key,
            value: row.value,
        });
    }
    Ok(tags)
}

async fn refs_of(
    conn: &impl ConnectionTrait,
    group: Group,
) -> Result<HashMap<Uuid, Vec<ArchivedRef>>, CoreError> {
    let order = r#"t.kind COLLATE "C", t.value COLLATE "C""#;
    let rows =
        rows_of::<record_refs::Entity>(conn, group, "record_refs", "record_id", order).await?;
    let mut refs: HashMap<Uuid, Vec<ArchivedRef>> = HashMap::new();
    for row in rows {
        refs.entry(row.record_id).or_default().push(ArchivedRef {
            reference: Reference {
                kind: row.kind,
                value: row.value,
                extra: row.extra,
            },
            from_case: row.from_case,
        });
    }
    Ok(refs)
}

async fn links_of(
    conn: &impl ConnectionTrait,
    group: Group,
) -> Result<HashMap<Uuid, Vec<ArchivedLink>>, CoreError> {
    let order = "t.created_at, t.id";
    let rows = rows_of::<links::Entity>(conn, group, "links", "from_id", order).await?;
    let mut links: HashMap<Uuid, Vec<ArchivedLink>> = HashMap::new();
    for row in rows {
        links.entry(row.from_id).or_default().push(ArchivedLink {
            kind: row.kind,
            to: row.to_id.into(),
            author: author_of(row.author)?,
            created_at: row.created_at,
        });
    }
    Ok(links)
}

async fn events_of(
    conn: &impl ConnectionTrait,
    group: Group,
) -> Result<HashMap<Uuid, Vec<ArchivedEvent>>, CoreError> {
    let order = "t.at, t.id";
    let rows = rows_of::<events::Entity>(conn, group, "events", "record_id", order).await?;
    let mut events: HashMap<Uuid, Vec<ArchivedEvent>> = HashMap::new();
    for row in rows {
        events
            .entry(row.record_id)
            .or_default()
            .push(ArchivedEvent {
                at: row.at,
                author: author_of(row.author)?,
                action: row.action,
                detail: row.detail,
            });
    }
    Ok(events)
}

async fn versions_of(
    conn: &impl ConnectionTrait,
    group: Group,
) -> Result<HashMap<Uuid, Vec<ArchivedVersion>>, CoreError> {
    let order = "t.created_at, t.id";
    let rows =
        rows_of::<record_versions::Entity>(conn, group, "record_versions", "record_id", order)
            .await?;
    let mut versions: HashMap<Uuid, Vec<ArchivedVersion>> = HashMap::new();
    for row in rows {
        versions
            .entry(row.record_id)
            .or_default()
            .push(ArchivedVersion {
                id: row.id.into(),
                record_id: row.record_id.into(),
                created_at: row.created_at,
                author: author_of(row.author)?,
                path: row.path,
                name: row.name,
                title: row.title,
                status: row.status,
                type_name: row.type_name,
                body: row.body,
                data: row.data,
            });
    }
    Ok(versions)
}

pub async fn attachments(db: &impl ConnectionTrait) -> Result<Vec<Attachment>, CoreError> {
    let rows = db
        .query_all_raw(sql(
            "SELECT v.record_id, v.id, (v.data ->> 'size')::bigint FROM record_versions v JOIN records r ON r.id = v.record_id WHERE r.kind = 'file' AND v.data ->> 'key' = v.record_id::text || '/' || v.id::text ORDER BY v.id",
            vec![],
        ))
        .await?;
    let mut attachments = Vec::with_capacity(rows.len());
    for row in rows {
        let record: Uuid = row.try_get_by_index(0)?;
        let version: Uuid = row.try_get_by_index(1)?;
        let bytes: i64 = row.try_get_by_index(2)?;
        attachments.push(Attachment {
            record: record.into(),
            version: version.into(),
            bytes: u64::try_from(bytes).map_err(|error| DbErr::Type(error.to_string()))?,
        });
    }
    Ok(attachments)
}

pub async fn pushed_files(
    db: &impl ConnectionTrait,
) -> Result<HashMap<String, PushedFile>, CoreError> {
    let rows = db
        .query_all_raw(sql(
            "SELECT path, subject, content_hash, blob FROM archive_files",
            vec![],
        ))
        .await?;
    let mut files = HashMap::with_capacity(rows.len());
    for row in rows {
        let file = PushedFile {
            path: row.try_get_by_index(0)?,
            subject: row.try_get_by_index(1)?,
            content_hash: row.try_get_by_index(2)?,
            blob: row.try_get_by_index(3)?,
        };
        files.insert(file.path.clone(), file);
    }
    Ok(files)
}

pub async fn save_push(
    db: &DatabaseConnection,
    commit: Option<&str>,
    saved: &[PushedFile],
    removed: &[String],
    now: OffsetDateTime,
) -> Result<(), CoreError> {
    let paths: Vec<String> = saved.iter().map(|file| file.path.clone()).collect();
    let subjects: Vec<String> = saved.iter().map(|file| file.subject.clone()).collect();
    let hashes: Vec<Vec<u8>> = saved.iter().map(|file| file.content_hash.clone()).collect();
    let blobs: Vec<String> = saved.iter().map(|file| file.blob.clone()).collect();
    let txn = db.begin().await?;
    txn.execute_raw(sql(
        "INSERT INTO archive_files (path, subject, content_hash, blob, pushed_at)
         SELECT path, subject, content_hash, blob, $5
         FROM unnest($1::text[], $2::text[], $3::bytea[], $4::text[]) AS saved (path, subject, content_hash, blob)
         ON CONFLICT (path) DO UPDATE SET subject = excluded.subject, content_hash = excluded.content_hash, blob = excluded.blob, pushed_at = excluded.pushed_at",
        vec![
            paths.into(),
            subjects.into(),
            hashes.into(),
            blobs.into(),
            now.into(),
        ],
    ))
    .await?;
    txn.execute_raw(sql(
        "DELETE FROM archive_files WHERE path = ANY($1::text[])",
        vec![removed.to_vec().into()],
    ))
    .await?;
    txn.execute_raw(sql(
        "INSERT INTO archive_state (watched_since, last_commit) VALUES ($1, $2)
         ON CONFLICT (singleton) DO UPDATE SET last_commit = COALESCE(excluded.last_commit, archive_state.last_commit)",
        vec![now.into(), commit.map(str::to_string).into()],
    ))
    .await?;
    txn.commit().await?;
    Ok(())
}

pub async fn succeeded(
    db: &impl ConnectionTrait,
    leftovers: Leftovers,
    now: OffsetDateTime,
) -> Result<(), CoreError> {
    db.execute_raw(sql(
        "INSERT INTO archive_state (watched_since, succeeded_at, skipped_attachments, unknown_files) VALUES ($1, $1, $2, $3)
         ON CONFLICT (singleton) DO UPDATE SET succeeded_at = excluded.succeeded_at, skipped_attachments = excluded.skipped_attachments, unknown_files = excluded.unknown_files, failed_at = NULL, last_error = NULL",
        vec![
            now.into(),
            count(leftovers.skipped_attachments)?.into(),
            count(leftovers.unknown_files)?.into(),
        ],
    ))
    .await?;
    Ok(())
}

fn count(value: u64) -> Result<i64, DbErr> {
    i64::try_from(value).map_err(|error| DbErr::Type(error.to_string()))
}

pub async fn failed(
    db: &impl ConnectionTrait,
    error: &str,
    now: OffsetDateTime,
) -> Result<(), CoreError> {
    db.execute_raw(sql(
        "INSERT INTO archive_state (watched_since, failed_at, last_error) VALUES ($1, $1, $2)
         ON CONFLICT (singleton) DO UPDATE SET failed_at = COALESCE(archive_state.failed_at, excluded.failed_at), last_error = excluded.last_error",
        vec![now.into(), error.into()],
    ))
    .await?;
    Ok(())
}

pub async fn watch(db: &impl ConnectionTrait, now: OffsetDateTime) -> Result<(), CoreError> {
    db.execute_raw(sql(
        "INSERT INTO archive_state (watched_since) VALUES ($1) ON CONFLICT (singleton) DO NOTHING",
        vec![now.into()],
    ))
    .await?;
    Ok(())
}

fn counted(value: i64) -> Result<u64, DbErr> {
    u64::try_from(value).map_err(|error| DbErr::Type(error.to_string()))
}

pub async fn state(db: &impl ConnectionTrait) -> Result<Option<ArchiveState>, CoreError> {
    let row = db
        .query_one_raw(sql(
            "SELECT watched_since, succeeded_at, last_commit, failed_at, last_error, skipped_attachments, unknown_files FROM archive_state",
            vec![],
        ))
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(ArchiveState {
        watched_since: row.try_get_by_index(0)?,
        succeeded_at: row.try_get_by_index(1)?,
        last_commit: row.try_get_by_index(2)?,
        failed_at: row.try_get_by_index(3)?,
        last_error: row.try_get_by_index(4)?,
        leftovers: Leftovers {
            skipped_attachments: counted(row.try_get_by_index(5)?)?,
            unknown_files: counted(row.try_get_by_index(6)?)?,
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    #[test]
    fn month_prints_and_parses() {
        let month: Month = "2026-02".parse().unwrap();

        assert_eq!(month, Month::of(datetime!(2026-03-01 01:00 +3)));
        assert_eq!(month.to_string(), "2026-02");
        for text in ["2026-13", "2026-2", "+026-02", "2026"] {
            assert_eq!(text.parse::<Month>(), Err(MonthError), "{text}");
        }
    }

    #[test]
    fn month_range_covers_december() {
        let month = Month {
            year: 2026,
            month: time::Month::December,
        };

        assert_eq!(
            month.range(),
            (
                datetime!(2026-12-01 00:00 UTC),
                datetime!(2027-01-01 00:00 UTC)
            )
        );
    }
}
