use crate::api::ApiError;
use crate::app::AppState;
use axum::Router;
use axum::extract::{Request, State};
use axum::http::header::{AUTHORIZATION, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use dedoduro_core::entity::tokens;
use dedoduro_core::ids::TokenId;
use dedoduro_core::secret::Secret;
use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, Condition, DbErr, EntityTrait, QueryFilter};
use sha2::{Digest, Sha256};
use time::{Duration, OffsetDateTime};

pub const TOKEN_PREFIX: &str = "ddr_";
const RANDOM_BYTES: usize = 32;
const LAST_USED_INTERVAL: Duration = Duration::minutes(1);

#[derive(Clone, Debug)]
pub struct Principal {
    pub token: TokenId,
    pub label: String,
}

pub fn hash_token(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

pub fn random_token(prefix: &str) -> Result<Secret, getrandom::Error> {
    let mut bytes = [0u8; RANDOM_BYTES];
    getrandom::fill(&mut bytes)?;
    Ok(Secret::new(format!(
        "{prefix}{}",
        URL_SAFE_NO_PAD.encode(bytes)
    )))
}

pub fn protect(router: Router<AppState>, state: AppState) -> Router<AppState> {
    router.layer(from_fn_with_state(state, authenticate))
}

async fn authenticate(State(state): State<AppState>, mut request: Request, next: Next) -> Response {
    let Some(token) = bearer(request.headers()) else {
        return unauthorized(&state);
    };
    match principal(&state, token).await {
        Ok(Some(principal)) => {
            request.extensions_mut().insert(principal);
            next.run(request).await
        }
        Ok(None) => unauthorized(&state),
        Err(error) if request.uri().path().starts_with("/api/v1/") => {
            ApiError::internal(&error, "cannot check the token").into_response()
        }
        Err(error) => {
            tracing::error!(%error, "cannot check the token");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(AUTHORIZATION).iter();
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }
    let value = value.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") || !token.starts_with(TOKEN_PREFIX) {
        return None;
    }
    Some(token)
}

fn unauthorized(state: &AppState) -> Response {
    let challenge = state
        .oauth
        .as_ref()
        .map_or_else(|| "Bearer".to_owned(), |oauth| oauth.challenge());
    (
        StatusCode::UNAUTHORIZED,
        [(WWW_AUTHENTICATE, challenge)],
        "unauthorized",
    )
        .into_response()
}

async fn principal(state: &AppState, token: &str) -> Result<Option<Principal>, DbErr> {
    let found = tokens::Entity::find()
        .filter(tokens::Column::Hash.eq(hash_token(token)))
        .one(&state.database)
        .await?;
    let Some(found) = found.filter(|row| row.revoked_at.is_none()) else {
        return Ok(None);
    };
    record_use(state, &found).await;
    Ok(Some(Principal {
        token: found.id.into(),
        label: found.label,
    }))
}

async fn record_use(state: &AppState, row: &tokens::Model) {
    let now: OffsetDateTime = (state.clock)();
    let threshold = now - LAST_USED_INTERVAL;
    if row.last_used_at.is_some_and(|used| used > threshold) {
        return;
    }
    let stale = Condition::any()
        .add(tokens::Column::LastUsedAt.is_null())
        .add(tokens::Column::LastUsedAt.lte(threshold));
    let updated = tokens::Entity::update_many()
        .col_expr(tokens::Column::LastUsedAt, Expr::value(now))
        .filter(tokens::Column::Id.eq(row.id))
        .filter(stale)
        .exec(&state.database)
        .await;
    if let Err(error) = updated {
        tracing::warn!(%error, "cannot record the token use");
    }
}
