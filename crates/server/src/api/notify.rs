use super::error::{ApiError, ApiJson, ApiQuery};
use crate::app::AppState;
use crate::auth::Principal;
use crate::mcp::params::Hook;
use crate::ops::caller;
use axum::extract::State;
use axum::{Extension, Json};
use dedoduro_core::ids::RecordId;
use dedoduro_core::model::ProjectArg;
use dedoduro_core::reminders::{self, Channel, DueReminder, Occurrence};
use dedoduro_core::resolve::resolve_arg;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

const MAX_WINDOW_SECONDS: u32 = 86_400;

#[derive(Deserialize)]
pub(super) struct ScheduleParams {
    within: u32,
}

#[derive(Serialize)]
pub(super) struct Schedule {
    #[serde(with = "time::serde::rfc3339")]
    now: OffsetDateTime,
    occurrences: Vec<Occurrence>,
}

#[derive(Deserialize)]
pub(super) struct DeliveredParams {
    reminder: RecordId,
    #[serde(with = "time::serde::rfc3339")]
    occurrence: OffsetDateTime,
    channel: Channel,
}

#[derive(Serialize)]
pub(super) struct Delivered {
    new: bool,
}

#[derive(Deserialize)]
pub(super) struct DueParams {
    #[serde(default)]
    project: Option<String>,
}

#[derive(Serialize)]
pub(super) struct Due {
    #[serde(with = "time::serde::rfc3339")]
    now: OffsetDateTime,
    reminders: Vec<DueReminder>,
}

pub(super) async fn schedule(
    State(state): State<AppState>,
    ApiQuery(params): ApiQuery<ScheduleParams>,
) -> Result<Json<Schedule>, ApiError> {
    if !(1..=MAX_WINDOW_SECONDS).contains(&params.within) {
        return Err(ApiError::invalid_argument(format!(
            "within must be a whole number of seconds from 1 to {MAX_WINDOW_SECONDS}"
        )));
    }
    let now = (state.clock)();
    let until = now + time::Duration::seconds(i64::from(params.within));
    let occurrences = reminders::schedule(&state.database, until).await?;
    Ok(Json(Schedule { now, occurrences }))
}

pub(super) async fn delivered(
    State(state): State<AppState>,
    ApiJson(params): ApiJson<DeliveredParams>,
) -> Result<Json<Delivered>, ApiError> {
    let new = reminders::delivered(
        &state.database,
        params.reminder,
        params.occurrence,
        params.channel,
        (state.clock)(),
    )
    .await?;
    Ok(Json(Delivered { new }))
}

pub(super) async fn due(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    ApiQuery(params): ApiQuery<DueParams>,
) -> Result<Json<Due>, ApiError> {
    let project = match params.project {
        Some(name) => {
            let arg = name.parse().map_or(ProjectArg::Named(name), ProjectArg::Id);
            let ctx = caller(&principal, &Hook::default(), arg.clone());
            resolve_arg(&state.database, &ctx, &arg).await?
        }
        None => None,
    };
    let now = (state.clock)();
    let reminders = reminders::due(&state.database, project, now).await?;
    Ok(Json(Due { now, reminders }))
}
