use crate::app::AppState;
use crate::auth::hash_token;
use crate::page::{Refusal, page, render};
use askama::Template;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use dedoduro_core::entity::{passkey_codes, passkeys};
use dedoduro_core::ids::PendingId;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, DbErr,
    EntityTrait, QueryFilter, Set, Statement, TransactionTrait,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Mutex, PoisonError};
use time::{Duration, OffsetDateTime};
use url::Url;
use uuid::Uuid;
use webauthn_rs::prelude::{
    AuthenticationResult, Passkey, PasskeyAuthentication, PasskeyRegistration, PublicKeyCredential,
    RegisterPublicKeyCredential, RequestChallengeResponse, Webauthn, WebauthnBuilder,
};

const CEREMONY_LIFETIME: Duration = Duration::minutes(5);
const MAX_SIGN_IN_CEREMONIES: usize = 1000;
const OWNER: Uuid = Uuid::from_u128(0x0193_9a4e_0000_7000_8000_0000_0000_d0d0);
const BAD_CODE: &str =
    "this code is unknown, used or expired; run dedodurod passkey code for a new one";
const CHECK_FAILED: &str = "the passkey check failed";
const NOT_SECURE: &str = "browsers allow passkeys only over HTTPS or on localhost, and this server's public URL is neither";

struct Ceremony<T> {
    state: T,
    expires_at: OffsetDateTime,
}

struct Ceremonies<K, T> {
    capacity: usize,
    map: Mutex<HashMap<K, Ceremony<T>>>,
}

impl<K: Clone + Eq + Hash, T> Ceremonies<K, T> {
    fn new() -> Self {
        Self::bounded(usize::MAX)
    }

    fn bounded(capacity: usize) -> Self {
        Self {
            capacity,
            map: Mutex::new(HashMap::new()),
        }
    }

    fn put(&self, key: K, state: T, expires_at: OffsetDateTime, now: OffsetDateTime) {
        let mut map = self.map.lock().unwrap_or_else(PoisonError::into_inner);
        map.retain(|_, ceremony| ceremony.expires_at > now);
        if map.len() >= self.capacity && !map.contains_key(&key) {
            let soonest = map
                .iter()
                .min_by_key(|(_, ceremony)| ceremony.expires_at)
                .map(|(key, _)| key.clone());
            if let Some(soonest) = soonest {
                map.remove(&soonest);
            }
        }
        map.insert(key, Ceremony { state, expires_at });
    }

    fn take(&self, key: &K, now: OffsetDateTime) -> Option<T> {
        let mut map = self.map.lock().unwrap_or_else(PoisonError::into_inner);
        map.remove(key)
            .filter(|ceremony| ceremony.expires_at > now)
            .map(|ceremony| ceremony.state)
    }
}

#[derive(Clone, Copy)]
pub enum CeremonyKey {
    Pending(PendingId),
    SignIn(Uuid),
}

pub struct Passkeys {
    webauthn: Option<Webauthn>,
    registrations: Ceremonies<Uuid, PasskeyRegistration>,
    confirmations: Ceremonies<PendingId, PasskeyAuthentication>,
    sign_ins: Ceremonies<Uuid, PasskeyAuthentication>,
}

fn webauthn(public_url: &Url) -> Option<Webauthn> {
    let host = public_url.domain()?;
    if public_url.scheme() != "https" && host != "localhost" {
        return None;
    }
    let origin = Url::parse(&public_url.origin().ascii_serialization()).ok()?;
    let built =
        WebauthnBuilder::new(host, &origin).and_then(|builder| builder.rp_name("dedoduro").build());
    match built {
        Ok(webauthn) => Some(webauthn),
        Err(error) => {
            tracing::warn!(%error, "passkeys are off: the public URL does not fit WebAuthn");
            None
        }
    }
}

pub struct StoredPasskey {
    pub id: Uuid,
    pub passkey: Passkey,
}

pub async fn stored(database: &DatabaseConnection) -> Result<Vec<StoredPasskey>, Refusal> {
    let rows = passkeys::Entity::find()
        .all(database)
        .await
        .map_err(|error| Refusal::internal(&error, "cannot read the passkeys"))?;
    let mut found = Vec::with_capacity(rows.len());
    for row in rows {
        let passkey = serde_json::from_value(row.credential)
            .map_err(|error| Refusal::internal(&error, "a stored passkey does not parse"))?;
        found.push(StoredPasskey {
            id: row.id,
            passkey,
        });
    }
    Ok(found)
}

impl Passkeys {
    pub fn new(public_url: &Url) -> Self {
        Self {
            webauthn: webauthn(public_url),
            registrations: Ceremonies::new(),
            confirmations: Ceremonies::new(),
            sign_ins: Ceremonies::bounded(MAX_SIGN_IN_CEREMONIES),
        }
    }

    pub fn usable(&self) -> bool {
        self.webauthn.is_some()
    }

    fn webauthn(&self) -> Result<&Webauthn, Refusal> {
        self.webauthn
            .as_ref()
            .ok_or_else(|| Refusal::new(StatusCode::CONFLICT, NOT_SECURE))
    }

    pub fn begin(
        &self,
        key: CeremonyKey,
        stored: &[StoredPasskey],
        expires_at: OffsetDateTime,
        now: OffsetDateTime,
    ) -> Result<RequestChallengeResponse, Refusal> {
        let webauthn = self.webauthn()?;
        if stored.is_empty() {
            return Err(Refusal::new(
                StatusCode::CONFLICT,
                "no passkey is registered; run dedodurod passkey code inside the container",
            ));
        }
        let keys: Vec<Passkey> = stored.iter().map(|key| key.passkey.clone()).collect();
        let (options, state) = webauthn
            .start_passkey_authentication(&keys)
            .map_err(|error| Refusal::internal(&error, "cannot start a passkey check"))?;
        let expires_at = expires_at.min(now + CEREMONY_LIFETIME);
        match key {
            CeremonyKey::Pending(id) => self.confirmations.put(id, state, expires_at, now),
            CeremonyKey::SignIn(id) => self.sign_ins.put(id, state, expires_at, now),
        }
        Ok(options)
    }

    pub async fn verify(
        &self,
        database: &DatabaseConnection,
        key: CeremonyKey,
        credential: &PublicKeyCredential,
        now: OffsetDateTime,
    ) -> Result<StoredPasskey, Refusal> {
        let result = self.end(key, credential, now)?;
        let found = stored(database)
            .await?
            .into_iter()
            .find(|stored| stored.passkey.cred_id() == result.cred_id())
            .ok_or_else(|| Refusal::new(StatusCode::FORBIDDEN, CHECK_FAILED))?;
        remember_use(database, &found, &result).await?;
        Ok(found)
    }

    fn end(
        &self,
        key: CeremonyKey,
        credential: &PublicKeyCredential,
        now: OffsetDateTime,
    ) -> Result<AuthenticationResult, Refusal> {
        let webauthn = self.webauthn()?;
        let state = match key {
            CeremonyKey::Pending(id) => self.confirmations.take(&id, now),
            CeremonyKey::SignIn(id) => self.sign_ins.take(&id, now),
        };
        let state = state.ok_or_else(|| {
            Refusal::new(
                StatusCode::BAD_REQUEST,
                "no passkey check is running for this action; start it again",
            )
        })?;
        webauthn
            .finish_passkey_authentication(credential, &state)
            .map_err(|_| Refusal::new(StatusCode::FORBIDDEN, CHECK_FAILED))
    }
}

#[derive(Template)]
#[template(path = "register.html")]
struct RegisterPage<'a> {
    code: &'a str,
}

#[derive(Deserialize)]
struct CodeQuery {
    code: String,
}

#[derive(Deserialize)]
struct Start {
    code: String,
}

#[derive(Deserialize)]
struct Finish {
    code: String,
    label: Option<String>,
    credential: RegisterPublicKeyCredential,
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/passkey/register", get(register_page))
        .route("/passkey/register/start", post(register_start))
        .route("/passkey/register/finish", post(register_finish))
}

async fn valid_code(state: &AppState, code: &str) -> Result<passkey_codes::Model, Refusal> {
    let now = (state.clock)();
    let row = passkey_codes::Entity::find()
        .filter(passkey_codes::Column::Hash.eq(hash_token(code)))
        .one(&state.database)
        .await
        .map_err(|error| Refusal::internal(&error, "cannot read the passkey codes"))?;
    row.filter(|row| row.used_at.is_none() && row.expires_at > now)
        .ok_or_else(|| Refusal::new(StatusCode::FORBIDDEN, BAD_CODE))
}

async fn register_page(State(state): State<AppState>, Query(query): Query<CodeQuery>) -> Response {
    if !state.passkeys.usable() {
        return page(StatusCode::CONFLICT, "Passkeys are off", NOT_SECURE);
    }
    if let Err(refusal) = valid_code(&state, &query.code).await {
        return refusal.page("This code does not work");
    }
    render(StatusCode::OK, &RegisterPage { code: &query.code })
}

async fn register_start(
    State(state): State<AppState>,
    Json(start): Json<Start>,
) -> Result<Json<Value>, Refusal> {
    let webauthn = state.passkeys.webauthn()?;
    let code = valid_code(&state, &start.code).await?;
    let exclude = stored(&state.database)
        .await?
        .iter()
        .map(|key| key.passkey.cred_id().clone())
        .collect();
    let (options, registration) = webauthn
        .start_passkey_registration(OWNER, "owner", "dedoduro owner", Some(exclude))
        .map_err(|error| Refusal::internal(&error, "cannot start a passkey registration"))?;
    let now = (state.clock)();
    state.passkeys.registrations.put(
        code.id,
        registration,
        code.expires_at.min(now + CEREMONY_LIFETIME),
        now,
    );
    serde_json::to_value(options)
        .map(Json)
        .map_err(|error| Refusal::internal(&error, "cannot encode the registration options"))
}

async fn register_finish(
    State(state): State<AppState>,
    Json(finish): Json<Finish>,
) -> Result<Json<Value>, Refusal> {
    let webauthn = state.passkeys.webauthn()?;
    let code = valid_code(&state, &finish.code).await?;
    let now = (state.clock)();
    let registration = state
        .passkeys
        .registrations
        .take(&code.id, now)
        .ok_or_else(|| {
            Refusal::new(
                StatusCode::BAD_REQUEST,
                "no registration is running for this code; start it again",
            )
        })?;
    let passkey = webauthn
        .finish_passkey_registration(&finish.credential, &registration)
        .map_err(|_| Refusal::new(StatusCode::FORBIDDEN, "the passkey could not be verified"))?;
    let label = finish
        .label
        .map(|label| label.trim().chars().take(100).collect::<String>())
        .filter(|label| !label.is_empty())
        .unwrap_or_else(|| "passkey".to_string());
    save(&state, &code, &label, &passkey, now).await?;
    Ok(Json(
        json!({"message": format!("passkey {label} registered; you can close this page")}),
    ))
}

fn storing(error: DbErr) -> Refusal {
    Refusal::internal(&error, "cannot store the passkey")
}

async fn save(
    state: &AppState,
    code: &passkey_codes::Model,
    label: &str,
    passkey: &Passkey,
    now: OffsetDateTime,
) -> Result<(), Refusal> {
    let credential = serde_json::to_value(passkey)
        .map_err(|error| Refusal::internal(&error, "cannot encode the passkey"))?;
    let txn = state.database.begin().await.map_err(storing)?;
    let used = txn
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE passkey_codes SET used_at = $2 WHERE id = $1 AND used_at IS NULL AND expires_at > $2",
            vec![code.id.into(), now.into()],
        ))
        .await
        .map_err(storing)?;
    if used.rows_affected() == 0 {
        return Err(Refusal::new(StatusCode::FORBIDDEN, BAD_CODE));
    }
    passkeys::ActiveModel {
        id: Set(Uuid::now_v7()),
        label: Set(label.to_string()),
        credential: Set(credential),
        created_at: Set(now),
        last_used_at: Set(None),
    }
    .insert(&txn)
    .await
    .map_err(storing)?;
    txn.commit().await.map_err(storing)
}

async fn remember_use(
    database: &DatabaseConnection,
    stored: &StoredPasskey,
    result: &AuthenticationResult,
) -> Result<(), Refusal> {
    let mut passkey = stored.passkey.clone();
    if passkey.update_credential(result) != Some(true) {
        return Ok(());
    }
    let credential = serde_json::to_value(&passkey)
        .map_err(|error| Refusal::internal(&error, "cannot encode the passkey"))?;
    passkeys::Entity::update_many()
        .col_expr(
            passkeys::Column::Credential,
            sea_orm::sea_query::Expr::value(credential),
        )
        .filter(passkeys::Column::Id.eq(stored.id))
        .exec(database)
        .await
        .map_err(|error| Refusal::internal(&error, "cannot update the passkey"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;
    use webauthn_authenticator_rs::WebauthnAuthenticator;
    use webauthn_authenticator_rs::softpasskey::SoftPasskey;

    #[test]
    fn a_flood_of_sign_ins_evicts_old_sign_ins_and_no_confirmation() {
        let origin: Url = "https://d.example".parse().unwrap();
        let passkeys = Passkeys::new(&origin);
        let webauthn = passkeys.webauthn.as_ref().unwrap();
        let mut authenticator = SoftPasskey::new(true);
        let (options, registration) = webauthn
            .start_passkey_registration(OWNER, "owner", "owner", None)
            .unwrap();
        let credential = authenticator
            .do_registration(origin.clone(), options)
            .unwrap();
        let stored = [StoredPasskey {
            id: Uuid::now_v7(),
            passkey: webauthn
                .finish_passkey_registration(&credential, &registration)
                .unwrap(),
        }];
        let start = datetime!(2026-12-15 10:00 UTC);
        let expires_at = start + Duration::minutes(10);
        let pending = CeremonyKey::Pending(PendingId::new());
        let Ok(options) = passkeys.begin(pending, &stored, expires_at, start) else {
            panic!("cannot start the confirmation");
        };
        let first = Uuid::now_v7();
        let mut ids = vec![first];
        ids.extend((0..1000).map(|_| Uuid::now_v7()));
        for (age, id) in (0..).zip(&ids) {
            let now = start + Duration::milliseconds(age);
            assert!(
                passkeys
                    .begin(CeremonyKey::SignIn(*id), &stored, expires_at, now)
                    .is_ok()
            );
        }
        let credential = authenticator
            .do_authentication(origin.clone(), options)
            .unwrap();
        assert!(passkeys.end(pending, &credential, start).is_ok());
        assert!(passkeys.sign_ins.take(&first, start).is_none());
        for id in &ids[1..] {
            assert!(passkeys.sign_ins.take(id, start).is_some());
        }
    }
}
