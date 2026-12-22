use super::{CoreError, Store, Writer, find_record, sql};
use crate::entity::records;
use crate::errors;
use crate::files;
use crate::ids::RecordId;
use sea_orm::{ConnectionTrait, DatabaseTransaction};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use uuid::Uuid;

const MEMBERS: &str = "WITH s AS (SELECT jsonb_array_elements_text($1::jsonb)::uuid AS id)";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletePlan {
    pub record: RecordId,
    pub kind: String,
    pub title: Option<String>,
    pub counts: BTreeMap<String, u64>,
    pub versions: u64,
    pub events: u64,
    pub frozen: u64,
    pub reopens: u64,
    scope: Scope,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Scope {
    ids: Vec<Uuid>,
    frozen: Vec<Uuid>,
    reopened: Vec<Uuid>,
}

impl DeletePlan {
    pub(crate) fn scope(&self) -> &Scope {
        &self.scope
    }

    pub(crate) fn summary(&self) -> String {
        self.describe("deletes", "reopens")
    }

    pub(crate) fn outcome(&self) -> String {
        self.describe("deleted", "reopened")
    }

    fn describe(&self, deletes: &str, reopens: &str) -> String {
        let mut text = format!(
            "{deletes} {}",
            label(&self.kind, self.title.as_deref(), self.record)
        );
        let parts: Vec<String> = self
            .counts
            .iter()
            .map(|(kind, count)| quantity(*count, &noun(kind)))
            .collect();
        if !parts.is_empty() {
            text.push_str(&format!(": {}", parts.join(", ")));
        }
        let frozen = match (self.frozen, parts.is_empty()) {
            (0, _) => String::new(),
            (_, true) => ", which is frozen".to_string(),
            (count, false) => format!(", {count} of them frozen"),
        };
        text.push_str(&frozen);
        if self.reopens > 0 {
            text.push_str(&format!("; {reopens} {}", quantity(self.reopens, "error")));
        }
        text
    }
}

pub(crate) fn label(kind: &str, title: Option<&str>, id: RecordId) -> String {
    match title {
        Some(title) => format!("{kind} \"{title}\" ({id})"),
        None => format!("{kind} ({id})"),
    }
}

fn noun(kind: &str) -> String {
    if kind == "file" {
        return "attachment".to_string();
    }
    kind.replace('_', " ")
}

fn quantity(count: u64, noun: &str) -> String {
    if count == 1 {
        return format!("1 {noun}");
    }
    format!("{count} {noun}s")
}

fn members(ids: &[Uuid]) -> sea_orm::Value {
    json!(ids).into()
}

fn size(items: &[Uuid]) -> u64 {
    u64::try_from(items.len()).unwrap_or(u64::MAX)
}

fn count(value: i64) -> u64 {
    u64::try_from(value).unwrap_or_default()
}

pub(crate) async fn title_of<C: ConnectionTrait>(
    conn: &C,
    id: RecordId,
) -> Result<Option<String>, CoreError> {
    let row = conn
        .query_one_raw(sql(
            "SELECT COALESCE(c.title, c.name, NULLIF(split_part(v.body, E'\\n', 1), ''))
             FROM records r
             JOIN record_versions v ON v.id = r.current_version_id
             LEFT JOIN record_current c ON c.record_id = r.id
             WHERE r.id = $1",
            vec![Uuid::from(id).into()],
        ))
        .await?;
    match row {
        Some(row) => Ok(row.try_get_by_index(0)?),
        None => Ok(None),
    }
}

async fn column<C: ConnectionTrait>(
    conn: &C,
    query: &str,
    values: Vec<sea_orm::Value>,
) -> Result<Vec<Uuid>, CoreError> {
    let rows = conn.query_all_raw(sql(query, values)).await?;
    let mut found = Vec::with_capacity(rows.len());
    for row in rows {
        found.push(row.try_get_by_index(0)?);
    }
    Ok(found)
}

async fn closure<C: ConnectionTrait>(
    conn: &C,
    root: &records::Model,
) -> Result<Vec<Uuid>, CoreError> {
    let mut found = vec![root.id];
    if root.kind == "project" {
        found.extend(
            column(
                conn,
                "SELECT id FROM records WHERE project = $1 ORDER BY id",
                vec![root.id.into()],
            )
            .await?,
        );
    }
    let step = format!(
        "{MEMBERS}
         SELECT DISTINCT l.from_id FROM links l
         WHERE l.to_id IN (SELECT id FROM s) AND l.from_id NOT IN (SELECT id FROM s)
           AND (l.kind IN ('comments_on', 'reminds_about')
             OR (l.kind = 'attached_to' AND NOT EXISTS (
                   SELECT 1 FROM links o
                   WHERE o.from_id = l.from_id AND o.kind = 'attached_to'
                     AND o.to_id NOT IN (SELECT id FROM s))))
         ORDER BY l.from_id"
    );
    loop {
        let more = column(conn, &step, vec![members(&found)]).await?;
        if more.is_empty() {
            return Ok(found);
        }
        found.extend(more);
    }
}

const REOPENED: &str = "SELECT DISTINCT l.to_id FROM links l
     JOIN records e ON e.id = l.to_id
     JOIN record_current c ON c.record_id = l.to_id
     WHERE l.kind = 'solves' AND l.from_id IN (SELECT id FROM s) AND l.to_id NOT IN (SELECT id FROM s)
       AND NOT e.frozen AND c.status = 'solved'
       AND NOT EXISTS (
         SELECT 1 FROM links o JOIN record_current w ON w.record_id = o.from_id
         WHERE o.to_id = l.to_id AND o.kind = 'solves' AND w.status = 'works'
           AND o.from_id NOT IN (SELECT id FROM s))
     ORDER BY l.to_id";

pub(crate) async fn plan<C: ConnectionTrait>(
    conn: &C,
    id: RecordId,
) -> Result<DeletePlan, CoreError> {
    let root = find_record(conn, id).await?;
    let mut ids = closure(conn, &root).await?;
    ids.sort_unstable();
    let mut counts = BTreeMap::new();
    let mut frozen = Vec::new();
    let rows = conn
        .query_all_raw(sql(
            &format!(
                "{MEMBERS} SELECT r.id, r.kind, r.frozen FROM records r JOIN s ON s.id = r.id ORDER BY r.id"
            ),
            vec![members(&ids)],
        ))
        .await?;
    for row in rows {
        let member: Uuid = row.try_get_by_index(0)?;
        let kind: String = row.try_get_by_index(1)?;
        let is_frozen: bool = row.try_get_by_index(2)?;
        if is_frozen {
            frozen.push(member);
        }
        if member != root.id {
            *counts.entry(kind).or_insert(0) += 1;
        }
    }
    let reopened = column(conn, &format!("{MEMBERS} {REOPENED}"), vec![members(&ids)]).await?;
    let totals = conn
        .query_one_raw(sql(
            &format!(
                "{MEMBERS} SELECT
                   (SELECT count(*) FROM record_versions WHERE record_id IN (SELECT id FROM s)),
                   (SELECT count(*) FROM events WHERE record_id IN (SELECT id FROM s))"
            ),
            vec![members(&ids)],
        ))
        .await?
        .ok_or(CoreError::NotFound(id))?;
    Ok(DeletePlan {
        record: id,
        kind: root.kind,
        title: title_of(conn, id).await?,
        counts,
        versions: count(totals.try_get_by_index(0)?),
        events: count(totals.try_get_by_index(1)?),
        frozen: size(&frozen),
        reopens: size(&reopened),
        scope: Scope {
            ids,
            frozen,
            reopened,
        },
    })
}

pub(super) async fn lock(txn: &DatabaseTransaction, scope: &Scope) -> Result<(), CoreError> {
    txn.query_all_raw(sql(
        &format!(
            "{MEMBERS} SELECT r.id FROM records r JOIN s ON s.id = r.id ORDER BY r.id FOR UPDATE OF r"
        ),
        vec![members(&scope.ids)],
    ))
    .await?;
    Ok(())
}

pub(super) async fn delete(writer: &mut Writer, plan: &DeletePlan) -> Result<(), CoreError> {
    let prefixes = column(
        &writer.txn,
        &format!(
            "{MEMBERS} SELECT r.id FROM records r JOIN s ON s.id = r.id WHERE r.kind = 'file'"
        ),
        vec![members(&plan.scope.ids)],
    )
    .await?;
    let prefixes: Vec<String> = prefixes
        .into_iter()
        .map(|record| files::record_prefix(record.into()))
        .collect();
    files::queue_deletion(&writer.txn, &prefixes).await?;
    for statement in [
        "DELETE FROM statuses WHERE project IN (SELECT id FROM s)",
        "DELETE FROM type_rules WHERE project IN (SELECT id FROM s)",
        "DELETE FROM uploads WHERE record_id IN (SELECT id FROM s)",
        "DELETE FROM records WHERE id IN (SELECT id FROM s)",
    ] {
        writer
            .txn
            .execute_raw(sql(
                &format!("{MEMBERS} {statement}"),
                vec![members(&plan.scope.ids)],
            ))
            .await?;
    }
    for error in &plan.scope.reopened {
        errors::refresh_status(writer, (*error).into()).await?;
    }
    Ok(())
}

impl Store {
    pub async fn plan_delete(&self, id: RecordId) -> Result<DeletePlan, CoreError> {
        plan(&self.db, id).await
    }
}
