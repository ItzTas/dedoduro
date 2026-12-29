use crate::api::ApiError;
use crate::app::AppState;
use crate::storage::{Storage, StorageError};
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::put;
use dedoduro_core::error::CoreError;
use dedoduro_core::files::{self, MAX_FILE_BYTES, UploadClaim, lower_hex};
use dedoduro_core::ids::UploadId;
use futures_util::{StreamExt, stream};
use serde_json::json;
use sha2::{Digest, Sha256};

const NOT_UTF8: &str = "not redacted: not utf-8";

pub fn routes() -> Router<AppState> {
    Router::new().route("/upload/{id}", put(upload))
}

enum UploadError {
    Core(CoreError),
    TooLarge,
    Unreadable,
    Storage,
    StorageOff,
}

impl From<CoreError> for UploadError {
    fn from(error: CoreError) -> Self {
        Self::Core(error)
    }
}

impl From<StorageError> for UploadError {
    fn from(error: StorageError) -> Self {
        match error {
            StorageError::TooLarge => Self::TooLarge,
            StorageError::Body(_) => Self::Unreadable,
            StorageError::Backend(error) => {
                tracing::error!(%error, "the object storage refused an upload");
                Self::Storage
            }
        }
    }
}

impl IntoResponse for UploadError {
    fn into_response(self) -> Response {
        match self {
            Self::Core(error) => ApiError::from(error).into_response(),
            Self::TooLarge => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "the file is larger than 50 MB",
            )
                .into_response(),
            Self::Unreadable => (StatusCode::BAD_REQUEST, "cannot read the body").into_response(),
            Self::Storage => (StatusCode::BAD_GATEWAY, "cannot store the file").into_response(),
            Self::StorageOff => (
                StatusCode::SERVICE_UNAVAILABLE,
                "attachments need a [storage] section in dedodurod.toml",
            )
                .into_response(),
        }
    }
}

struct Stored {
    size: u64,
    sha256: String,
    redacted: Vec<&'static str>,
    note: Option<&'static str>,
}

fn declared_length(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(header::CONTENT_LENGTH)?
        .to_str()
        .ok()?
        .parse()
        .ok()
}

fn token_of(query: Option<&str>) -> Option<String> {
    url::form_urlencoded::parse(query?.as_bytes())
        .find(|(name, _)| name == "token")
        .map(|(_, token)| token.into_owned())
}

async fn upload(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, UploadError> {
    let storage = state.storage.as_ref().ok_or(UploadError::StorageOff)?;
    if declared_length(&headers).is_some_and(|length| length > MAX_FILE_BYTES) {
        return Err(UploadError::TooLarge);
    }
    let id: UploadId = id.parse().map_err(|_| CoreError::UploadRefused)?;
    let token = token_of(query.as_deref()).ok_or(CoreError::UploadRefused)?;
    let claim = state.store.start_upload(id, &token).await?;
    let key = claim.key();
    let written = receive(&state, storage, &claim, &key, body).await;
    let (stored, written) = match written {
        Ok(done) => done,
        Err(error) => {
            discard(&state, storage, &key).await;
            return Err(error);
        }
    };
    let mut answer = json!({
        "id": written.id,
        "version": written.version,
        "size": stored.size,
        "redacted": written.redacted,
    });
    if let Some(note) = stored.note {
        answer["note"] = note.into();
    }
    Ok(axum::Json(answer).into_response())
}

async fn receive(
    state: &AppState,
    storage: &Storage,
    claim: &UploadClaim,
    key: &str,
    body: Body,
) -> Result<(Stored, dedoduro_core::store::Written), UploadError> {
    let stored = if files::is_text(&claim.mime, &claim.name) {
        store_text(state, storage, key, body).await?
    } else {
        store_binary(storage, key, body).await?
    };
    let written = state
        .store
        .finish_upload(
            claim.clone(),
            stored.size,
            stored.sha256.clone(),
            storage.quota(),
            stored.redacted.clone(),
        )
        .await?;
    Ok((stored, written))
}

async fn store_text(
    state: &AppState,
    storage: &Storage,
    key: &str,
    body: Body,
) -> Result<Stored, UploadError> {
    let mut chunks = body.into_data_stream();
    let mut whole = Vec::new();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|_| UploadError::Unreadable)?;
        if whole.len() as u64 + chunk.len() as u64 > MAX_FILE_BYTES {
            return Err(UploadError::TooLarge);
        }
        whole.extend_from_slice(&chunk);
    }
    let (bytes, redacted, note) = match String::from_utf8(whole) {
        Ok(text) => {
            let redacted = state.store.redact_text(&text).await?;
            (redacted.text.into_bytes(), redacted.hits, None)
        }
        Err(invalid) => (invalid.into_bytes(), Vec::new(), Some(NOT_UTF8)),
    };
    let size = bytes.len() as u64;
    let sha256 = lower_hex(Sha256::digest(&bytes));
    storage.put_bytes(key, Bytes::from(bytes)).await?;
    Ok(Stored {
        size,
        sha256,
        redacted,
        note,
    })
}

async fn store_binary(storage: &Storage, key: &str, body: Body) -> Result<Stored, UploadError> {
    let mut chunks = body.into_data_stream();
    let first = loop {
        match chunks.next().await {
            Some(Ok(chunk)) if chunk.is_empty() => continue,
            Some(Ok(chunk)) => break chunk,
            Some(Err(_)) => return Err(UploadError::Unreadable),
            None => {
                storage.put_bytes(key, Bytes::new()).await?;
                return Ok(Stored {
                    size: 0,
                    sha256: lower_hex(Sha256::digest([])),
                    redacted: Vec::new(),
                    note: None,
                });
            }
        }
    };
    let mut hasher = Sha256::new();
    let whole = stream::once(async { Ok(first) })
        .chain(chunks)
        .inspect(|chunk| {
            if let Ok(chunk) = chunk {
                hasher.update(chunk);
            }
        });
    let size = storage.put_stream(key, whole, MAX_FILE_BYTES).await?;
    Ok(Stored {
        size,
        sha256: lower_hex(hasher.finalize()),
        redacted: Vec::new(),
        note: None,
    })
}

async fn discard(state: &AppState, storage: &Storage, key: &str) {
    let Err(error) = storage.delete_prefix(key).await else {
        return;
    };
    tracing::warn!(%error, "cannot remove the bytes of a refused upload, queueing them");
    if let Err(error) = files::queue_deletion(&state.database, &[key.to_string()]).await {
        tracing::error!(%error, "cannot queue the bytes of a refused upload");
    }
}
