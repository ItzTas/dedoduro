use crate::files::QuotaState;
use crate::ids::{PendingId, RecordId, UploadId, VersionId};
use crate::kinds::InvalidData;
use crate::model::{ErrorMatch, PathError};

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("record {0} not found")]
    NotFound(RecordId),
    #[error("stale version, the current one is {current}")]
    StaleVersion { current: VersionId },
    #[error("record {0} is frozen")]
    Frozen(RecordId),
    #[error(transparent)]
    InvalidData(#[from] InvalidData),
    #[error("unknown kind {0}")]
    UnknownKind(String),
    #[error("unknown status {status} for kind {kind}, allowed: {}", .allowed.join(", "))]
    UnknownStatus {
        kind: String,
        status: String,
        allowed: Vec<String>,
    },
    #[error("unknown link kind {0}")]
    UnknownLinkKind(String),
    #[error("link {kind} does not allow {from} to {to}")]
    LinkDirection {
        kind: String,
        from: String,
        to: String,
    },
    #[error("name {name} is already taken in {path}")]
    NameTaken { path: String, name: String },
    #[error("no project for cwd {}", .cwd.as_deref().unwrap_or("(none)"))]
    NoProject { cwd: Option<String> },
    #[error("no project is named {name}, known: {}", .known.join(", "))]
    UnknownProject { name: String, known: Vec<String> },
    #[error("ambiguous project, {} candidates", .candidates.len())]
    AmbiguousProject { candidates: Vec<(RecordId, String)> },
    #[error("a similar error already exists ({} matches)", .matches.len())]
    DuplicateError { matches: Vec<ErrorMatch> },
    #[error("{} records are frozen inside the folder", .0.len())]
    FrozenInFolder(Vec<RecordId>),
    #[error("{0} is available in a later version")]
    NotAvailableYet(String),
    #[error("no pending action {0}")]
    PendingNotFound(PendingId),
    #[error("pending action {0} expired")]
    PendingExpired(PendingId),
    #[error("pending action {0} was already decided")]
    PendingDecided(PendingId),
    #[error(
        "the target of pending action {0} changed after the request, so nothing ran; request it again"
    )]
    PendingChanged(PendingId),
    #[error(transparent)]
    InvalidPath(#[from] PathError),
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    #[error("a comment needs one comments_on link to the record it comments on")]
    CommentWithoutTarget,
    #[error("a file record is created by uploading, not by adding it directly")]
    FileNeedsUpload,
    #[error("attachments need a [storage] section in dedodurod.toml")]
    StorageOff,
    #[error("this upload link is not valid")]
    UploadRefused,
    #[error("upload {0} has not been sent yet")]
    UploadNotFinished(UploadId),
    #[error("storage is full: {} of {} bytes used", .0.used, .0.quota)]
    QuotaFull(QuotaState),
    #[error(transparent)]
    Db(#[from] sea_orm::DbErr),
}

pub fn candidate_list(candidates: &[(RecordId, String)]) -> String {
    candidates
        .iter()
        .map(|(id, name)| format!("{name} ({id})"))
        .collect::<Vec<_>>()
        .join(", ")
}
