mod download;
pub(crate) mod error;
mod notify;
mod session;
mod sync;

use crate::app::AppState;
use crate::auth::Principal;
use crate::confirm::Requested;
use crate::mcp::params::{
    AddParams, DefineParams, EditParams, GetParams, Hook, IdParams, KindsParams, LinkParams,
    ListParams, MoveParams, RefParam, RequestUploadParams, SearchParams, SetParams,
};
use crate::ops::{Fetched, Kinds, Listing, Settled, caller, download_url};
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use dedoduro_core::model::{ProjectArg, Tag};
use dedoduro_core::panel::{PanelLevel, render};
use dedoduro_core::pending::Action;
pub(crate) use error::{ApiError, ApiJson, ApiPath, no_route, wrong_method};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;

const ADD_BODY_LIMIT: usize = 5 * 1024 * 1024;
const SYNC_BODY_LIMIT: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Level {
    Off,
    #[default]
    Minimal,
    Short,
    Full,
}

impl From<Level> for PanelLevel {
    fn from(level: Level) -> Self {
        match level {
            Level::Off => Self::Off,
            Level::Minimal => Self::Minimal,
            Level::Short => Self::Short,
            Level::Full => Self::Full,
        }
    }
}

#[derive(Deserialize)]
struct ReportParams {
    #[serde(default)]
    project: ProjectArg,
    #[serde(default, with = "time::serde::rfc3339::option")]
    since: Option<OffsetDateTime>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    until: Option<OffsetDateTime>,
    tag: Option<Tag>,
    #[serde(rename = "ref")]
    reference: Option<RefParam>,
    #[serde(flatten)]
    hook: Hook,
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/add",
            post(add).layer(DefaultBodyLimit::max(ADD_BODY_LIMIT)),
        )
        .route("/api/v1/edit", post(edit))
        .route("/api/v1/get", post(fetch))
        .route("/api/v1/history", post(history))
        .route("/api/v1/list", post(list))
        .route("/api/v1/search", post(search))
        .route("/api/v1/link", post(link))
        .route("/api/v1/set", post(set))
        .route("/api/v1/move", post(move_folder))
        .route("/api/v1/kinds", post(kinds))
        .route("/api/v1/define", post(define))
        .route("/api/v1/report", post(report))
        .route("/api/v1/request_upload", post(request_upload))
        .route(
            "/api/v1/sync",
            post(sync::sync).layer(DefaultBodyLimit::max(SYNC_BODY_LIMIT)),
        )
        .route("/api/v1/sync/pull", post(sync::pull))
        .route("/files/{record}", get(download::current))
        .route("/files/{record}/{version}", get(download::version))
        .route("/api/v1/session/start", post(session::start))
        .route("/api/v1/session/{session}/end", post(session::end))
        .route("/api/v1/session/{session}/handoff", get(session::handoff))
        .route("/api/v1/panel", get(session::panel))
        .route("/api/v1/notify/schedule", get(notify::schedule))
        .route("/api/v1/notify/delivered", post(notify::delivered))
        .route("/api/v1/reminders/due", get(notify::due))
}

async fn add(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    ApiJson(params): ApiJson<AddParams>,
) -> Result<Response, ApiError> {
    let ctx = caller(&principal, &params.hook, params.project.clone());
    let written = state.ops.add(&ctx, params, state.storage.as_ref()).await?;
    Ok(Json(written).into_response())
}

async fn edit(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    ApiJson(params): ApiJson<EditParams>,
) -> Result<Response, ApiError> {
    let ctx = caller(&principal, &params.hook, ProjectArg::FromContext);
    Ok(Json(state.ops.edit(&ctx, params).await?).into_response())
}

async fn fetch(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    ApiJson(params): ApiJson<GetParams>,
) -> Result<Response, ApiError> {
    let ctx = caller(&principal, &params.hook, ProjectArg::FromContext);
    match state.ops.get(&ctx, params).await? {
        Fetched::Record(record) => {
            let mut value = serde_json::to_value(&record)
                .map_err(|error| ApiError::internal(&error, "cannot encode a record"))?;
            if let Some(download) = download_url(&state.public_url, &record) {
                value["download"] = Value::String(download);
            }
            Ok(Json(value).into_response())
        }
        Fetched::Project { record, panel } => {
            let mut value = serde_json::to_value(&record)
                .map_err(|error| ApiError::internal(&error, "cannot encode a record"))?;
            value["panel"] = Value::String(render(&panel, PanelLevel::Full));
            Ok(Json(value).into_response())
        }
    }
}

async fn history(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    ApiJson(params): ApiJson<IdParams>,
) -> Result<Response, ApiError> {
    let ctx = caller(&principal, &params.hook, ProjectArg::FromContext);
    Ok(Json(state.ops.history(&ctx, params).await?).into_response())
}

async fn list(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    ApiJson(params): ApiJson<ListParams>,
) -> Result<Response, ApiError> {
    let ctx = caller(&principal, &params.hook, params.project.clone());
    match state.ops.list(&ctx, params).await? {
        Listing::Page(page) => Ok(Json(page).into_response()),
        Listing::Report(markdown) => Ok(Json(markdown).into_response()),
    }
}

async fn search(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    ApiJson(params): ApiJson<SearchParams>,
) -> Result<Response, ApiError> {
    let ctx = caller(&principal, &params.hook, ProjectArg::FromContext);
    Ok(Json(state.ops.search(&ctx, params).await?).into_response())
}

async fn link(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    ApiJson(params): ApiJson<LinkParams>,
) -> Result<Response, ApiError> {
    let ctx = caller(&principal, &params.hook, ProjectArg::FromContext);
    Ok(Json(state.ops.link(&ctx, params).await?).into_response())
}

async fn set(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    ApiJson(params): ApiJson<SetParams>,
) -> Result<Response, ApiError> {
    let ctx = caller(&principal, &params.hook, ProjectArg::FromContext);
    match state.ops.set(&ctx, params).await? {
        Settled::Updated(id) => Ok(Json(json!({"updated": id})).into_response()),
        Settled::Unfreeze(record) => {
            let pending = state
                .store
                .request(&ctx, Action::Unfreeze { record })
                .await?;
            let requested = Requested::new(&state.public_url, pending);
            Ok((StatusCode::ACCEPTED, Json(requested)).into_response())
        }
    }
}

async fn move_folder(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    ApiJson(params): ApiJson<MoveParams>,
) -> Result<Response, ApiError> {
    let ctx = caller(&principal, &params.hook, params.project.clone());
    let moved = state.ops.move_folder(&ctx, params).await?;
    Ok(Json(json!({"moved": moved})).into_response())
}

async fn kinds(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    ApiJson(params): ApiJson<KindsParams>,
) -> Result<Response, ApiError> {
    let ctx = caller(&principal, &params.hook, params.project.clone());
    match state.ops.kinds(&ctx, params).await? {
        Kinds::List(entries) => Ok(Json(entries).into_response()),
        Kinds::Detail(detail) => Ok(Json(detail).into_response()),
    }
}

async fn define(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    ApiJson(params): ApiJson<DefineParams>,
) -> Result<Response, ApiError> {
    let ctx = caller(&principal, &params.hook, ProjectArg::FromContext);
    let defined = state.ops.define(&ctx, params).await?;
    Ok(Json(json!({
        "defined": true,
        "kinds_changed": defined.kinds_changed,
        "redacted": defined.redacted,
    }))
    .into_response())
}

async fn request_upload(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    ApiJson(params): ApiJson<RequestUploadParams>,
) -> Result<Response, ApiError> {
    let ctx = caller(&principal, &params.hook, params.project.clone());
    let offer = state
        .ops
        .request_upload(&ctx, params, state.storage.as_ref(), &state.public_url)
        .await?;
    Ok(Json(offer).into_response())
}

async fn report(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    ApiJson(params): ApiJson<ReportParams>,
) -> Result<Response, ApiError> {
    let ctx = caller(&principal, &params.hook, params.project);
    let markdown = state
        .ops
        .report(
            &ctx,
            params.since,
            params.until,
            params.tag.into_iter().collect(),
            params.reference.map(Into::into),
        )
        .await?;
    Ok((
        [(header::CONTENT_TYPE, "text/markdown; charset=utf-8")],
        markdown,
    )
        .into_response())
}

#[derive(Serialize)]
pub(crate) struct Panelled {
    panel: String,
}

impl Panelled {
    pub(crate) fn new(panel: String) -> Self {
        Self { panel }
    }
}
