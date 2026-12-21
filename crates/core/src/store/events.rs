use super::{CoreError, HistoryEntry, Store, Writer, author_of, find_record, sql};
use crate::entity::{events, record_versions};
use crate::ids::{EventId, RecordId, VersionId};
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter};
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

pub(super) fn stamp(at: OffsetDateTime) -> Result<String, CoreError> {
    at.format(&Rfc3339)
        .map_err(|error| sea_orm::DbErr::Json(error.to_string()).into())
}

pub(super) async fn record(
    writer: &Writer,
    record: RecordId,
    action: &str,
    old: Value,
) -> Result<(), CoreError> {
    record_detail(writer, record, action, json!({ "old": old })).await
}

pub(super) async fn record_detail(
    writer: &Writer,
    record: RecordId,
    action: &str,
    detail: Value,
) -> Result<(), CoreError> {
    writer
        .txn
        .execute_raw(sql(
            "INSERT INTO events (id, record_id, at, author, action, detail) VALUES ($1, $2, $3, $4, $5, $6)",
            vec![
                Uuid::from(EventId::new()).into(),
                Uuid::from(record).into(),
                writer.now.into(),
                writer.author.clone().into(),
                action.into(),
                detail.into(),
            ],
        ))
        .await?;
    Ok(())
}

impl Store {
    pub async fn history(&self, id: RecordId) -> Result<Vec<HistoryEntry>, CoreError> {
        find_record(&self.db, id).await?;
        let versions = record_versions::Entity::find()
            .filter(record_versions::Column::RecordId.eq(Uuid::from(id)))
            .all(&self.db)
            .await?;
        let events = events::Entity::find()
            .filter(events::Column::RecordId.eq(Uuid::from(id)))
            .all(&self.db)
            .await?;
        let mut entries = Vec::with_capacity(versions.len() + events.len());
        for version in versions {
            entries.push((
                version.created_at,
                version.id,
                HistoryEntry::Version {
                    id: VersionId::from(version.id),
                    at: version.created_at,
                    author: author_of(version.author)?,
                    path: version.path,
                    name: version.name,
                    title: version.title,
                    status: version.status,
                    type_name: version.type_name,
                },
            ));
        }
        for event in events {
            entries.push((
                event.at,
                event.id,
                HistoryEntry::Event {
                    id: EventId::from(event.id),
                    at: event.at,
                    author: author_of(event.author)?,
                    action: event.action,
                    detail: event.detail,
                },
            ));
        }
        entries.sort_by_key(|(at, id, _)| (*at, *id));
        Ok(entries.into_iter().map(|(_, _, entry)| entry).collect())
    }
}
