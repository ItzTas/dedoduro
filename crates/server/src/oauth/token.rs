use super::clients::has_control_or_space;
use super::normalize_resource;
use crate::INTERNAL;
use crate::app::AppState;
use crate::auth::{ACCESS_TOKEN_PREFIX, hash_token, random_token};
use axum::extract::State;
use axum::extract::rejection::FormRejection;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Form, Json};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use dedoduro_core::entity::oauth_tokens::TokenKind;
use dedoduro_core::entity::{
    oauth_clients, oauth_codes, oauth_grants, oauth_requests, oauth_tokens, tokens,
};
use dedoduro_core::ids::TokenId;
use dedoduro_core::secret::Secret;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DbErr, EntityTrait, QueryFilter, Set,
    TransactionTrait,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::error::Error as _;
use thiserror::Error;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

const ACCESS_TOKEN_LIFETIME: Duration = Duration::hours(1);
const REFRESH_TOKEN_LIFETIME: Duration = Duration::days(30);
const EXPIRED_ROW_AGE: Duration = Duration::days(1);
const REFRESH_TOKEN_PREFIX: &str = "ddf_";

#[derive(Debug, Error)]
enum TokenError {
    #[error("{0}")]
    InvalidRequest(&'static str),
    #[error("{0} is missing")]
    MissingParameter(&'static str),
    #[error("the client is not registered")]
    InvalidClient,
    #[error("the code or refresh token is invalid, expired, revoked or already used")]
    InvalidGrant,
    #[error("grant_type must be authorization_code or refresh_token")]
    UnsupportedGrantType,
    #[error("database error")]
    Database(#[from] DbErr),
    #[error("the system cannot provide random bytes")]
    Random(#[from] getrandom::Error),
}

impl TokenError {
    fn status_and_body(&self) -> (StatusCode, Value) {
        let described = |error: &str| {
            (
                StatusCode::BAD_REQUEST,
                json!({"error": error, "error_description": self.to_string()}),
            )
        };
        match self {
            Self::InvalidRequest(_) | Self::MissingParameter(_) => described("invalid_request"),
            Self::InvalidGrant => described("invalid_grant"),
            Self::UnsupportedGrantType => described("unsupported_grant_type"),
            Self::InvalidClient => (StatusCode::UNAUTHORIZED, json!({"error": "invalid_client"})),
            Self::Database(_) | Self::Random(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"error": "server_error", "error_description": INTERNAL}),
            ),
        }
    }
}

impl IntoResponse for TokenError {
    fn into_response(self) -> Response {
        if let Some(error) = self.source() {
            tracing::error!(%error, "cannot issue tokens");
        }
        let (status, body) = self.status_and_body();
        uncached(status, body)
    }
}

fn uncached(status: StatusCode, body: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

struct Issued {
    access: Secret,
    refresh: Secret,
}

struct Parameters(HashMap<String, String>);

impl Parameters {
    fn read(pairs: Vec<(String, String)>) -> Result<Self, TokenError> {
        let mut parameters = HashMap::new();
        for (name, value) in pairs.into_iter().filter(|(_, value)| !value.is_empty()) {
            if parameters.insert(name, value).is_some() {
                return Err(TokenError::InvalidRequest("a parameter is repeated"));
            }
        }
        Ok(Self(parameters))
    }

    fn optional(&self, name: &str) -> Option<&str> {
        self.0.get(name).map(String::as_str)
    }

    fn required(&self, name: &'static str) -> Result<&str, TokenError> {
        self.optional(name)
            .ok_or(TokenError::MissingParameter(name))
    }
}

pub(super) async fn token(
    State(state): State<AppState>,
    form: Result<Form<Vec<(String, String)>>, FormRejection>,
) -> Response {
    match answer(&state, form).await {
        Ok(issued) => uncached(
            StatusCode::OK,
            json!({
                "access_token": issued.access.expose(),
                "token_type": "Bearer",
                "expires_in": ACCESS_TOKEN_LIFETIME.whole_seconds(),
                "refresh_token": issued.refresh.expose()
            }),
        ),
        Err(error) => error.into_response(),
    }
}

async fn answer(
    state: &AppState,
    form: Result<Form<Vec<(String, String)>>, FormRejection>,
) -> Result<Issued, TokenError> {
    let now = (state.clock)();
    delete_expired(&state.database, now).await?;
    let Ok(Form(pairs)) = form else {
        return Err(TokenError::InvalidRequest(
            "the body must be a URL-encoded form",
        ));
    };
    let parameters = Parameters::read(pairs)?;
    match parameters.required("grant_type")? {
        "authorization_code" => exchange(state, &parameters, now).await,
        "refresh_token" => refresh(state, &parameters, now).await,
        _ => Err(TokenError::UnsupportedGrantType),
    }
}

async fn delete_expired(
    connection: &impl ConnectionTrait,
    now: OffsetDateTime,
) -> Result<(), DbErr> {
    let before = now - EXPIRED_ROW_AGE;
    oauth_tokens::Entity::delete_many()
        .filter(oauth_tokens::Column::ExpiresAt.lt(before))
        .exec(connection)
        .await?;
    oauth_requests::Entity::delete_many()
        .filter(oauth_requests::Column::ExpiresAt.lt(before))
        .exec(connection)
        .await?;
    Ok(())
}

async fn stored_client(
    connection: &impl ConnectionTrait,
    client_id: &str,
) -> Result<oauth_clients::Model, TokenError> {
    if has_control_or_space(client_id) {
        return Err(TokenError::InvalidClient);
    }
    oauth_clients::Entity::find_by_id(client_id)
        .one(connection)
        .await?
        .ok_or(TokenError::InvalidClient)
}

fn same_resource(given: Option<&str>, granted: &str) -> bool {
    given.is_none_or(|value| normalize_resource(value).as_deref() == Some(granted))
}

async fn exchange(
    state: &AppState,
    parameters: &Parameters,
    now: OffsetDateTime,
) -> Result<Issued, TokenError> {
    let code = parameters.required("code")?;
    let redirect_uri = parameters.optional("redirect_uri");
    let client_id = parameters.required("client_id")?;
    let verifier = parameters.required("code_verifier")?;
    let client = stored_client(&state.database, client_id).await?;
    let hash = hash_token(code);
    let code = oauth_codes::Entity::find_by_id(hash.clone())
        .one(&state.database)
        .await?
        .filter(|code| code.used_at.is_some() || code.expires_at > now)
        .ok_or(TokenError::InvalidGrant)?;
    let request = oauth_requests::Entity::find_by_id(code.request_id)
        .one(&state.database)
        .await?
        .ok_or(TokenError::InvalidGrant)?;
    let matches = request.client_id == client.id
        && redirect_uri.is_none_or(|uri| uri == request.redirect_uri)
        && request.code_challenge == URL_SAFE_NO_PAD.encode(hash_token(verifier))
        && same_resource(parameters.optional("resource"), &request.resource);
    if !matches {
        return Err(TokenError::InvalidGrant);
    }
    let txn = state.database.begin().await?;
    let used = oauth_clients::Entity::update_many()
        .col_expr(oauth_clients::Column::UsedAt, Expr::value(now))
        .filter(oauth_clients::Column::Id.eq(client.id.as_str()))
        .exec(&txn)
        .await?;
    if used.rows_affected == 0 {
        return Err(TokenError::InvalidGrant);
    }
    let claimed = oauth_codes::Entity::update_many()
        .col_expr(oauth_codes::Column::UsedAt, Expr::value(now))
        .filter(oauth_codes::Column::Hash.eq(hash.clone()))
        .filter(oauth_codes::Column::UsedAt.is_null())
        .exec(&txn)
        .await?;
    if claimed.rows_affected == 0 {
        let grant = oauth_codes::Entity::find_by_id(hash)
            .one(&txn)
            .await?
            .and_then(|code| code.token_id);
        if let Some(grant) = grant {
            revoke(&txn, grant, now).await?;
        }
        txn.commit().await?;
        return Err(TokenError::InvalidGrant);
    }
    let grant = create_grant(&txn, &client, request.resource, now).await?;
    let issued = issue(&txn, grant, now).await?;
    oauth_codes::Entity::update_many()
        .col_expr(oauth_codes::Column::TokenId, Expr::value(grant))
        .filter(oauth_codes::Column::Hash.eq(hash))
        .exec(&txn)
        .await?;
    txn.commit().await?;
    Ok(issued)
}

async fn refresh(
    state: &AppState,
    parameters: &Parameters,
    now: OffsetDateTime,
) -> Result<Issued, TokenError> {
    let token = parameters.required("refresh_token")?;
    let client_id = parameters.required("client_id")?;
    let client = stored_client(&state.database, client_id).await?;
    let hash = hash_token(token);
    let found = oauth_tokens::Entity::find_by_id(hash.clone())
        .one(&state.database)
        .await?
        .filter(|found| {
            found.kind == TokenKind::Refresh && (found.used_at.is_some() || found.expires_at > now)
        })
        .ok_or(TokenError::InvalidGrant)?;
    let grant = oauth_grants::Entity::find_by_id(found.token_id)
        .one(&state.database)
        .await?
        .filter(|grant| {
            grant.client_id == client.id
                && same_resource(parameters.optional("resource"), &grant.resource)
        })
        .ok_or(TokenError::InvalidGrant)?;
    tokens::Entity::find_by_id(grant.token_id)
        .one(&state.database)
        .await?
        .filter(|row| row.revoked_at.is_none())
        .ok_or(TokenError::InvalidGrant)?;
    let txn = state.database.begin().await?;
    let claimed = oauth_tokens::Entity::update_many()
        .col_expr(oauth_tokens::Column::UsedAt, Expr::value(now))
        .filter(oauth_tokens::Column::Hash.eq(hash))
        .filter(oauth_tokens::Column::UsedAt.is_null())
        .exec(&txn)
        .await?;
    if claimed.rows_affected == 0 {
        revoke(&txn, grant.token_id, now).await?;
        txn.commit().await?;
        return Err(TokenError::InvalidGrant);
    }
    let issued = issue(&txn, grant.token_id, now).await?;
    txn.commit().await?;
    Ok(issued)
}

async fn revoke(
    connection: &impl ConnectionTrait,
    grant: Uuid,
    now: OffsetDateTime,
) -> Result<(), DbErr> {
    tokens::Entity::update_many()
        .col_expr(tokens::Column::RevokedAt, Expr::value(now))
        .filter(tokens::Column::Id.eq(grant))
        .filter(tokens::Column::RevokedAt.is_null())
        .exec(connection)
        .await?;
    Ok(())
}

async fn create_grant(
    connection: &impl ConnectionTrait,
    client: &oauth_clients::Model,
    resource: String,
    now: OffsetDateTime,
) -> Result<Uuid, TokenError> {
    connection
        .execute_unprepared("SELECT pg_advisory_xact_lock(hashtext('oauth_grant_label'))")
        .await?;
    let taken: Vec<String> = tokens::Entity::find()
        .filter(tokens::Column::RevokedAt.is_null())
        .all(connection)
        .await?
        .into_iter()
        .map(|row| row.label)
        .collect();
    let id: Uuid = TokenId::new().into();
    tokens::ActiveModel {
        id: Set(id),
        label: Set(grant_label(&taken, &client.name)),
        hash: Set(hash_token(random_token("")?.expose())),
        client: Set(Some(client.name.clone())),
        created_at: Set(now),
        last_used_at: Set(None),
        revoked_at: Set(None),
    }
    .insert(connection)
    .await?;
    oauth_grants::ActiveModel {
        token_id: Set(id),
        client_id: Set(client.id.clone()),
        resource: Set(resource),
    }
    .insert(connection)
    .await?;
    Ok(id)
}

fn grant_label(taken: &[String], name: &str) -> String {
    let mut label = name.to_owned();
    let mut number = 1;
    while taken.contains(&label) {
        number += 1;
        label = format!("{name} ({number})");
    }
    label
}

async fn issue(
    connection: &impl ConnectionTrait,
    grant: Uuid,
    now: OffsetDateTime,
) -> Result<Issued, TokenError> {
    let issued = Issued {
        access: random_token(ACCESS_TOKEN_PREFIX)?,
        refresh: random_token(REFRESH_TOKEN_PREFIX)?,
    };
    let row = |token: &Secret, kind, lifetime| oauth_tokens::ActiveModel {
        hash: Set(hash_token(token.expose())),
        token_id: Set(grant),
        kind: Set(kind),
        created_at: Set(now),
        expires_at: Set(now + lifetime),
        used_at: Set(None),
    };
    oauth_tokens::Entity::insert_many([
        row(&issued.access, TokenKind::Access, ACCESS_TOKEN_LIFETIME),
        row(&issued.refresh, TokenKind::Refresh, REFRESH_TOKEN_LIFETIME),
    ])
    .exec(connection)
    .await?;
    Ok(issued)
}
