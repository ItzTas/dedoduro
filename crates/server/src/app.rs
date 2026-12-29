use crate::admin::{TokenInfo, list_tokens};
use crate::api::{self, ApiError, no_route, wrong_method};
use crate::archive::Archive;
use crate::auth::protect;
use crate::config::OidcConfig;
use crate::confirm;
use crate::mcp::Diary;
use crate::oauth::{self, ClientDocuments, HttpDocuments, OAuth};
use crate::ops::Ops;
use crate::page::Refusal;
use crate::passkey::{self, Passkeys};
use crate::storage::Storage;
use crate::upload;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use dedoduro_core::clock::Clock;
use dedoduro_core::schedule::TimeZone;
use dedoduro_core::store::{Store, StoreConfig};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use sea_orm::DatabaseConnection;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use url::Url;

#[derive(Clone)]
pub struct AppState {
    pub(crate) clock: Clock,
    pub(crate) database: DatabaseConnection,
    pub(crate) public_url: Url,
    pub(crate) store: Arc<Store>,
    pub(crate) passkeys: Arc<Passkeys>,
    pub(crate) ops: Ops,
    pub(crate) storage: Option<Storage>,
    pub(crate) archive: Option<Arc<Archive>>,
    pub(crate) oauth: Option<Arc<OAuth>>,
    pub(crate) shutdown: CancellationToken,
}

impl AppState {
    pub fn new(clock: Clock, database: DatabaseConnection, public_url: Url) -> Self {
        let store = store_in(&clock, &database, TimeZone::default());
        let oauth = oauth::issuer(&public_url)
            .map(|issuer| Arc::new(OAuth::new(issuer, Arc::new(HttpDocuments))));
        Self {
            ops: Ops::new(store.clone(), database.clone(), clock.clone()),
            store,
            passkeys: Arc::new(Passkeys::new(&public_url)),
            clock,
            database,
            public_url,
            storage: None,
            archive: None,
            oauth,
            shutdown: CancellationToken::new(),
        }
    }

    pub fn with_time_zone(self, time_zone: TimeZone) -> Self {
        let store = store_in(&self.clock, &self.database, time_zone);
        Self {
            ops: Ops::new(store.clone(), self.database.clone(), self.clock.clone()),
            store,
            ..self
        }
    }

    pub fn with_storage(self, storage: Option<Storage>) -> Self {
        Self { storage, ..self }
    }

    pub fn with_archive(self, archive: Option<Arc<Archive>>) -> Self {
        Self { archive, ..self }
    }

    pub fn with_client_documents(self, documents: Arc<dyn ClientDocuments>) -> Self {
        let oauth = self
            .oauth
            .map(|oauth| Arc::new(oauth.with_documents(documents)));
        Self { oauth, ..self }
    }

    pub fn with_oidc(self, oidc: Option<OidcConfig>) -> Self {
        let Some(config) = oidc else {
            return self;
        };
        let Some(oauth) = &self.oauth else {
            tracing::warn!(
                "[auth.oidc] is ignored: OAuth needs an https or loopback public_url without a path"
            );
            return self;
        };
        let oauth = Some(Arc::new(oauth.with_oidc(config)));
        Self { oauth, ..self }
    }

    pub fn mcp_stream_cancellation(&self) -> CancellationToken {
        self.shutdown.clone()
    }
}

fn store_in(clock: &Clock, database: &DatabaseConnection, time_zone: TimeZone) -> Arc<Store> {
    Arc::new(Store::new(
        database.clone(),
        clock.clone(),
        StoreConfig { time_zone },
    ))
}

fn mcp_hosts(public_url: &Url) -> Vec<String> {
    let mut hosts = vec![
        "localhost".to_string(),
        "127.0.0.1".to_string(),
        "[::1]".to_string(),
    ];
    let Some(host) = public_url.host_str() else {
        return hosts;
    };
    hosts.push(match public_url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    });
    hosts
}

pub fn router(state: AppState) -> Router {
    let diary = Diary::new(&state);
    let mcp = StreamableHttpService::new(
        move || Ok(diary.clone()),
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default()
            .with_allowed_hosts(mcp_hosts(&state.public_url))
            .with_cancellation_token(state.shutdown.child_token()),
    );
    let protected = Router::new()
        .route("/api/v1/tokens", get(tokens))
        .merge(api::routes())
        .merge(confirm::api_routes())
        .route_service("/mcp", mcp)
        .method_not_allowed_fallback(wrong_method)
        .fallback(no_route);
    let mut ceremonies = passkey::routes().merge(confirm::public_routes());
    if let Some(oauth) = &state.oauth {
        ceremonies = ceremonies.merge(oauth::ceremony_routes(oauth));
    }
    let ceremonies = ceremonies.route_layer(from_fn_with_state(state.clone(), same_origin));
    let public = match &state.oauth {
        Some(oauth) => Router::new().merge(oauth::routes(oauth)),
        None => Router::new(),
    };
    public
        .route("/healthz", get(healthz))
        .route("/static/passkey.js", get(script))
        .merge(upload::routes())
        .merge(ceremonies)
        .merge(protect(protected, state.clone()))
        .with_state(state)
}

fn cross_site(public_url: &Url, headers: &HeaderMap) -> bool {
    if headers
        .get("sec-fetch-site")
        .is_some_and(|site| site == "cross-site")
    {
        return true;
    }
    headers.get(header::ORIGIN).is_some_and(|origin| {
        origin.as_bytes() != public_url.origin().ascii_serialization().as_bytes()
    })
}

async fn same_origin(State(state): State<AppState>, request: Request, next: Next) -> Response {
    if request.method() == Method::POST && cross_site(&state.public_url, request.headers()) {
        return Refusal::new(StatusCode::FORBIDDEN, "cross-site requests are refused")
            .into_response();
    }
    next.run(request).await
}

async fn healthz() -> &'static str {
    "ok"
}

async fn script() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("../static/passkey.js"),
    )
}

async fn tokens(State(state): State<AppState>) -> Result<Json<Vec<TokenInfo>>, ApiError> {
    list_tokens(&state.database)
        .await
        .map(Json)
        .map_err(|error| ApiError::internal(&error, "cannot list the tokens"))
}
