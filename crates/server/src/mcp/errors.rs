use crate::INTERNAL;
use crate::ops::{Fault, NO_SESSION_RECORD};
use dedoduro_core::error::{CoreError, candidate_list};
use dedoduro_core::ids::RecordId;
use dedoduro_core::model::ErrorMatch;
use rmcp::ErrorData;
use rmcp::handler::server::tool::IntoCallToolResult;
use rmcp::model::{CallToolResponse, CallToolResult, ContentBlock};

#[derive(Debug)]
pub enum Failure {
    Core(CoreError),
    Unauthenticated,
    NoSessionRecord,
    Encode(serde_json::Error),
}

impl From<Fault> for Failure {
    fn from(fault: Fault) -> Self {
        match fault {
            Fault::Core(error) => Self::Core(error),
            Fault::NoSessionRecord => Self::NoSessionRecord,
        }
    }
}

impl From<CoreError> for Failure {
    fn from(error: CoreError) -> Self {
        Self::Core(error)
    }
}

impl IntoCallToolResult for Failure {
    fn into_call_tool_result(self) -> Result<CallToolResponse, ErrorData> {
        Ok(CallToolResult::error(vec![ContentBlock::text(self.explain())]).into())
    }
}

impl Failure {
    fn explain(self) -> String {
        match self {
            Self::Core(error) => explain(error),
            Self::Unauthenticated => {
                tracing::error!("a tool call reached the diary without an authenticated token");
                INTERNAL.to_string()
            }
            Self::NoSessionRecord => {
                format!("not found: {NO_SESSION_RECORD}")
            }
            Self::Encode(error) => {
                tracing::error!(%error, "cannot encode a tool answer");
                INTERNAL.to_string()
            }
        }
    }
}

fn ids(ids: &[RecordId]) -> String {
    ids.iter()
        .map(RecordId::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

fn duplicate(found: &ErrorMatch) -> String {
    let title = found.title.as_deref().unwrap_or("(untitled)");
    let status = found.status.as_deref().unwrap_or("no status");
    let status = match found.solved_at {
        Some(at) => format!("{status} {}", at.date()),
        None => status.to_string(),
    };
    let place = found.project.as_deref().unwrap_or("personal diary");
    let solutions = if found.working_solutions.is_empty() {
        "no working solution yet".to_string()
    } else {
        found.working_solutions.join("; ")
    };
    format!(
        "- exists: {title} ({status}) in {place}, id {}: {solutions}",
        found.id
    )
}

fn explain(error: CoreError) -> String {
    match error {
        CoreError::NotFound(id) => format!("not found: {id}"),
        CoreError::StaleVersion { current } => format!(
            "stale base_version: the record changed since you read it; the current version is {current}. Read it, then edit again with base_version {current}"
        ),
        CoreError::Frozen(id) => format!(
            "record {id} is frozen: it takes no new version, tag or reference change; comments and links still work"
        ),
        CoreError::InvalidData(invalid) => invalid.redacted().to_string(),
        CoreError::UnknownKind(kind) => {
            format!("unknown kind {kind}; kinds() lists them, define registers a new one")
        }
        CoreError::UnknownStatus {
            kind,
            status,
            allowed,
        } => format!(
            "unknown status {status} for kind {kind}; allowed: {}",
            allowed.join(", ")
        ),
        CoreError::UnknownLinkKind(kind) => {
            format!("unknown link kind {kind}; kinds(name) lists the link kinds of a kind")
        }
        CoreError::LinkDirection { kind, from, to } => {
            format!("a {kind} link cannot go from a {from} to a {to}")
        }
        CoreError::NameTaken { path, name } => {
            format!("{name} is already taken in {path}; pick another name or path")
        }
        CoreError::NoProject { cwd } => format!(
            "no project matches the folder {}; pass project (name or id), or project: none for the personal diary",
            cwd.as_deref().unwrap_or("(none)")
        ),
        CoreError::UnknownProject { name, known } => format!(
            "no project is named {name}; known projects: {}",
            if known.is_empty() {
                "none yet".to_string()
            } else {
                known.join(", ")
            }
        ),
        CoreError::AmbiguousProject { candidates } => format!(
            "this folder matches several projects: {}. Ask the owner which one, then pass project",
            candidate_list(&candidates)
        ),
        CoreError::DuplicateError { matches } => format!(
            "a similar error is already recorded:\n{}\nSame error: add a log linked to it with seen_again. A different one: add it again with distinct: true",
            matches.iter().map(duplicate).collect::<Vec<_>>().join("\n")
        ),
        CoreError::FrozenInFolder(frozen) => format!(
            "{} records in the folder are frozen, so it cannot move: {}",
            frozen.len(),
            ids(&frozen)
        ),
        CoreError::FileNeedsUpload => {
            "a file record is created by uploading: call request_upload, send the bytes to the URL it returns".to_string()
        }
        CoreError::StorageOff => {
            "attachments need a [storage] section in dedodurod.toml".to_string()
        }
        CoreError::UploadRefused => "this upload link is not valid".to_string(),
        CoreError::UploadNotFinished(id) => {
            format!("upload {id} has no file yet: send the bytes to its URL first, then add")
        }
        CoreError::QuotaFull(quota) => format!(
            "storage is full: {} of {} bytes used; delete files to free space",
            quota.used, quota.quota
        ),
        CoreError::NotAvailableYet(what) => format!("{what} is not available yet"),
        CoreError::PendingNotFound(id) => format!("not found: pending action {id}"),
        CoreError::PendingExpired(id) => {
            format!("pending action {id} expired; ask again")
        }
        CoreError::PendingDecided(id) => format!("pending action {id} was already decided"),
        CoreError::PendingChanged(id) => format!(
            "the target of pending action {id} changed after the request, so nothing ran; request it again"
        ),
        CoreError::InvalidPath(error) => format!("invalid path: {error}"),
        CoreError::InvalidArgument(text) => format!("invalid argument: {text}"),
        CoreError::CommentWithoutTarget => {
            "a comment needs a comments_on link to the record it comments on".to_string()
        }
        CoreError::Db(error) => {
            tracing::error!(%error, "a diary tool hit a database error");
            INTERNAL.to_string()
        }
    }
}
