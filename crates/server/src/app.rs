use axum::Router;
use axum::routing::get;
use dedoduro_core::clock::Clock;

#[derive(Clone)]
pub struct AppState {
    pub clock: Clock,
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .with_state(state)
}

async fn healthz() -> &'static str {
    "ok"
}
