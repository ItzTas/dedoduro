use super::clients::{
    Client, ClientRefusal, client, has_control_or_space, is_document_id, redirect_allowed,
};
use super::oidc::Oidc;
use super::{OAuth, loopback_host, normalize_resource, resources};
use crate::app::AppState;
use crate::auth::{hash_token, random_token};
use crate::page::{Refusal, render};
use crate::passkey::{CeremonyKey, stored};
use askama::Template;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use dedoduro_core::entity::{oauth_codes, oauth_requests};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DbBackend, DbErr, EntityTrait, QueryFilter,
    Set, Statement, TransactionTrait,
};
use serde::Deserialize;
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime};
use url::Url;
use uuid::Uuid;
use webauthn_rs::prelude::PublicKeyCredential;

pub(super) const SIGN_IN_LIFETIME: Duration = Duration::minutes(10);
const CODE_LIFETIME: Duration = Duration::minutes(10);
const MAX_UNFINISHED_REQUESTS: i64 = 1000;
const MAX_STATE_BYTES: usize = 2048;
const CHALLENGE_CHARS: usize = 43;
const SELF_REGISTERED: &str = "registered itself; its name is not verified";
pub(super) const EXPIRED: &str = "this sign-in expired; start it again from the app";

#[derive(Template)]
#[template(path = "authorize.html")]
struct AuthorizePage<'a> {
    id: Uuid,
    client: &'a str,
    origin: String,
    redirect_host: String,
    loopback: bool,
    passkey: bool,
    registered: bool,
    oidc: Option<&'a str>,
    offers_passkey: bool,
}

#[derive(Deserialize)]
pub(super) struct Authorization {
    response_type: Option<String>,
    client_id: Option<String>,
    redirect_uri: Option<String>,
    code_challenge: Option<String>,
    code_challenge_method: Option<String>,
    state: Option<String>,
    resource: Option<String>,
}

pub(super) fn ceremony_routes() -> Router<AppState> {
    Router::new()
        .route("/oauth/authorize/{id}/start", post(start))
        .route("/oauth/authorize/{id}/finish", post(finish))
        .route("/oauth/authorize/{id}/deny", post(deny))
}

fn enabled(state: &AppState) -> Result<&OAuth, Refusal> {
    state
        .oauth
        .as_deref()
        .ok_or_else(|| Refusal::new(StatusCode::NOT_FOUND, "OAuth is off on this server"))
}

pub(super) fn gone() -> Refusal {
    Refusal::new(StatusCode::GONE, EXPIRED)
}

pub(super) fn database(error: DbErr) -> Refusal {
    Refusal::internal(&error, "cannot update a sign-in")
}

fn callback(oauth: &OAuth, redirect_uri: &Url, state: Option<&str>, pairs: &[(&str, &str)]) -> Url {
    let mut url = redirect_uri.clone();
    {
        let mut query = url.query_pairs_mut();
        for (name, value) in pairs {
            query.append_pair(name, value);
        }
        if let Some(state) = state {
            query.append_pair("state", state);
        }
        query.append_pair("iss", &oauth.issuer);
    }
    url
}

pub(super) fn see_other(url: &Url) -> Response {
    (
        StatusCode::SEE_OTHER,
        [
            (header::LOCATION, url.as_str()),
            (header::CACHE_CONTROL, "no-store"),
        ],
    )
        .into_response()
}

fn error_redirect(
    oauth: &OAuth,
    redirect_uri: &Url,
    query: &Authorization,
    error: &str,
    description: Option<&str>,
) -> Response {
    let mut pairs = vec![("error", error)];
    if let Some(description) = description {
        pairs.push(("error_description", description));
    }
    see_other(&callback(
        oauth,
        redirect_uri,
        query.state.as_deref(),
        &pairs,
    ))
}

async fn known_client<'a>(
    state: &AppState,
    oauth: &OAuth,
    query: &'a Authorization,
) -> Result<(Client, &'a str, Url), Refusal> {
    let Some(client_id) = query.client_id.as_deref() else {
        return Err(Refusal::new(
            StatusCode::BAD_REQUEST,
            "client_id is missing",
        ));
    };
    let found = client(state, oauth, client_id)
        .await
        .map_err(|refusal| match refusal {
            ClientRefusal::Database(error) => Refusal::internal(&error, "cannot read the client"),
            other => Refusal::new(StatusCode::BAD_REQUEST, other.to_string()),
        })?;
    let redirect_uri = query
        .redirect_uri
        .as_deref()
        .filter(|uri| !has_control_or_space(uri))
        .filter(|uri| redirect_allowed(&found, uri))
        .and_then(|uri| Some((uri, uri.parse::<Url>().ok()?)))
        .ok_or_else(|| {
            Refusal::new(
                StatusCode::BAD_REQUEST,
                "redirect_uri is missing or is not registered for this client",
            )
        })?;
    let (sent, parsed) = redirect_uri;
    Ok((found, sent, parsed))
}

fn refused_state(state: &str) -> Option<&'static str> {
    if state.len() > MAX_STATE_BYTES {
        return Some("state is longer than 2048 bytes");
    }
    state
        .contains('\0')
        .then_some("state contains a NUL character")
}

fn s256_challenge(challenge: &str) -> bool {
    challenge.len() == CHALLENGE_CHARS
        && challenge
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn origin_of(client: &Client) -> String {
    if !client.metadata_document {
        return SELF_REGISTERED.to_owned();
    }
    is_document_id(&client.id)
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_else(|| client.id.clone())
}

fn host_of(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

pub(super) async fn authorize(
    State(state): State<AppState>,
    Query(query): Query<Authorization>,
) -> Response {
    match prepare(&state, &query).await {
        Ok(response) => response,
        Err(refusal) => refusal.page("Cannot sign in"),
    }
}

async fn prepare(state: &AppState, query: &Authorization) -> Result<Response, Refusal> {
    let oauth = enabled(state)?;
    let (found, sent_redirect_uri, redirect_uri) = known_client(state, oauth, query).await?;
    if let Some(description) = query.state.as_deref().and_then(refused_state) {
        let url = callback(
            oauth,
            &redirect_uri,
            None,
            &[
                ("error", "invalid_request"),
                ("error_description", description),
            ],
        );
        return Ok(see_other(&url));
    }
    if query.response_type.as_deref() != Some("code") {
        return Ok(error_redirect(
            oauth,
            &redirect_uri,
            query,
            "unsupported_response_type",
            None,
        ));
    }
    let Some(code_challenge) = query.code_challenge.as_deref().filter(|challenge| {
        query.code_challenge_method.as_deref() == Some("S256") && s256_challenge(challenge)
    }) else {
        return Ok(error_redirect(
            oauth,
            &redirect_uri,
            query,
            "invalid_request",
            Some("PKCE with S256 is required"),
        ));
    };
    let resource = match query.resource.as_deref() {
        None => format!("{}/mcp", oauth.issuer),
        Some(value) => {
            let Some(resource) = normalize_resource(value)
                .filter(|resource| resources(&oauth.issuer).contains(resource))
            else {
                return Ok(error_redirect(
                    oauth,
                    &redirect_uri,
                    query,
                    "invalid_target",
                    None,
                ));
            };
            resource
        }
    };
    let registered = !stored(&state.database).await?.is_empty();
    let now = (state.clock)();
    oauth_requests::Entity::delete_many()
        .filter(oauth_requests::Column::FinishedAt.is_null())
        .filter(oauth_requests::Column::ExpiresAt.lte(now))
        .exec(&state.database)
        .await
        .map_err(database)?;
    let id = Uuid::now_v7();
    oauth_requests::ActiveModel {
        id: Set(id),
        client_id: Set(found.id.clone()),
        redirect_uri: Set(sent_redirect_uri.to_owned()),
        code_challenge: Set(code_challenge.to_owned()),
        state: Set(query.state.clone()),
        resource: Set(resource),
        created_at: Set(now),
        expires_at: Set(now + SIGN_IN_LIFETIME),
        oidc_state_hash: Set(None),
        oidc_nonce: Set(None),
        oidc_verifier: Set(None),
        finished_at: Set(None),
    }
    .insert(&state.database)
    .await
    .map_err(database)?;
    drop_oldest_unfinished(&state.database).await?;
    Ok(render(
        StatusCode::OK,
        &AuthorizePage {
            id,
            client: &found.name,
            origin: origin_of(&found),
            redirect_host: host_of(&redirect_uri),
            loopback: loopback_host(&redirect_uri),
            passkey: state.passkeys.usable(),
            registered,
            oidc: oauth.oidc.as_deref().map(Oidc::name),
            offers_passkey: !oauth.oidc.as_deref().is_some_and(Oidc::only),
        },
    ))
}

async fn drop_oldest_unfinished(connection: &impl ConnectionTrait) -> Result<(), Refusal> {
    connection
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM oauth_requests WHERE finished_at IS NULL AND id IN (SELECT id FROM oauth_requests WHERE finished_at IS NULL ORDER BY created_at DESC, id DESC OFFSET $1)",
            vec![MAX_UNFINISHED_REQUESTS.into()],
        ))
        .await
        .map_err(database)?;
    Ok(())
}

pub(super) async fn live_request(
    state: &AppState,
    id: Uuid,
    now: OffsetDateTime,
) -> Result<oauth_requests::Model, Refusal> {
    oauth_requests::Entity::find_by_id(id)
        .one(&state.database)
        .await
        .map_err(database)?
        .filter(|request| request.finished_at.is_none() && request.expires_at > now)
        .ok_or_else(gone)
}

async fn close_request(
    connection: &impl ConnectionTrait,
    id: Uuid,
    now: OffsetDateTime,
) -> Result<bool, Refusal> {
    let closed = connection
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE oauth_requests SET finished_at = $2 WHERE id = $1 AND finished_at IS NULL AND expires_at > $2",
            vec![id.into(), now.into()],
        ))
        .await
        .map_err(database)?;
    Ok(closed.rows_affected() == 1)
}

fn stored_redirect(redirect_uri: &str) -> Result<Url, Refusal> {
    redirect_uri
        .parse()
        .map_err(|error| Refusal::internal(&error, "a stored redirect URI does not parse"))
}

async fn start(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, Refusal> {
    let now = (state.clock)();
    let request = live_request(&state, id, now).await?;
    let keys = stored(&state.database).await?;
    let options = state
        .passkeys
        .begin(CeremonyKey::SignIn(id), &keys, request.expires_at, now)?;
    serde_json::to_value(options)
        .map(Json)
        .map_err(|error| Refusal::internal(&error, "cannot encode the passkey options"))
}

async fn finish(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(credential): Json<PublicKeyCredential>,
) -> Result<Json<Value>, Refusal> {
    let oauth = enabled(&state)?;
    let now = (state.clock)();
    live_request(&state, id, now).await?;
    state
        .passkeys
        .verify(&state.database, CeremonyKey::SignIn(id), &credential, now)
        .await?;
    let redirect = complete(&state, oauth, id).await?;
    Ok(Json(json!({"redirect": redirect.as_str()})))
}

async fn deny(State(state): State<AppState>, Path(id): Path<Uuid>) -> Result<Json<Value>, Refusal> {
    let redirect = refuse_request(&state, enabled(&state)?, id).await?;
    Ok(Json(json!({"redirect": redirect.as_str()})))
}

pub(super) async fn refuse_request(
    state: &AppState,
    oauth: &OAuth,
    id: Uuid,
) -> Result<Url, Refusal> {
    let now = (state.clock)();
    let denied = state
        .database
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM oauth_requests WHERE id = $1 AND finished_at IS NULL AND expires_at > $2 RETURNING redirect_uri, state",
            vec![id.into(), now.into()],
        ))
        .await
        .map_err(database)?
        .ok_or_else(gone)?;
    let redirect_uri: String = denied.try_get("", "redirect_uri").map_err(database)?;
    let request_state: Option<String> = denied.try_get("", "state").map_err(database)?;
    Ok(callback(
        oauth,
        &stored_redirect(&redirect_uri)?,
        request_state.as_deref(),
        &[("error", "access_denied")],
    ))
}

pub(crate) async fn complete(
    state: &AppState,
    oauth: &OAuth,
    request: Uuid,
) -> Result<Url, Refusal> {
    let now = (state.clock)();
    let code = random_token("ddk_")
        .map_err(|error| Refusal::internal(&error, "cannot make an authorization code"))?;
    let txn = state.database.begin().await.map_err(database)?;
    if !close_request(&txn, request, now).await? {
        return Err(gone());
    }
    let row = oauth_requests::Entity::find_by_id(request)
        .one(&txn)
        .await
        .map_err(database)?
        .ok_or_else(gone)?;
    oauth_codes::ActiveModel {
        hash: Set(hash_token(code.expose())),
        request_id: Set(request),
        expires_at: Set(now + CODE_LIFETIME),
        used_at: Set(None),
        token_id: Set(None),
    }
    .insert(&txn)
    .await
    .map_err(database)?;
    txn.commit().await.map_err(database)?;
    Ok(callback(
        oauth,
        &stored_redirect(&row.redirect_uri)?,
        row.state.as_deref(),
        &[("code", code.expose())],
    ))
}
