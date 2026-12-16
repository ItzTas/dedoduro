use crate::ids::{PendingId, RecordId, TokenId};
use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

pub(crate) const LIFETIME: Duration = Duration::minutes(10);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    Delete { record: RecordId },
    Unfreeze { record: RecordId },
    RevokeToken { label: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    pub id: PendingId,
    pub action: Action,
    pub summary: String,
    pub requested_by: Option<TokenId>,
    pub created_at: OffsetDateTime,
    pub expires_at: OffsetDateTime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Approver {
    Passkey(Uuid),
    Container,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingState {
    Waiting,
    Done(Outcome),
    Declined,
    Changed,
    Expired,
}
