use super::{
    CallContext, CoreError, SetChange, Store, Writer, events, links, lock_record, name_taken,
    resolve_project, sql, to_json, write,
};
use crate::entity::{record_current, record_refs, record_tags, records};
use crate::ids::RecordId;
use crate::model::{ProjectArg, Reference, Tag};
use sea_orm::{
    ColumnTrait, ConnectionTrait, EntityTrait, FromQueryResult, QueryFilter, QueryOrder,
};
use serde_json::json;
use uuid::Uuid;

impl Store {
    pub async fn set(
        &self,
        ctx: &CallContext,
        id: RecordId,
        mut changes: Vec<SetChange>,
    ) -> Result<(), CoreError> {
        changes.sort_by_key(|change| matches!(change, SetChange::Freeze));
        let mut writer = self.writer(ctx).await?;
        let record = lock_record(&writer.txn, id).await?;
        for change in changes {
            match change {
                SetChange::Pin(pinned) => {
                    flag(&writer, &record, "pinned", record.pinned, pinned).await?
                }
                SetChange::Freeze => flag(&writer, &record, "frozen", record.frozen, true).await?,
                SetChange::Tags { add, remove } => {
                    refuse_frozen(&record)?;
                    tags(&mut writer, id, &add, &remove).await?;
                }
                SetChange::Refs { add, remove } => {
                    refuse_frozen(&record)?;
                    refs(&mut writer, id, &add, &remove).await?;
                }
                SetChange::Project(arg) => project(&writer, ctx, &record, &arg).await?,
            }
        }
        writer.commit().await?;
        Ok(())
    }
}

fn refuse_frozen(record: &records::Model) -> Result<(), CoreError> {
    if record.frozen {
        return Err(CoreError::Frozen(record.id.into()));
    }
    Ok(())
}

pub(super) async fn flag(
    writer: &Writer,
    record: &records::Model,
    column: &str,
    old: bool,
    new: bool,
) -> Result<(), CoreError> {
    if old == new {
        return Ok(());
    }
    for (table, key) in [("records", "id"), ("record_current", "record_id")] {
        writer
            .txn
            .execute_raw(sql(
                &format!("UPDATE {table} SET {column} = $2 WHERE {key} = $1"),
                vec![record.id.into(), new.into()],
            ))
            .await?;
    }
    let action = if column == "pinned" { "pin" } else { "freeze" };
    events::record(writer, record.id.into(), action, json!(old)).await
}

async fn current_tags(writer: &Writer, id: RecordId) -> Result<Vec<Tag>, CoreError> {
    let rows = record_tags::Entity::find()
        .filter(record_tags::Column::RecordId.eq(Uuid::from(id)))
        .order_by_asc(record_tags::Column::Key)
        .order_by_asc(record_tags::Column::Value)
        .all(&writer.txn)
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| Tag {
            key: row.key,
            value: row.value,
        })
        .collect())
}

async fn tags(
    writer: &mut Writer,
    id: RecordId,
    add: &[Tag],
    remove: &[Tag],
) -> Result<(), CoreError> {
    let old = current_tags(writer, id).await?;
    for tag in remove {
        let tag = writer.tag(tag);
        writer
            .txn
            .execute_raw(sql(
                "DELETE FROM record_tags WHERE record_id = $1 AND key = $2 AND value = $3",
                vec![Uuid::from(id).into(), tag.key.into(), tag.value.into()],
            ))
            .await?;
    }
    for tag in add {
        let tag = writer.tag(tag);
        writer
            .txn
            .execute_raw(sql(
                "INSERT INTO record_tags (record_id, key, value) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
                vec![Uuid::from(id).into(), tag.key.into(), tag.value.into()],
            ))
            .await?;
    }
    if current_tags(writer, id).await? == old {
        return Ok(());
    }
    events::record(writer, id, "tags", to_json(&old)?).await
}

async fn current_refs(writer: &Writer, id: RecordId) -> Result<Vec<Reference>, CoreError> {
    let rows = record_refs::Entity::find()
        .filter(record_refs::Column::RecordId.eq(Uuid::from(id)))
        .filter(record_refs::Column::FromCase.eq(false))
        .order_by_asc(record_refs::Column::Kind)
        .order_by_asc(record_refs::Column::Value)
        .all(&writer.txn)
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| Reference {
            kind: row.kind,
            value: row.value,
            extra: row.extra,
        })
        .collect())
}

async fn refs(
    writer: &mut Writer,
    id: RecordId,
    add: &[Reference],
    remove: &[Reference],
) -> Result<(), CoreError> {
    let old = current_refs(writer, id).await?;
    for reference in remove {
        let reference = writer.reference(reference);
        writer
            .txn
            .execute_raw(sql(
                "DELETE FROM record_refs WHERE record_id = $1 AND kind = $2 AND value = $3 AND NOT from_case",
                vec![
                    Uuid::from(id).into(),
                    reference.kind.into(),
                    reference.value.into(),
                ],
            ))
            .await?;
    }
    for reference in add {
        let reference = writer.reference(reference);
        links::insert_reference(writer, id.into(), &reference).await?;
    }
    if current_refs(writer, id).await? == old {
        return Ok(());
    }
    events::record(writer, id, "refs", to_json(&old)?).await
}

async fn project(
    writer: &Writer,
    ctx: &CallContext,
    record: &records::Model,
    arg: &ProjectArg,
) -> Result<(), CoreError> {
    if record.kind == "project" {
        return Err(CoreError::InvalidArgument(
            "a project does not belong to another project".to_string(),
        ));
    }
    if record.kind == "comment" {
        return Err(CoreError::InvalidArgument(
            "a comment stays in the project of the record it comments on".to_string(),
        ));
    }
    let target = resolve_project(&writer.txn, ctx, arg).await?;
    if target == record.project {
        return Ok(());
    }
    move_to(writer, record, target).await?;
    let comments = records::Model::find_by_statement(sql(
        "WITH RECURSIVE tree AS (
           SELECT from_id FROM links WHERE to_id = $1 AND kind = 'comments_on'
           UNION
           SELECT l.from_id FROM links l JOIN tree t ON l.to_id = t.from_id WHERE l.kind = 'comments_on'
         )
         SELECT r.* FROM records r JOIN tree ON tree.from_id = r.id ORDER BY r.id FOR UPDATE OF r",
        vec![record.id.into()],
    ))
    .all(&writer.txn)
    .await?;
    for comment in comments {
        move_to(writer, &comment, target).await?;
    }
    Ok(())
}

async fn move_to(
    writer: &Writer,
    record: &records::Model,
    target: Option<Uuid>,
) -> Result<(), CoreError> {
    let current = record_current::Entity::find_by_id(record.id)
        .one(&writer.txn)
        .await?
        .ok_or(CoreError::NotFound(record.id.into()))?;
    let category = match current.status.as_deref() {
        Some(status) => write::status_category(&writer.txn, &record.kind, target, status).await?,
        None => current.category,
    };
    writer
        .txn
        .execute_raw(sql(
            "UPDATE records SET project = $2 WHERE id = $1",
            vec![record.id.into(), target.into()],
        ))
        .await?;
    writer
        .txn
        .execute_raw(sql(
            "UPDATE record_current SET project = $2, category = $3::status_category WHERE record_id = $1",
            vec![record.id.into(), target.into(), category.into()],
        ))
        .await
        .map_err(|error| {
            name_taken(
                error,
                current.path.as_deref(),
                current.name.as_deref(),
                None,
            )
        })?;
    events::record(writer, record.id.into(), "project", json!(record.project)).await
}
