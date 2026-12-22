use super::OAuth;
use super::authorize::{
    SIGN_IN_LIFETIME, complete, database, gone, live_request, refuse_request, see_other,
};
use super::fetch::{FetchError, read_body};
use super::secure_or_loopback;
use crate::app::AppState;
use crate::auth::{hash_token, random_token};
use crate::config::OidcConfig;
use crate::page::Refusal;
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{AppendHeaders, IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use dedoduro_core::entity::oauth_requests;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DbBackend, DbErr, EntityTrait, QueryFilter, Statement,
};
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;
use std::time::Duration;
use thiserror::Error;
use time::OffsetDateTime;
use tokio::sync::OnceCell;
use url::Url;
use uuid::Uuid;

const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const HOST_COOKIE: &str = "__Host-dedoduro_oidc";
const LOOPBACK_COOKIE: &str = "dedoduro_oidc";
const CALLBACK_PATH: &str = "/oauth/oidc/callback";
const UNREACHABLE: &str = "cannot use the sign-in provider";
const UNUSABLE_ANSWER: &str =
    "the sign-in provider's answer could not be used; go back and try again";
const OTHER_BROWSER: &str =
    "this sign-in did not start in this browser; start it again from the app";
const UNKNOWN_SIGN_IN: &str = "this sign-in expired; start it again from the app";
const NOT_THE_OWNER: &str = "you signed in as someone who is not this diary's owner";

pub(super) struct Oidc {
    config: OidcConfig,
    provider: OnceCell<Provider>,
}

struct Provider {
    issuer: String,
    authorization_endpoint: Url,
    token_endpoint: Url,
}

#[derive(Debug, Error)]
enum OidcError {
    #[error("cannot talk to the provider")]
    Http(#[from] reqwest::Error),
    #[error("the provider answered with status {0}")]
    Status(u16),
    #[error("cannot read the provider's answer")]
    Body(#[source] FetchError),
    #[error("the discovery document is invalid")]
    Discovery,
    #[error("the discovery document names another issuer")]
    DiscoveryIssuer,
    #[error("a provider endpoint is neither https nor loopback http")]
    Endpoint,
    #[error("the provider sent no code")]
    MissingCode,
    #[error("the token answer has no ID token")]
    TokenAnswer,
    #[error("the ID token is malformed")]
    Malformed,
    #[error("the ID token comes from another issuer")]
    WrongIssuer,
    #[error("the ID token is for another audience")]
    WrongAudience,
    #[error("the ID token was issued to another party")]
    WrongAuthorizedParty,
    #[error("the ID token expired")]
    Expired,
    #[error("the ID token answers another sign-in")]
    WrongNonce,
    #[error("the ID token names someone else")]
    WrongSubject,
}

#[derive(Deserialize)]
struct Discovery {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
}

#[derive(Deserialize)]
struct TokenAnswer {
    id_token: String,
}

#[derive(Deserialize)]
struct IdClaims {
    iss: String,
    sub: String,
    aud: Audience,
    azp: Option<String>,
    exp: i64,
    nonce: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    One(String),
    Many(Vec<String>),
}

impl Audience {
    fn contains(&self, client_id: &str) -> bool {
        match self {
            Audience::One(audience) => audience == client_id,
            Audience::Many(audiences) => audiences.iter().any(|audience| audience == client_id),
        }
    }
}

struct Attempt {
    request: Uuid,
    nonce: String,
    verifier: String,
}

impl Oidc {
    pub(super) fn new(config: OidcConfig) -> Self {
        Self {
            config,
            provider: OnceCell::new(),
        }
    }

    pub(super) fn name(&self) -> &str {
        &self.config.name
    }

    pub(super) fn only(&self) -> bool {
        self.config.only
    }

    async fn provider(&self) -> Result<&Provider, OidcError> {
        self.provider
            .get_or_try_init(|| discover(&self.config.issuer))
            .await
    }
}

fn http_client() -> Result<reqwest::Client, OidcError> {
    Ok(reqwest::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()?)
}

async fn successful_body(request: reqwest::RequestBuilder) -> Result<Vec<u8>, OidcError> {
    let response = request
        .header(header::ACCEPT, "application/json")
        .send()
        .await?;
    let status = response.status();
    if !status.is_success() {
        return Err(OidcError::Status(status.as_u16()));
    }
    read_body(response).await.map_err(OidcError::Body)
}

fn endpoint(value: &str) -> Result<Url, OidcError> {
    value
        .parse()
        .ok()
        .filter(secure_or_loopback)
        .ok_or(OidcError::Endpoint)
}

async fn discover(issuer: &str) -> Result<Provider, OidcError> {
    let url = format!(
        "{}/.well-known/openid-configuration",
        issuer.trim_end_matches('/')
    );
    let body = successful_body(http_client()?.get(url)).await?;
    let found: Discovery = serde_json::from_slice(&body).map_err(|_| OidcError::Discovery)?;
    if found.issuer != issuer {
        return Err(OidcError::DiscoveryIssuer);
    }
    Ok(Provider {
        issuer: found.issuer,
        authorization_endpoint: endpoint(&found.authorization_endpoint)?,
        token_endpoint: endpoint(&found.token_endpoint)?,
    })
}

fn form_encoded(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

async fn exchange(
    config: &OidcConfig,
    provider: &Provider,
    code: &str,
    redirect_uri: &str,
    verifier: &str,
) -> Result<String, OidcError> {
    let request = http_client()?
        .post(provider.token_endpoint.clone())
        .basic_auth(
            form_encoded(&config.client_id),
            Some(form_encoded(config.client_secret.expose())),
        )
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("code_verifier", verifier),
        ]);
    let body = successful_body(request).await?;
    let answer: TokenAnswer = serde_json::from_slice(&body).map_err(|_| OidcError::TokenAnswer)?;
    Ok(answer.id_token)
}

fn claims(id_token: &str) -> Result<IdClaims, OidcError> {
    let mut segments = id_token.split('.');
    let (Some(_), Some(payload), Some(_), None) = (
        segments.next(),
        segments.next(),
        segments.next(),
        segments.next(),
    ) else {
        return Err(OidcError::Malformed);
    };
    let payload = URL_SAFE_NO_PAD
        .decode(payload)
        .map_err(|_| OidcError::Malformed)?;
    serde_json::from_slice(&payload).map_err(|_| OidcError::Malformed)
}

fn check(
    claims: &IdClaims,
    provider: &Provider,
    config: &OidcConfig,
    nonce: &str,
    now: OffsetDateTime,
) -> Result<(), OidcError> {
    if claims.iss != provider.issuer {
        return Err(OidcError::WrongIssuer);
    }
    if !claims.aud.contains(&config.client_id) {
        return Err(OidcError::WrongAudience);
    }
    if claims
        .azp
        .as_ref()
        .is_some_and(|azp| *azp != config.client_id)
    {
        return Err(OidcError::WrongAuthorizedParty);
    }
    if claims.exp <= now.unix_timestamp() {
        return Err(OidcError::Expired);
    }
    if claims.nonce.as_deref() != Some(nonce) {
        return Err(OidcError::WrongNonce);
    }
    if claims.sub != config.subject {
        return Err(OidcError::WrongSubject);
    }
    Ok(())
}

fn redirect_uri(oauth: &OAuth) -> String {
    format!("{}{CALLBACK_PATH}", oauth.issuer)
}

fn cookie_kind(oauth: &OAuth) -> (&'static str, &'static str) {
    if oauth.issuer.starts_with("https:") {
        return (HOST_COOKIE, "Secure; ");
    }
    (LOOPBACK_COOKIE, "")
}

fn cookie(oauth: &OAuth, value: &str, max_age: i64) -> String {
    let (name, secure) = cookie_kind(oauth);
    format!("{name}={value}; {secure}HttpOnly; SameSite=Lax; Path=/; Max-Age={max_age}")
}

fn browser_state<'a>(oauth: &OAuth, headers: &'a HeaderMap) -> Option<&'a str> {
    let (expected, _) = cookie_kind(oauth);
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == expected)
        .map(|(_, value)| value)
}

fn enabled(state: &AppState) -> Result<(&OAuth, &Oidc), Refusal> {
    state
        .oauth
        .as_deref()
        .and_then(|oauth| Some((oauth, oauth.oidc.as_deref()?)))
        .ok_or_else(|| Refusal::new(StatusCode::NOT_FOUND, "OIDC is off on this server"))
}

fn random() -> Result<String, Refusal> {
    random_token("")
        .map(|secret| secret.expose().to_owned())
        .map_err(|error| Refusal::internal(&error, "cannot start a sign-in"))
}

pub(super) async fn start(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Response, Refusal> {
    let (oauth, oidc) = enabled(&state)?;
    let now = (state.clock)();
    live_request(&state, id, now).await?;
    let provider = oidc.provider().await.map_err(|error| {
        tracing::warn!(?error, "cannot start the OIDC sign-in");
        Refusal::new(StatusCode::BAD_GATEWAY, UNREACHABLE)
    })?;
    let sent_state = random()?;
    let nonce = random()?;
    let verifier = random()?;
    let stored = state
        .database
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE oauth_requests SET oidc_state_hash = $3, oidc_nonce = $4, oidc_verifier = $5 WHERE id = $1 AND finished_at IS NULL AND expires_at > $2",
            vec![
                id.into(),
                now.into(),
                hash_token(&sent_state).into(),
                nonce.clone().into(),
                verifier.clone().into(),
            ],
        ))
        .await
        .map_err(database)?;
    if stored.rows_affected() != 1 {
        return Err(gone());
    }
    let mut url = provider.authorization_endpoint.clone();
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &oidc.config.client_id)
        .append_pair("redirect_uri", &redirect_uri(oauth))
        .append_pair("scope", "openid")
        .append_pair("state", &sent_state)
        .append_pair("nonce", &nonce)
        .append_pair(
            "code_challenge",
            &URL_SAFE_NO_PAD.encode(hash_token(&verifier)),
        )
        .append_pair("code_challenge_method", "S256");
    let set_cookie = cookie(oauth, &sent_state, SIGN_IN_LIFETIME.whole_seconds());
    Ok((
        AppendHeaders([(header::SET_COOKIE, set_cookie)]),
        Json(json!({"redirect": url.as_str()})),
    )
        .into_response())
}

pub(super) async fn callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let (oauth, oidc) = match enabled(&state) {
        Ok(found) => found,
        Err(refusal) => return refusal.page("Cannot sign in"),
    };
    let answer = handle_return(&state, oauth, oidc, &headers, &query)
        .await
        .unwrap_or_else(|refusal| refusal.page("Cannot sign in"));
    (
        AppendHeaders([(header::SET_COOKIE, cookie(oauth, "", 0))]),
        answer,
    )
        .into_response()
}

async fn claim(state: &AppState, sent_state: &str) -> Result<Attempt, Refusal> {
    let now = (state.clock)();
    let row = state
        .database
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE oauth_requests SET oidc_state_hash = NULL WHERE oidc_state_hash = $1 AND finished_at IS NULL AND expires_at > $2 RETURNING id, oidc_nonce, oidc_verifier",
            vec![hash_token(sent_state).into(), now.into()],
        ))
        .await
        .map_err(database)?
        .ok_or_else(|| Refusal::new(StatusCode::BAD_REQUEST, UNKNOWN_SIGN_IN))?;
    let read = || -> Result<Attempt, DbErr> {
        Ok(Attempt {
            request: row.try_get("", "id")?,
            nonce: row.try_get("", "oidc_nonce")?,
            verifier: row.try_get("", "oidc_verifier")?,
        })
    };
    read().map_err(database)
}

async fn identify(
    state: &AppState,
    oauth: &OAuth,
    oidc: &Oidc,
    attempt: &Attempt,
    code: Option<&String>,
) -> Result<(), OidcError> {
    let code = code.ok_or(OidcError::MissingCode)?;
    let provider = oidc.provider().await?;
    let id_token = exchange(
        &oidc.config,
        provider,
        code,
        &redirect_uri(oauth),
        &attempt.verifier,
    )
    .await?;
    check(
        &claims(&id_token)?,
        provider,
        &oidc.config,
        &attempt.nonce,
        (state.clock)(),
    )
}

async fn discard(state: &AppState, request: Uuid) -> Result<(), Refusal> {
    oauth_requests::Entity::delete_many()
        .filter(oauth_requests::Column::Id.eq(request))
        .filter(oauth_requests::Column::FinishedAt.is_null())
        .exec(&state.database)
        .await
        .map_err(database)?;
    Ok(())
}

async fn handle_return(
    state: &AppState,
    oauth: &OAuth,
    oidc: &Oidc,
    headers: &HeaderMap,
    query: &HashMap<String, String>,
) -> Result<Response, Refusal> {
    let sent_state = query
        .get("state")
        .filter(|sent| browser_state(oauth, headers) == Some(sent.as_str()))
        .ok_or_else(|| Refusal::new(StatusCode::BAD_REQUEST, OTHER_BROWSER))?;
    let attempt = claim(state, sent_state).await?;
    if query.contains_key("error") {
        let redirect = refuse_request(state, oauth, attempt.request).await?;
        return Ok(see_other(&redirect));
    }
    let Err(error) = identify(state, oauth, oidc, &attempt, query.get("code")).await else {
        let redirect = complete(state, oauth, attempt.request).await?;
        return Ok(see_other(&redirect));
    };
    tracing::warn!(?error, "cannot finish the OIDC sign-in");
    if !matches!(error, OidcError::WrongSubject) {
        return Err(Refusal::new(StatusCode::BAD_GATEWAY, UNUSABLE_ANSWER));
    }
    discard(state, attempt.request).await?;
    Err(Refusal::new(StatusCode::FORBIDDEN, NOT_THE_OWNER))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(payload: &str) -> String {
        format!("e30.{}.c2ln", URL_SAFE_NO_PAD.encode(payload))
    }

    #[test]
    fn claims_accept_string_or_list_audience() {
        let one = claims(&token(
            r#"{"iss":"https://id.example","sub":"s","aud":"a","exp":1}"#,
        ))
        .unwrap();
        let many = claims(&token(
            r#"{"iss":"https://id.example","sub":"s","aud":["a","b"],"azp":"a","exp":1,"nonce":"n"}"#,
        ))
        .unwrap();

        assert!(one.aud.contains("a"));
        assert!(!one.aud.contains("b"));
        assert!(many.aud.contains("b"));
        assert_eq!((one.azp, one.nonce), (None, None));
        assert_eq!(many.azp.as_deref(), Some("a"));
        assert_eq!(many.nonce.as_deref(), Some("n"));
    }

    #[test]
    fn claims_refuse_malformed_tokens() {
        let valid = r#"{"iss":"i","sub":"s","aud":"a","exp":1}"#;
        for malformed in [
            String::new(),
            "only-one".to_owned(),
            format!("e30.{}", URL_SAFE_NO_PAD.encode(valid)),
            format!("{}.extra", token(valid)),
            "e30.!!!.c2ln".to_owned(),
            "e30.eyJ9=.c2ln".to_owned(),
            token("not JSON"),
            token(r#"{"iss":"i","aud":"a","exp":1}"#),
            token(r#"{"iss":"i","sub":"s","aud":1,"exp":1}"#),
        ] {
            assert!(
                matches!(claims(&malformed), Err(OidcError::Malformed)),
                "{malformed}"
            );
        }
    }
}
