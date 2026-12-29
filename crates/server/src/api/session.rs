use super::error::{ApiError, ApiJson, ApiPath, ApiQuery};
use super::{Level, Panelled};
use crate::app::AppState;
use crate::archive::warning;
use crate::auth::Principal;
use crate::mcp::params::Hook;
use crate::ops::caller;
use axum::extract::State;
use axum::{Extension, Json};
use dedoduro_core::archive;
use dedoduro_core::error::{CoreError, candidate_list};
use dedoduro_core::ids::RecordId;
use dedoduro_core::kinds::Who;
use dedoduro_core::model::{CallContext, ProjectArg};
use dedoduro_core::panel::{PanelLevel, render};
use dedoduro_core::reminders;
use dedoduro_core::resolve::resolve_arg;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;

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
    record: Option<RecordId>,
    project: Option<String>,
    project_id: Option<RecordId>,
    panel: String,
    due: Vec<DueAtStart>,
}

#[derive(Serialize)]
pub(super) struct DueAtStart {
    reminder: RecordId,
    #[serde(with = "time::serde::rfc3339")]
    occurrence: OffsetDateTime,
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

async fn due_for_agents(
    state: &AppState,
    project: Option<RecordId>,
) -> Result<Vec<DueAtStart>, ApiError> {
    let Some(project) = project else {
        return Ok(Vec::new());
    };
    let due = reminders::due(&state.database, Some(project), (state.clock)()).await?;
    Ok(due
        .into_iter()
        .filter(|reminder| matches!(reminder.who, Who::Agent | Who::Anyone))
        .map(|reminder| DueAtStart {
            reminder: reminder.id,
            occurrence: reminder.at,
        })
        .collect())
}

async fn panel_for(
    state: &AppState,
    place: &Place,
    session: Option<&str>,
    level: PanelLevel,
) -> Result<(Option<String>, String), ApiError> {
    match place {
        Place::Diary => Ok((None, String::new())),
        Place::Unclear(reason) => Ok((None, reason.clone())),
        Place::Project(id) => {
            let panel = state.store.panel(*id, session).await?;
            let text = with_archive_warning(state, render(&panel, level), level).await?;
            Ok((Some(panel.project), text))
        }
    }
}

async fn with_archive_warning(
    state: &AppState,
    text: String,
    level: PanelLevel,
) -> Result<String, ApiError> {
    if level == PanelLevel::Off || state.archive.is_none() {
        return Ok(text);
    }
    let found = archive::state(&state.database).await?;
    let Some(warning) = warning(found.as_ref(), (state.clock)()) else {
        return Ok(text);
    };
    Ok(format!("{}\n{warning}", text.trim_end()))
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
    let project_id = match place {
        Place::Project(id) => Some(id),
        Place::Diary | Place::Unclear(_) => None,
    };
    let record = match project_id {
        Some(project) => Some(
            state
                .store
                .start_session(&ctx, &params.session, project)
                .await?,
        ),
        None => None,
    };
    let (project, panel) =
        panel_for(&state, &place, Some(&params.session), params.level.into()).await?;
    let due = due_for_agents(&state, project_id).await?;
    Ok(Json(Started {
        record,
        project,
        project_id,
        panel,
        due,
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
