use crate::api::{ApiError, ApiJson, ApiPath};
use crate::app::AppState;
use crate::auth::Principal;
use crate::page::{Refusal, page, render};
use crate::passkey::{remember_use, stored};
use askama::Template;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use dedoduro_core::error::CoreError;
use dedoduro_core::ids::{PendingId, RecordId};
use dedoduro_core::model::{Author, CallContext, ProjectArg};
use dedoduro_core::pending::{Action, Approver, Pending, PendingState};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use url::Url;
use webauthn_rs::prelude::PublicKeyCredential;

pub fn confirm_url(public_url: &Url, id: PendingId) -> String {
    format!("{}/confirm/{id}", public_url.as_str().trim_end_matches('/'))
}

pub fn clock_time(at: OffsetDateTime) -> String {
    format!("{:02}:{:02}", at.hour(), at.minute())
}

#[derive(Template)]
#[template(path = "confirm.html")]
struct ConfirmPage<'a> {
    id: PendingId,
    summary: &'a str,
    expires: String,
    usable: bool,
    registered: bool,
}

#[derive(Deserialize)]
struct Target {
    id: RecordId,
}

#[derive(Serialize)]
pub(crate) struct Requested {
    id: PendingId,
    summary: String,
    url: String,
    #[serde(with = "time::serde::rfc3339")]
    expires_at: OffsetDateTime,
}

impl Requested {
    pub(crate) fn new(public_url: &Url, pending: Pending) -> Self {
        Self {
            id: pending.id,
            url: confirm_url(public_url, pending.id),
            summary: pending.summary,
            expires_at: pending.expires_at,
        }
    }
}

#[derive(Serialize)]
struct Status {
    id: PendingId,
    summary: String,
    #[serde(with = "time::serde::rfc3339")]
    expires_at: OffsetDateTime,
    state: &'static str,
    outcome: Option<String>,
}

pub fn public_routes() -> Router<AppState> {
    Router::new()
        .route("/confirm/{id}", get(confirm_page))
        .route("/confirm/{id}/start", post(confirm_start))
        .route("/confirm/{id}/finish", post(confirm_finish))
        .route("/confirm/{id}/decline", post(confirm_decline))
}

pub fn api_routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/delete", post(api_delete))
        .route("/api/v1/unfreeze", post(api_unfreeze))
        .route("/api/v1/tokens/{label}/revoke", post(api_revoke))
        .route("/api/v1/pending/{id}", get(api_pending))
}

fn refusal(error: CoreError) -> Refusal {
    match error {
        CoreError::NotFound(_) | CoreError::PendingNotFound(_) => {
            Refusal::new(StatusCode::NOT_FOUND, error.to_string())
        }
        CoreError::PendingExpired(_) => Refusal::new(StatusCode::GONE, error.to_string()),
        CoreError::PendingDecided(_) | CoreError::PendingChanged(_) => {
            Refusal::new(StatusCode::CONFLICT, error.to_string())
        }
        CoreError::Db(error) => Refusal::internal(&error, "a pending action hit a database error"),
        other => Refusal::new(StatusCode::BAD_REQUEST, other.to_string()),
    }
}

fn waiting(id: PendingId, state: &PendingState) -> Result<(), Refusal> {
    match state {
        PendingState::Waiting => Ok(()),
        PendingState::Expired => Err(refusal(CoreError::PendingExpired(id))),
        PendingState::Done(_) | PendingState::Declined | PendingState::Changed => {
            Err(refusal(CoreError::PendingDecided(id)))
        }
    }
}

fn finished(id: PendingId, state: PendingState) -> Response {
    match state {
        PendingState::Done(outcome) => page(
            StatusCode::OK,
            "Done",
            &format!("done: {}", outcome.summary),
        ),
        PendingState::Declined => page(
            StatusCode::OK,
            "Declined",
            "the owner declined this action; nothing ran",
        ),
        PendingState::Changed => page(
            StatusCode::OK,
            "Changed",
            &CoreError::PendingChanged(id).to_string(),
        ),
        PendingState::Expired | PendingState::Waiting => page(
            StatusCode::GONE,
            "Expired",
            "this action expired before anyone confirmed it; nothing ran",
        ),
    }
}

async fn confirm_page(State(state): State<AppState>, Path(id): Path<PendingId>) -> Response {
    let (pending, status) = match state.store.pending(id).await {
        Ok(found) => found,
        Err(error) => return refusal(error).page("No such action"),
    };
    if status != PendingState::Waiting {
        return finished(id, status);
    }
    let registered = match stored(&state.database).await {
        Ok(keys) => !keys.is_empty(),
        Err(refusal) => return refusal.page("Error"),
    };
    render(
        StatusCode::OK,
        &ConfirmPage {
            id,
            summary: &pending.summary,
            expires: clock_time(pending.expires_at),
            usable: state.passkeys.usable(),
            registered,
        },
    )
}

async fn confirm_start(
    State(state): State<AppState>,
    Path(id): Path<PendingId>,
) -> Result<Json<Value>, Refusal> {
    let (pending, status) = state.store.pending(id).await.map_err(refusal)?;
    waiting(id, &status)?;
    let keys = stored(&state.database).await?;
    if state.passkeys.usable() && keys.is_empty() {
        return Err(Refusal::new(
            StatusCode::CONFLICT,
            "no passkey is registered; run dedodurod passkey code inside the container",
        ));
    }
    let options = state
        .passkeys
        .begin(id, &keys, pending.expires_at, (state.clock)())?;
    serde_json::to_value(options)
        .map(Json)
        .map_err(|error| Refusal::internal(&error, "cannot encode the passkey options"))
}

async fn confirm_finish(
    State(state): State<AppState>,
    Path(id): Path<PendingId>,
    Json(credential): Json<PublicKeyCredential>,
) -> Result<Json<Value>, Refusal> {
    let (_, status) = state.store.pending(id).await.map_err(refusal)?;
    waiting(id, &status)?;
    let result = state.passkeys.end(id, &credential, (state.clock)())?;
    let keys = stored(&state.database).await?;
    let key = keys
        .iter()
        .find(|key| key.passkey.cred_id() == result.cred_id())
        .ok_or_else(|| Refusal::new(StatusCode::FORBIDDEN, "the passkey check failed"))?;
    remember_use(&state.database, key, &result).await?;
    let outcome = state
        .store
        .approve(id, Approver::Passkey(key.id))
        .await
        .map_err(refusal)?;
    Ok(Json(json!({"message": outcome.summary})))
}

async fn confirm_decline(
    State(state): State<AppState>,
    Path(id): Path<PendingId>,
) -> Result<Json<Value>, Refusal> {
    state.store.decline(id).await.map_err(refusal)?;
    let (pending, _) = state.store.pending(id).await.map_err(refusal)?;
    Ok(Json(
        json!({"message": format!("declined: nothing ran; {}", pending.summary)}),
    ))
}

fn context(principal: &Principal) -> CallContext {
    CallContext {
        author: Author {
            token: principal.token,
            label: principal.label.clone(),
            session: None,
            agent: None,
        },
        cwd: None,
        git_remote: None,
        project: ProjectArg::FromContext,
    }
}

async fn request(
    state: &AppState,
    principal: &Principal,
    action: Action,
) -> Result<(StatusCode, Json<Requested>), ApiError> {
    let pending = state.store.request(&context(principal), action).await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(Requested::new(&state.public_url, pending)),
    ))
}

async fn api_delete(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    ApiJson(target): ApiJson<Target>,
) -> Result<(StatusCode, Json<Requested>), ApiError> {
    request(&state, &principal, Action::Delete { record: target.id }).await
}

async fn api_unfreeze(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    ApiJson(target): ApiJson<Target>,
) -> Result<(StatusCode, Json<Requested>), ApiError> {
    request(&state, &principal, Action::Unfreeze { record: target.id }).await
}

async fn api_revoke(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    ApiPath(label): ApiPath<String>,
) -> Result<(StatusCode, Json<Requested>), ApiError> {
    request(&state, &principal, Action::RevokeToken { label }).await
}

async fn api_pending(
    State(state): State<AppState>,
    ApiPath(id): ApiPath<PendingId>,
) -> Result<Json<Status>, ApiError> {
    let (pending, status) = state.store.pending(id).await?;
    let (name, outcome) = match status {
        PendingState::Waiting => ("waiting", None),
        PendingState::Done(outcome) => ("done", Some(outcome.summary)),
        PendingState::Declined => ("declined", None),
        PendingState::Changed => ("changed", None),
        PendingState::Expired => ("expired", None),
    };
    Ok(Json(Status {
        id,
        summary: pending.summary,
        expires_at: pending.expires_at,
        state: name,
        outcome,
    }))
}
