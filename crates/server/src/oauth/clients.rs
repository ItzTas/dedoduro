use super::fetch::FetchError;
use super::{OAuth, loopback_host};
use crate::INTERNAL;
use crate::app::AppState;
use crate::auth::random_token;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use dedoduro_core::entity::oauth_clients;
use sea_orm::sea_query::OnConflict;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DbErr, EntityTrait, PaginatorTrait, QueryFilter, Set,
};
use serde_json::{Value, json};
use thiserror::Error;
use time::{Duration, OffsetDateTime};
use url::Url;

const CLIENT_DOCUMENT_TTL: Duration = Duration::hours(24);
const UNUSED_CLIENT_AGE: Duration = Duration::hours(24);
const MAX_UNUSED_CLIENTS: u64 = 100;
const MAX_UNUSED_DOCUMENTS: u64 = 100;
const MAX_REDIRECT_URIS: usize = 10;
const MAX_REDIRECT_URI_BYTES: usize = 2048;
pub(super) const MAX_REGISTRATION_BYTES: usize = 64 * 1024;
const MAX_NAME_CHARS: usize = 100;
const UNNAMED: &str = "unnamed client";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Client {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) redirect_uris: Vec<String>,
    pub(super) metadata_document: bool,
}

#[derive(Debug, Error)]
pub(super) enum ClientRefusal {
    #[error("the client is not registered")]
    Unknown,
    #[error("the client metadata document is invalid: {0}")]
    InvalidDocument(String),
    #[error("{0}")]
    Fetch(#[from] FetchError),
    #[error("too many unused client documents are stored; try again later")]
    TooManyDocuments,
    #[error("{INTERNAL}")]
    Database(#[from] DbErr),
}

pub(super) fn is_document_id(client_id: &str) -> Option<Url> {
    let url: Url = client_id.parse().ok()?;
    (url.scheme() == "https" && url.path().len() > 1 && url.fragment().is_none()).then_some(url)
}

impl From<oauth_clients::Model> for Client {
    fn from(row: oauth_clients::Model) -> Self {
        let redirect_uris = row
            .redirect_uris
            .as_array()
            .map(|uris| {
                uris.iter()
                    .filter_map(|uri| uri.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        Self {
            id: row.id,
            name: row.name,
            redirect_uris,
            metadata_document: row.metadata_document,
        }
    }
}

pub(super) async fn client(
    state: &AppState,
    oauth: &OAuth,
    client_id: &str,
) -> Result<Client, ClientRefusal> {
    if has_control_or_space(client_id) {
        return Err(ClientRefusal::Unknown);
    }
    let row = oauth_clients::Entity::find_by_id(client_id)
        .one(&state.database)
        .await?;
    let Some(url) = is_document_id(client_id) else {
        return row
            .filter(|row| !row.metadata_document)
            .map(Client::from)
            .ok_or(ClientRefusal::Unknown);
    };
    let now = (state.clock)();
    let known = row.is_some();
    if let Some(row) = row.filter(|row| {
        row.metadata_document
            && row
                .fetched_at
                .is_some_and(|fetched| fetched + CLIENT_DOCUMENT_TTL > now)
    }) {
        return Ok(row.into());
    }
    if !known && !room_for_document(state, now).await? {
        return Err(ClientRefusal::TooManyDocuments);
    }
    let bytes = oauth.documents.fetch(&url).await?;
    let client = document_client(client_id, &bytes)?;
    let document = oauth_clients::ActiveModel {
        id: Set(client.id.clone()),
        name: Set(client.name.clone()),
        redirect_uris: Set(json!(client.redirect_uris)),
        metadata_document: Set(true),
        created_at: Set(now),
        fetched_at: Set(Some(now)),
        used_at: Set(None),
    };
    oauth_clients::Entity::insert(document)
        .on_conflict(
            OnConflict::column(oauth_clients::Column::Id)
                .update_columns([
                    oauth_clients::Column::Name,
                    oauth_clients::Column::RedirectUris,
                    oauth_clients::Column::FetchedAt,
                ])
                .to_owned(),
        )
        .exec(&state.database)
        .await?;
    Ok(client)
}

async fn room_for_document(state: &AppState, now: OffsetDateTime) -> Result<bool, DbErr> {
    oauth_clients::Entity::delete_many()
        .filter(oauth_clients::Column::MetadataDocument.eq(true))
        .filter(oauth_clients::Column::UsedAt.is_null())
        .filter(oauth_clients::Column::FetchedAt.lt(now - CLIENT_DOCUMENT_TTL))
        .exec(&state.database)
        .await?;
    let unused = oauth_clients::Entity::find()
        .filter(oauth_clients::Column::MetadataDocument.eq(true))
        .filter(oauth_clients::Column::UsedAt.is_null())
        .count(&state.database)
        .await?;
    Ok(unused < MAX_UNUSED_DOCUMENTS)
}

fn document_client(url: &str, bytes: &[u8]) -> Result<Client, ClientRefusal> {
    let invalid = |reason: &str| ClientRefusal::InvalidDocument(reason.to_owned());
    let document: Value =
        serde_json::from_slice(bytes).map_err(|_| invalid("the body is not JSON"))?;
    let Some(fields) = document.as_object() else {
        return Err(invalid("the body is not a JSON object"));
    };
    if fields.get("client_id").and_then(Value::as_str) != Some(url) {
        return Err(invalid("client_id does not equal the document URL"));
    }
    let redirect_uris =
        redirect_uris(fields.get("redirect_uris")).map_err(ClientRefusal::InvalidDocument)?;
    let name = fields
        .get("client_name")
        .and_then(Value::as_str)
        .map(flatten_name)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| invalid("client_name is required"))?;
    if fields
        .get("token_endpoint_auth_method")
        .is_some_and(|method| method != "none")
    {
        return Err(invalid("token_endpoint_auth_method must be none"));
    }
    Ok(Client {
        id: url.to_owned(),
        name,
        redirect_uris,
        metadata_document: true,
    })
}

fn redirect_uris(value: Option<&Value>) -> Result<Vec<String>, String> {
    let Some(uris) = value
        .and_then(Value::as_array)
        .filter(|uris| !uris.is_empty())
    else {
        return Err("redirect_uris must be a non-empty array".to_owned());
    };
    if uris.len() > MAX_REDIRECT_URIS {
        return Err(format!(
            "redirect_uris holds more than {MAX_REDIRECT_URIS} entries"
        ));
    }
    uris.iter()
        .map(|uri| match uri.as_str() {
            Some(uri) if valid_redirect_uri(uri) => Ok(uri.to_owned()),
            _ => Err(format!("redirect URI {uri} is not allowed")),
        })
        .collect()
}

pub(super) fn has_control_or_space(text: &str) -> bool {
    text.chars()
        .any(|character| character.is_control() || character.is_whitespace())
}

fn valid_redirect_uri(uri: &str) -> bool {
    if uri.len() > MAX_REDIRECT_URI_BYTES || has_control_or_space(uri) {
        return false;
    }
    let Ok(url) = uri.parse::<Url>() else {
        return false;
    };
    if url.fragment().is_some() {
        return false;
    }
    match url.scheme() {
        "https" => true,
        "http" => loopback_host(&url),
        _ => false,
    }
}

fn invisible(character: char) -> bool {
    matches!(
        character,
        '\u{ad}'
            | '\u{61c}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{3164}'
            | '\u{feff}'
            | '\u{e0000}'..='\u{e007f}'
    )
}

fn flatten_name(name: &str) -> String {
    let mut flat = String::new();
    for character in name.chars() {
        let character = if character.is_whitespace() {
            ' '
        } else {
            character
        };
        if character.is_control() || invisible(character) {
            continue;
        }
        if character == ' ' && flat.ends_with(' ') {
            continue;
        }
        flat.push(character);
    }
    flat.chars()
        .take(MAX_NAME_CHARS)
        .collect::<String>()
        .trim()
        .to_owned()
}

pub(super) fn redirect_allowed(client: &Client, redirect_uri: &str) -> bool {
    if client.redirect_uris.iter().any(|uri| uri == redirect_uri) {
        return true;
    }
    let Ok(requested) = redirect_uri.parse::<Url>() else {
        return false;
    };
    if requested.scheme() != "http" || !loopback_host(&requested) || requested.fragment().is_some()
    {
        return false;
    }
    client
        .redirect_uris
        .iter()
        .filter_map(|uri| uri.parse::<Url>().ok())
        .any(|registered| {
            registered.scheme() == "http"
                && registered.host_str() == requested.host_str()
                && registered.path() == requested.path()
                && registered.query() == requested.query()
        })
}

fn registration_error(status: StatusCode, error: &str, description: &str) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        axum::Json(json!({"error": error, "error_description": description})),
    )
        .into_response()
}

pub(crate) async fn register(State(state): State<AppState>, body: Bytes) -> Response {
    let Some(fields) = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|value| match value {
            Value::Object(fields) => Some(fields),
            _ => None,
        })
    else {
        return registration_error(
            StatusCode::BAD_REQUEST,
            "invalid_client_metadata",
            "the body must be a JSON object",
        );
    };
    let redirect_uris = match redirect_uris(fields.get("redirect_uris")) {
        Ok(uris) => uris,
        Err(reason) => {
            return registration_error(StatusCode::BAD_REQUEST, "invalid_redirect_uri", &reason);
        }
    };
    let name = match fields.get("client_name") {
        None | Some(Value::Null) => UNNAMED.to_owned(),
        Some(Value::String(name)) => Some(flatten_name(name))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| UNNAMED.to_owned()),
        Some(_) => {
            return registration_error(
                StatusCode::BAD_REQUEST,
                "invalid_client_metadata",
                "client_name must be a string",
            );
        }
    };
    match create_registered(&state, name, redirect_uris).await {
        Ok(Some(response)) => response,
        Ok(None) => (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::CACHE_CONTROL, "no-store")],
            axum::Json(json!({"error": "too_many_clients"})),
        )
            .into_response(),
        Err(error) => {
            tracing::error!(%error, "cannot register a client");
            registration_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", INTERNAL)
        }
    }
}

#[derive(Debug, Error)]
enum RegisterError {
    #[error(transparent)]
    Database(#[from] DbErr),
    #[error("the system cannot provide random bytes")]
    Random(#[from] getrandom::Error),
}

async fn create_registered(
    state: &AppState,
    name: String,
    redirect_uris: Vec<String>,
) -> Result<Option<Response>, RegisterError> {
    let now = (state.clock)();
    let unused = || {
        oauth_clients::Entity::find()
            .filter(oauth_clients::Column::MetadataDocument.eq(false))
            .filter(oauth_clients::Column::UsedAt.is_null())
    };
    oauth_clients::Entity::delete_many()
        .filter(oauth_clients::Column::MetadataDocument.eq(false))
        .filter(oauth_clients::Column::UsedAt.is_null())
        .filter(oauth_clients::Column::CreatedAt.lt(now - UNUSED_CLIENT_AGE))
        .exec(&state.database)
        .await?;
    if unused().count(&state.database).await? >= MAX_UNUSED_CLIENTS {
        return Ok(None);
    }
    let client_id = random_token("ddc_")?.expose().to_owned();
    oauth_clients::ActiveModel {
        id: Set(client_id.clone()),
        name: Set(name.clone()),
        redirect_uris: Set(json!(redirect_uris)),
        metadata_document: Set(false),
        created_at: Set(now),
        fetched_at: Set(None),
        used_at: Set(None),
    }
    .insert(&state.database)
    .await?;
    Ok(Some(
        (
            StatusCode::CREATED,
            [(header::CACHE_CONTROL, "no-store")],
            axum::Json(json!({
                "client_id": client_id,
                "client_id_issued_at": now.unix_timestamp(),
                "client_name": name,
                "redirect_uris": redirect_uris,
                "grant_types": ["authorization_code", "refresh_token"],
                "response_types": ["code"],
                "token_endpoint_auth_method": "none"
            })),
        )
            .into_response(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registered(uri: &str) -> Client {
        Client {
            id: "ddc_x".to_owned(),
            name: "x".to_owned(),
            redirect_uris: vec![uri.to_owned()],
            metadata_document: false,
        }
    }

    fn document(body: Value) -> Result<Client, ClientRefusal> {
        document_client(
            "https://app.example/client.json",
            body.to_string().as_bytes(),
        )
    }

    fn valid() -> Value {
        json!({
            "client_id": "https://app.example/client.json",
            "client_name": "App",
            "redirect_uris": ["https://app.example/cb"]
        })
    }

    #[test]
    fn loopback_redirect_matches_any_port() {
        let client = registered("http://localhost/callback");
        assert!(redirect_allowed(&client, "http://localhost:49152/callback"));
        assert!(!redirect_allowed(
            &client,
            "http://127.0.0.1:49152/callback"
        ));
        assert!(!redirect_allowed(&client, "http://localhost:49152/other"));
    }

    #[test]
    fn https_redirect_must_match_exactly() {
        let client = registered("https://app.example/cb");
        assert!(redirect_allowed(&client, "https://app.example/cb"));
        assert!(!redirect_allowed(&client, "https://app.example/cb/"));
        assert!(!redirect_allowed(&client, "https://app.example/cb?x=1"));
        assert!(!redirect_allowed(&client, "https://app.example:8443/cb"));
    }

    #[test]
    fn document_with_valid_fields_is_accepted() {
        let client = document(valid()).unwrap();
        assert_eq!(client.name, "App");
        assert!(client.metadata_document);
        assert_eq!(client.redirect_uris, ["https://app.example/cb"]);
    }

    #[test]
    fn document_with_other_client_id_is_refused() {
        let mut other = valid();
        other["client_id"] = json!("https://evil.example/client.json");
        assert!(matches!(
            document(other),
            Err(ClientRefusal::InvalidDocument(_))
        ));
    }

    #[test]
    fn document_without_usable_redirect_uris_is_refused() {
        let mut missing = valid();
        missing.as_object_mut().unwrap().remove("redirect_uris");
        assert!(matches!(
            document(missing),
            Err(ClientRefusal::InvalidDocument(_))
        ));
        let mut empty = valid();
        empty["redirect_uris"] = json!([]);
        assert!(matches!(
            document(empty),
            Err(ClientRefusal::InvalidDocument(_))
        ));
        let mut plain_http = valid();
        plain_http["redirect_uris"] = json!(["http://app.example/cb"]);
        assert!(matches!(
            document(plain_http),
            Err(ClientRefusal::InvalidDocument(_))
        ));
        let mut long = valid();
        long["redirect_uris"] = json!([format!("https://app.example/{}", "a".repeat(2029))]);
        assert!(matches!(
            document(long),
            Err(ClientRefusal::InvalidDocument(_))
        ));
    }

    #[test]
    fn document_with_private_key_jwt_is_refused() {
        let mut jwt = valid();
        jwt["token_endpoint_auth_method"] = json!("private_key_jwt");
        assert!(matches!(
            document(jwt),
            Err(ClientRefusal::InvalidDocument(_))
        ));
        let mut none = valid();
        none["token_endpoint_auth_method"] = json!("none");
        assert!(document(none).is_ok());
    }

    #[test]
    fn document_name_is_flattened_and_capped() {
        let mut flattened = valid();
        flattened["client_name"] = json!("Evil\nName\u{7}\r\n");
        assert_eq!(document(flattened).unwrap().name, "Evil Name");
        let mut long = valid();
        long["client_name"] = json!("é".repeat(150));
        assert_eq!(document(long).unwrap().name.chars().count(), 100);
        let mut bidi = valid();
        bidi["client_name"] = json!("Ev\u{202e}il\u{200b}  App\u{feff}");
        assert_eq!(document(bidi).unwrap().name, "Evil App");
        let mut tabbed = valid();
        tabbed["client_name"] = json!("  A\tB\u{2028}C\u{2029}D  ");
        assert_eq!(document(tabbed).unwrap().name, "A B C D");
        for space in [
            '\r', '\u{b}', '\u{c}', '\u{85}', '\u{a0}', '\u{2003}', '\u{202f}', '\u{3000}',
        ] {
            let mut spaced = valid();
            spaced["client_name"] = json!(format!("A{space}{space}B"));
            assert_eq!(document(spaced).unwrap().name, "A B", "{space:?}");
        }
        for invisible in [
            '\u{ad}',
            '\u{61c}',
            '\u{180e}',
            '\u{200b}',
            '\u{202e}',
            '\u{2060}',
            '\u{206f}',
            '\u{3164}',
            '\u{feff}',
            '\u{e0000}',
            '\u{e007f}',
        ] {
            let mut hiding = valid();
            hiding["client_name"] = json!(format!("A{invisible}B"));
            assert_eq!(document(hiding).unwrap().name, "AB", "{invisible:?}");
        }
        let mut blank = valid();
        blank["client_name"] = json!("\n\u{7}");
        assert!(matches!(
            document(blank),
            Err(ClientRefusal::InvalidDocument(_))
        ));
    }

    #[test]
    fn only_https_urls_with_a_path_are_document_ids() {
        assert!(is_document_id("https://app.example/client.json").is_some());
        assert!(is_document_id("https://app.example").is_none());
        assert!(is_document_id("http://app.example/c").is_none());
        assert!(is_document_id("ddc_abc").is_none());
    }
}
