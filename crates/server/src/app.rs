use crate::admin::{TokenInfo, list_tokens};
use crate::auth::protect;
use crate::mcp::Diary;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use dedoduro_core::clock::Clock;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use sea_orm::DatabaseConnection;
use std::sync::Arc;

#[derive(Clone)]
pub struct AppState {
    pub clock: Clock,
    pub database: DatabaseConnection,
}

pub fn router(state: AppState) -> Router {
    let diary = Diary::new(state.database.clone(), state.clock.clone());
    let mcp = StreamableHttpService::new(
        move || Ok(diary.clone()),
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default().disable_allowed_hosts(),
    );
    let protected = Router::new()
        .route("/api/v1/tokens", get(tokens))
        .route_service("/mcp", mcp)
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
