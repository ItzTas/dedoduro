use super::error::{ApiError, ApiPath};
use crate::app::AppState;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use dedoduro_core::error::CoreError;
use dedoduro_core::ids::{RecordId, VersionId};
use dedoduro_core::kinds::FileData;
use dedoduro_core::store::RecordView;

fn disposition(name: &str) -> HeaderValue {
    let clean: String = name
        .chars()
        .filter(|letter| *letter != '"' && !letter.is_control())
        .collect();
    HeaderValue::from_bytes(format!("attachment; filename=\"{clean}\"").as_bytes())
        .unwrap_or_else(|_| HeaderValue::from_static("attachment"))
}

async fn serve(state: &AppState, record: RecordView) -> Result<Response, ApiError> {
    let id = record.id;
    let data: FileData = match record.kind.as_str() {
        "file" => serde_json::from_value(record.version.data.clone())
            .map_err(|error| ApiError::internal(&error, "cannot read the data of a file"))?,
        _ => return Err(CoreError::NotFound(id).into()),
    };
    let storage = state.storage.as_ref().ok_or(CoreError::StorageOff)?;
    let found = storage.get(&data.key).await.map_err(|error| {
        tracing::warn!(%error, "cannot read an attachment");
        ApiError::from(CoreError::NotFound(id))
    })?;
    let mime = HeaderValue::from_str(&data.mime)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    let name = record.version.name.clone().unwrap_or_default();
    Ok((
        [
            (header::CONTENT_TYPE, mime),
            (header::CONTENT_LENGTH, HeaderValue::from(data.size)),
            (header::CONTENT_DISPOSITION, disposition(&name)),
        ],
        Body::from_stream(found.into_stream()),
    )
        .into_response())
}

pub(super) async fn current(
    State(state): State<AppState>,
    ApiPath(id): ApiPath<RecordId>,
) -> Result<Response, ApiError> {
    let record = state.store.get(id).await?;
    serve(&state, record).await
}

pub(super) async fn version(
    State(state): State<AppState>,
    ApiPath((id, version)): ApiPath<(RecordId, VersionId)>,
) -> Result<Response, ApiError> {
    let record = state.store.get_version(id, version).await?;
    serve(&state, record).await
}
