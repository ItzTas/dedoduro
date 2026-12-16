use super::delete::{self, Scope, label, title_of};
use super::{CallContext, CoreError, Store, Writer, find_record, lock_record, set, sql, to_json};
use crate::entity::{pending_actions, tokens};
use crate::ids::{PendingId, RecordId, TokenId};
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
const CHANGED: &str = "changed";

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Planned {
    Delete { record: RecordId, scope: Scope },
    Unfreeze { record: RecordId },
    RevokeToken { label: String, token: TokenId },
}

impl Planned {
    fn action(&self) -> Action {
        match self {
            Self::Delete { record, .. } => Action::Delete { record: *record },
            Self::Unfreeze { record } => Action::Unfreeze { record: *record },
            Self::RevokeToken { label, .. } => Action::RevokeToken {
                label: label.clone(),
            },
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Stored {
    planned: Planned,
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
        Some(CHANGED) => PendingState::Changed,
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

async fn prepare<C: ConnectionTrait>(
    conn: &C,
    action: &Action,
) -> Result<(String, Planned), CoreError> {
    match action {
        Action::Delete { record } => {
            let plan = delete::plan(conn, *record).await?;
            Ok((
                plan.summary(),
                Planned::Delete {
                    record: *record,
                    scope: plan.scope().clone(),
                },
            ))
        }
        Action::Unfreeze { record } => {
            let (frozen, name) = named(conn, *record).await?;
            if !frozen {
                return Err(CoreError::InvalidArgument(format!(
                    "record {record} is not frozen"
                )));
            }
            Ok((
                format!("unfreezes {name}"),
                Planned::Unfreeze { record: *record },
            ))
        }
        Action::RevokeToken { label } => {
            let active = tokens::Entity::find()
                .filter(tokens::Column::Label.eq(label.as_str()))
                .filter(tokens::Column::RevokedAt.is_null())
                .one(conn)
                .await?;
            let Some(active) = active else {
                return Err(CoreError::InvalidArgument(format!(
                    "no active token is labelled {label}"
                )));
            };
            Ok((
                format!("revokes the token labelled \"{label}\""),
                Planned::RevokeToken {
                    label: label.clone(),
                    token: active.id.into(),
                },
            ))
        }
    }
}

fn present<T>(result: Result<T, CoreError>) -> Result<Option<T>, CoreError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(CoreError::NotFound(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

async fn run(writer: &mut Writer, planned: Planned) -> Result<Option<String>, CoreError> {
    match planned {
        Planned::Delete { record, scope } => {
            delete::lock(&writer.txn, &scope).await?;
            let Some(plan) = present(delete::plan(&writer.txn, record).await)? else {
                return Ok(None);
            };
            if *plan.scope() != scope {
                return Ok(None);
            }
            delete::delete(writer, &plan).await?;
            Ok(Some(plan.outcome()))
        }
        Planned::Unfreeze { record } => {
            let Some(locked) = present(lock_record(&writer.txn, record).await)? else {
                return Ok(None);
            };
            if !locked.frozen {
                return Ok(None);
            }
            set::flag(writer, &locked, "frozen", true, false).await?;
            let (_, name) = named(&writer.txn, record).await?;
            Ok(Some(format!("unfroze {name}")))
        }
        Planned::RevokeToken { label, token } => {
            let revoked = writer
                .txn
                .execute_raw(sql(
                    "UPDATE tokens SET revoked_at = $2 WHERE id = $1 AND revoked_at IS NULL",
                    vec![Uuid::from(token).into(), writer.now.into()],
                ))
                .await?;
            if revoked.rows_affected() == 0 {
                return Ok(None);
            }
            Ok(Some(format!("revoked the token labelled \"{label}\"")))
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
        PendingState::Done(_) | PendingState::Declined | PendingState::Changed => {
            Err(CoreError::PendingDecided(id))
        }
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
        let (summary, planned) = prepare(&self.db, &action).await?;
        let now = (self.clock)();
        let row = pending_actions::ActiveModel {
            id: Set(Uuid::from(PendingId::new())),
            action: Set(to_json(&Stored {
                planned,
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
        let Stored { planned, author } = stored(&row)?;
        let mut writer = self.writer_in(txn, &author).await?;
        if let Approver::Passkey(passkey) = by {
            writer
                .txn
                .execute_raw(sql(
                    "UPDATE passkeys SET last_used_at = $2 WHERE id = $1",
                    vec![passkey.into(), writer.now.into()],
                ))
                .await?;
        }
        let Some(summary) = run(&mut writer, planned).await? else {
            decide(&writer.txn, id, writer.now, CHANGED).await?;
            writer.commit().await?;
            return Err(CoreError::PendingChanged(id));
        };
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
        let Stored { planned, .. } = stored(&row)?;
        Ok((view(&row, planned.action()), state(&row, (self.clock)())))
    }

    pub async fn pending_status(&self, id: PendingId) -> Result<PendingState, CoreError> {
        Ok(self.pending(id).await?.1)
    }
}
