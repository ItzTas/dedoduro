use super::{CallContext, CoreError, LinkChange, Store, Writer, events, find_record, sql};
use crate::entity::link_kinds;
use crate::errors;
use crate::ids::{LinkId, RecordId};
use crate::model::Reference;
use sea_orm::{ConnectionTrait, EntityTrait};
use serde_json::json;
use uuid::Uuid;

impl Store {
    pub async fn link(&self, ctx: &CallContext, change: LinkChange) -> Result<(), CoreError> {
        let mut writer = self.writer(ctx).await?;
        match change {
            LinkChange::Add { from, to, kind } => insert_link(&mut writer, from, to, &kind).await?,
            LinkChange::Remove { from, to, kind } => {
                remove_link(&mut writer, from, to, &kind).await?
            }
        }
        writer.commit().await?;
        Ok(())
    }
}

async fn link_kind(writer: &Writer, kind: &str) -> Result<link_kinds::Model, CoreError> {
    link_kinds::Entity::find_by_id(kind)
        .one(&writer.txn)
        .await?
        .ok_or_else(|| CoreError::UnknownLinkKind(kind.to_string()))
}

fn allows(kinds: Option<&Vec<String>>, kind: &str) -> bool {
    kinds.is_none_or(|kinds| kinds.iter().any(|allowed| allowed == kind))
}

async fn refuse_second_target(
    writer: &Writer,
    comment: RecordId,
    to: RecordId,
) -> Result<(), CoreError> {
    let other = writer
        .txn
        .query_one_raw(sql(
            "SELECT to_id FROM links WHERE from_id = $1 AND kind = 'comments_on' AND to_id <> $2",
            vec![Uuid::from(comment).into(), Uuid::from(to).into()],
        ))
        .await?;
    let Some(other) = other else {
        return Ok(());
    };
    let target: Uuid = other.try_get_by_index(0)?;
    Err(CoreError::InvalidArgument(format!(
        "comment {comment} already comments on {target}; a comment comments on one record"
    )))
}

pub(super) async fn insert_link(
    writer: &mut Writer,
    from: RecordId,
    to: RecordId,
    kind: &str,
) -> Result<(), CoreError> {
    let definition = link_kind(writer, kind).await?;
    let from_kind = find_record(&writer.txn, from).await?.kind;
    let to_kind = find_record(&writer.txn, to).await?.kind;
    if !allows(definition.from_kinds.as_ref(), &from_kind)
        || !allows(definition.to_kinds.as_ref(), &to_kind)
    {
        return Err(CoreError::LinkDirection {
            kind: kind.to_string(),
            from: from_kind,
            to: to_kind,
        });
    }
    if kind == "comments_on" {
        refuse_second_target(writer, from, to).await?;
    }
    writer
        .txn
        .execute_raw(sql(
            "INSERT INTO links (id, from_id, to_id, kind, author, created_at) VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (from_id, to_id, kind) DO NOTHING",
            vec![
                Uuid::from(LinkId::new()).into(),
                Uuid::from(from).into(),
                Uuid::from(to).into(),
                kind.into(),
                writer.author.clone().into(),
                writer.now.into(),
            ],
        ))
        .await?;
    if kind == "solves" {
        errors::refresh_status(writer, to).await?;
    }
    Ok(())
}

pub(super) async fn refresh_solved_errors(
    writer: &mut Writer,
    solution: RecordId,
) -> Result<(), CoreError> {
    let rows = writer
        .txn
        .query_all_raw(sql(
            "SELECT to_id FROM links WHERE from_id = $1 AND kind = 'solves'",
            vec![Uuid::from(solution).into()],
        ))
        .await?;
    for row in rows {
        let error: Uuid = row.try_get_by_index(0)?;
        errors::refresh_status(writer, error.into()).await?;
    }
    Ok(())
}

async fn remove_link(
    writer: &mut Writer,
    from: RecordId,
    to: RecordId,
    kind: &str,
) -> Result<(), CoreError> {
    link_kind(writer, kind).await?;
    let removed = writer
        .txn
        .query_one_raw(sql(
            "DELETE FROM links WHERE from_id = $1 AND to_id = $2 AND kind = $3 RETURNING author, created_at",
            vec![Uuid::from(from).into(), Uuid::from(to).into(), kind.into()],
        ))
        .await?;
    let Some(removed) = removed else {
        return Ok(());
    };
    let author: serde_json::Value = removed.try_get_by_index(0)?;
    let created_at: time::OffsetDateTime = removed.try_get_by_index(1)?;
    let old = json!({
        "kind": kind,
        "to": to,
        "author": author,
        "created_at": events::stamp(created_at)?,
    });
    events::record(writer, from, "unlink", old).await?;
    if kind == "solves" {
        errors::refresh_status(writer, to).await?;
    }
    Ok(())
}

fn refuse_home_path(reference: &Reference) -> Result<(), CoreError> {
    if reference.kind != "path" {
        return Ok(());
    }
    let Some(inside_home) = ["/home/", "/Users/"]
        .into_iter()
        .find_map(|home| reference.value.strip_prefix(home))
    else {
        return Ok(());
    };
    let tilde = match inside_home.split_once('/') {
        Some((_, rest)) if !rest.is_empty() => format!("~/{rest}"),
        _ => "~".to_string(),
    };
    Err(CoreError::InvalidArgument(format!(
        "path ref {} is inside a home folder; write it as {tilde}, the form the dedoduro hook sends the folder in",
        reference.value
    )))
}

pub(super) async fn insert_reference(
    writer: &Writer,
    record: Uuid,
    reference: &Reference,
) -> Result<(), CoreError> {
    refuse_home_path(reference)?;
    writer
        .txn
        .execute_raw(sql(
            "INSERT INTO record_refs (record_id, kind, value, extra, from_case) VALUES ($1, $2, $3, $4, false)
             ON CONFLICT (record_id, kind, value) DO UPDATE SET extra = excluded.extra, from_case = false",
            vec![
                record.into(),
                reference.kind.clone().into(),
                reference.value.clone().into(),
                reference.extra.clone().into(),
            ],
        ))
        .await?;
    Ok(())
}
