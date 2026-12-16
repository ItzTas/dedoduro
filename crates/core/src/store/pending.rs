use super::delete::{self, label, title_of};
use super::{CallContext, CoreError, Store, Writer, find_record, lock_record, set, sql, to_json};
use crate::entity::{pending_actions, tokens};
use crate::ids::{PendingId, RecordId};
use crate::model::Author;
use crate::pending::{Action, Approver, LIFETIME, Outcome, Pending, PendingState};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseTransaction, DbErr,
    EntityTrait, QueryFilter, QuerySelect, TransactionTrait,
};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

const DECLINED: &str = "declined";

#[derive(Serialize, Deserialize)]
struct Stored {
    action: Action,
    author: Author,
}

fn stored(row: &pending_actions::Model) -> Result<Stored, CoreError> {
    serde_json::from_value(row.action.clone())
        .map_err(|error| DbErr::Json(error.to_string()).into())
}

fn view(row: &pending_actions::Model, action: Action) -> Pending {
    Pending {
        id: row.id.into(),
        action,
        summary: row.summary.clone(),
        requested_by: row.requested_by.map(Into::into),
        created_at: row.created_at,
        expires_at: row.expires_at,
    }
}

fn state(row: &pending_actions::Model, now: OffsetDateTime) -> PendingState {
    match row.outcome.as_deref() {
        Some(DECLINED) => PendingState::Declined,
        Some(summary) => PendingState::Done(Outcome {
            summary: summary.to_string(),
        }),
        None if now >= row.expires_at => PendingState::Expired,
        None => PendingState::Waiting,
    }
}

async fn named<C: ConnectionTrait>(conn: &C, id: RecordId) -> Result<(bool, String), CoreError> {
    let record = find_record(conn, id).await?;
    let title = title_of(conn, id).await?;
    Ok((record.frozen, label(&record.kind, title.as_deref(), id)))
}

async fn summary<C: ConnectionTrait>(conn: &C, action: &Action) -> Result<String, CoreError> {
    match action {
        Action::Delete { record } => Ok(delete::plan(conn, *record).await?.describe("deletes")),
        Action::Unfreeze { record } => {
            let (frozen, name) = named(conn, *record).await?;
            if !frozen {
                return Err(CoreError::InvalidArgument(format!(
                    "record {record} is not frozen"
                )));
            }
            Ok(format!("unfreezes {name}"))
        }
        Action::RevokeToken { label } => {
            let active = tokens::Entity::find()
                .filter(tokens::Column::Label.eq(label.as_str()))
                .filter(tokens::Column::RevokedAt.is_null())
                .one(conn)
                .await?;
            if active.is_none() {
                return Err(CoreError::InvalidArgument(format!(
                    "no active token is labelled {label}"
                )));
            }
            Ok(format!("revokes the token labelled \"{label}\""))
        }
    }
}

async fn run(writer: &mut Writer, action: Action) -> Result<String, CoreError> {
    match action {
        Action::Delete { record } => Ok(delete::delete(writer, record).await?.describe("deleted")),
        Action::Unfreeze { record } => {
            let locked = lock_record(&writer.txn, record).await?;
            set::flag(writer, &locked, "frozen", locked.frozen, false).await?;
            let (_, name) = named(&writer.txn, record).await?;
            Ok(format!("unfroze {name}"))
        }
        Action::RevokeToken { label } => {
            let revoked = writer
                .txn
                .execute_raw(sql(
                    "UPDATE tokens SET revoked_at = $2 WHERE label = $1 AND revoked_at IS NULL",
                    vec![label.clone().into(), writer.now.into()],
                ))
                .await?;
            if revoked.rows_affected() == 0 {
                return Err(CoreError::InvalidArgument(format!(
                    "no active token is labelled {label}"
                )));
            }
            Ok(format!("revoked the token labelled \"{label}\""))
        }
    }
}

async fn waiting(
    txn: &DatabaseTransaction,
    id: PendingId,
    now: OffsetDateTime,
) -> Result<pending_actions::Model, CoreError> {
    let row = pending_actions::Entity::find_by_id(Uuid::from(id))
        .lock_exclusive()
        .one(txn)
        .await?
        .ok_or(CoreError::PendingNotFound(id))?;
    match state(&row, now) {
        PendingState::Waiting => Ok(row),
        PendingState::Expired => Err(CoreError::PendingExpired(id)),
        PendingState::Done(_) | PendingState::Declined => Err(CoreError::PendingDecided(id)),
    }
}

async fn decide(
    txn: &DatabaseTransaction,
    id: PendingId,
    now: OffsetDateTime,
    outcome: &str,
) -> Result<(), CoreError> {
    txn.execute_raw(sql(
        "UPDATE pending_actions SET decided_at = $2, outcome = $3 WHERE id = $1",
        vec![Uuid::from(id).into(), now.into(), outcome.into()],
    ))
    .await?;
    Ok(())
}

impl Store {
    pub async fn request(&self, ctx: &CallContext, action: Action) -> Result<Pending, CoreError> {
        let summary = summary(&self.db, &action).await?;
        let now = (self.clock)();
        let row = pending_actions::ActiveModel {
            id: Set(Uuid::from(PendingId::new())),
            action: Set(to_json(&Stored {
                action: action.clone(),
                author: ctx.author.clone(),
            })?),
            summary: Set(summary),
            requested_by: Set(Some(ctx.author.token.into())),
            created_at: Set(now),
            expires_at: Set(now + LIFETIME),
            decided_at: Set(None),
            outcome: Set(None),
        }
        .insert(&self.db)
        .await?;
        Ok(view(&row, action))
    }

    pub async fn approve(&self, id: PendingId, by: Approver) -> Result<Outcome, CoreError> {
        let txn = self.db.begin().await?;
        let row = waiting(&txn, id, (self.clock)()).await?;
        let Stored { action, author } = stored(&row)?;
        let mut writer = self.writer_in(txn, &author).await?;
        let summary = run(&mut writer, action).await?;
        if let Approver::Passkey(passkey) = by {
            writer
                .txn
                .execute_raw(sql(
                    "UPDATE passkeys SET last_used_at = $2 WHERE id = $1",
                    vec![passkey.into(), writer.now.into()],
                ))
                .await?;
        }
        decide(&writer.txn, id, writer.now, &summary).await?;
        writer.commit().await?;
        Ok(Outcome { summary })
    }

    pub async fn decline(&self, id: PendingId) -> Result<(), CoreError> {
        let txn = self.db.begin().await?;
        let now = (self.clock)();
        waiting(&txn, id, now).await?;
        decide(&txn, id, now, DECLINED).await?;
        txn.commit().await?;
        Ok(())
    }

    pub async fn pending(&self, id: PendingId) -> Result<(Pending, PendingState), CoreError> {
        let row = pending_actions::Entity::find_by_id(Uuid::from(id))
            .one(&self.db)
            .await?
            .ok_or(CoreError::PendingNotFound(id))?;
        let Stored { action, .. } = stored(&row)?;
        Ok((view(&row, action), state(&row, (self.clock)())))
    }

    pub async fn pending_status(&self, id: PendingId) -> Result<PendingState, CoreError> {
        Ok(self.pending(id).await?.1)
    }
}
