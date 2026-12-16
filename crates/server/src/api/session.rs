use super::error::{ApiError, ApiJson, ApiPath, ApiQuery};
use super::{Level, Panelled};
use crate::app::AppState;
use crate::auth::Principal;
use crate::mcp::params::Hook;
use crate::ops::caller;
use axum::extract::State;
use axum::{Extension, Json};
use dedoduro_core::error::CoreError;
use dedoduro_core::ids::RecordId;
use dedoduro_core::model::{CallContext, ProjectArg};
use dedoduro_core::panel::{PanelLevel, render};
use dedoduro_core::resolve::resolve_arg;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Deserialize)]
pub(super) struct StartParams {
    session: String,
    agent: Option<String>,
    cwd: Option<String>,
    git_remote: Option<String>,
    #[serde(default)]
    level: Level,
}

#[derive(Serialize)]
pub(super) struct Started {
    record: RecordId,
    project: Option<String>,
    project_id: Option<RecordId>,
    panel: String,
}

#[derive(Deserialize)]
pub(super) struct PanelParams {
    session: Option<String>,
    agent: Option<String>,
    cwd: Option<String>,
    git_remote: Option<String>,
    #[serde(default)]
    level: Level,
}

enum Place {
    Project(RecordId),
    Diary,
    Unclear(String),
}

fn candidate_list(candidates: &[(RecordId, String)]) -> String {
    candidates
        .iter()
        .map(|(id, name)| format!("{name} ({id})"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn elsewhere(error: CoreError) -> Result<Place, ApiError> {
    let reason = match error {
        CoreError::NoProject { .. } => return Ok(Place::Diary),
        CoreError::AmbiguousProject { candidates } => format!(
            "this folder matches several projects: {}; the owner has to pick one",
            candidate_list(&candidates)
        ),
        CoreError::UnknownProject { name, .. } => format!("no project is named {name}"),
        other => return Err(other.into()),
    };
    Ok(Place::Unclear(reason.replace('\n', " ")))
}

async fn locate(state: &AppState, ctx: &CallContext) -> Result<Place, ApiError> {
    match resolve_arg(&state.database, ctx, &ProjectArg::FromContext).await {
        Ok(Some(id)) => Ok(Place::Project(id)),
        Ok(None) => Ok(Place::Diary),
        Err(error) => elsewhere(error),
    }
}

async fn panel_for(
    state: &AppState,
    place: &Place,
    session: Option<&str>,
    level: PanelLevel,
) -> Result<(Option<String>, String), ApiError> {
    match place {
        Place::Diary => Ok((None, String::new())),
        Place::Unclear(reason) => Ok((None, format!("{reason}; the personal diary is in use"))),
        Place::Project(id) => {
            let panel = state.store.panel(*id, session).await?;
            let text = render(&panel, level);
            Ok((Some(panel.project), text))
        }
    }
}

pub(super) async fn start(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    ApiJson(params): ApiJson<StartParams>,
) -> Result<Json<Started>, ApiError> {
    let hook = Hook {
        session: Some(params.session.clone()),
        agent: params.agent,
        cwd: params.cwd,
        git_remote: params.git_remote,
    };
    let ctx = caller(&principal, &hook, ProjectArg::FromContext);
    let place = locate(&state, &ctx).await?;
    let target = match &place {
        Place::Project(id) => ProjectArg::Id(*id),
        Place::Diary | Place::Unclear(_) => ProjectArg::None,
    };
    let record = state
        .store
        .start_session(&ctx, &params.session, target)
        .await?;
    let (project, panel) =
        panel_for(&state, &place, Some(&params.session), params.level.into()).await?;
    let project_id = match place {
        Place::Project(id) => Some(id),
        Place::Diary | Place::Unclear(_) => None,
    };
    Ok(Json(Started {
        record,
        project,
        project_id,
        panel,
    }))
}

pub(super) async fn end(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    ApiPath(session): ApiPath<String>,
) -> Result<Json<Value>, ApiError> {
    let hook = Hook {
        session: Some(session.clone()),
        ..Hook::default()
    };
    let ctx = caller(&principal, &hook, ProjectArg::FromContext);
    let record = state
        .store
        .end_session(&ctx, &session)
        .await?
        .ok_or(crate::ops::Fault::NoSessionRecord)?;
    Ok(Json(json!({"record": record})))
}

pub(super) async fn handoff(
    State(state): State<AppState>,
    ApiPath(session): ApiPath<String>,
) -> Result<Json<Value>, ApiError> {
    let needed = state.store.needs_handoff(&session).await?;
    Ok(Json(json!({"needs_handoff": needed})))
}

pub(super) async fn panel(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    ApiQuery(params): ApiQuery<PanelParams>,
) -> Result<Json<Panelled>, ApiError> {
    let hook = Hook {
        session: params.session.clone(),
        agent: params.agent,
        cwd: params.cwd,
        git_remote: params.git_remote,
    };
    let ctx = caller(&principal, &hook, ProjectArg::FromContext);
    let place = locate(&state, &ctx).await?;
    let (_, text) = panel_for(
        &state,
        &place,
        params.session.as_deref(),
        params.level.into(),
    )
    .await?;
    Ok(Json(Panelled::new(text)))
}
