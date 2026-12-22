use super::error::{ApiError, ApiJson};
use crate::app::AppState;
use crate::auth::Principal;
use crate::mcp::params::Hook;
use crate::ops::caller;
use axum::extract::State;
use axum::{Extension, Json};
use dedoduro_core::ids::RecordId;
use dedoduro_core::model::{
    CallContext, FileChange, MAX_SYNC_CHANGES, MAX_SYNC_FILE_BYTES, ProjectArg, SyncBatch,
    SyncOutcome, SyncedDocument,
};
use dedoduro_core::resolve::resolve;
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
pub(super) struct SyncParams {
    #[serde(flatten)]
    batch: SyncBatch,
    #[serde(flatten)]
    hook: Hook,
}

#[derive(Serialize)]
pub(super) struct Synced {
    project: Option<RecordId>,
    outcomes: Vec<SyncOutcome>,
}

#[derive(Serialize)]
pub(super) struct Pulled {
    project: Option<RecordId>,
    documents: Vec<SyncedDocument>,
}

fn within_limits(changes: &[FileChange]) -> Result<(), ApiError> {
    if changes.len() > MAX_SYNC_CHANGES {
        return Err(ApiError::invalid_argument(format!(
            "a sync takes at most {MAX_SYNC_CHANGES} changes"
        )));
    }
    let too_large = changes.iter().any(|change| {
        matches!(change, FileChange::Present { body, .. } if body.len() > MAX_SYNC_FILE_BYTES)
    });
    if too_large {
        return Err(ApiError::invalid_argument(format!(
            "a synced file may have at most {MAX_SYNC_FILE_BYTES} bytes"
        )));
    }
    Ok(())
}

async fn project_of(state: &AppState, ctx: &CallContext) -> Result<Option<RecordId>, ApiError> {
    Ok(resolve(&state.database, ctx).await?)
}

pub(super) async fn sync(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    ApiJson(params): ApiJson<SyncParams>,
) -> Result<Json<Synced>, ApiError> {
    within_limits(&params.batch.changes)?;
    let ctx = caller(&principal, &params.hook, ProjectArg::FromContext);
    let project = project_of(&state, &ctx).await?;
    let outcomes = state.store.sync_documents(&ctx, params.batch).await?;
    Ok(Json(Synced { project, outcomes }))
}

pub(super) async fn pull(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    ApiJson(hook): ApiJson<Hook>,
) -> Result<Json<Pulled>, ApiError> {
    let ctx = caller(&principal, &hook, ProjectArg::FromContext);
    let project = project_of(&state, &ctx).await?;
    let documents = state.store.synced_documents(&ctx).await?;
    Ok(Json(Pulled { project, documents }))
}
