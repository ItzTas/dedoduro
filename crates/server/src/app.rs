use crate::admin::{TokenInfo, list_tokens};
use crate::auth::protect;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use dedoduro_core::clock::Clock;
use sea_orm::DatabaseConnection;

#[derive(Clone)]
pub struct AppState {
    pub clock: Clock,
    pub database: DatabaseConnection,
}

pub fn router(state: AppState) -> Router {
    let protected = Router::new()
        .route("/api/v1/tokens", get(tokens))
        .fallback(not_found);
    Router::new()
        .route("/healthz", get(healthz))
        .merge(protect(protected, state.clone()))
        .with_state(state)
}

async fn not_found() -> StatusCode {
    StatusCode::NOT_FOUND
}

async fn healthz() -> &'static str {
    "ok"
}

async fn tokens(State(state): State<AppState>) -> Result<Json<Vec<TokenInfo>>, StatusCode> {
    match list_tokens(&state.database).await {
        Ok(list) => Ok(Json(list)),
        Err(error) => {
            tracing::error!(%error, "cannot list the tokens");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}
