mod authorize;
mod clients;
mod fetch;
mod token;

use crate::app::AppState;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use std::sync::Arc;
use url::Url;

pub(crate) use fetch::HttpDocuments;
pub use fetch::{ClientDocuments, FetchError};

const LOOPBACK_HOSTS: [&str; 3] = ["localhost", "127.0.0.1", "[::1]"];

fn loopback_host(url: &Url) -> bool {
    url.host_str()
        .is_some_and(|host| LOOPBACK_HOSTS.contains(&host))
}

pub(crate) struct OAuth {
    pub(crate) issuer: String,
    documents: Arc<dyn ClientDocuments>,
}

impl OAuth {
    pub(crate) fn new(issuer: String, documents: Arc<dyn ClientDocuments>) -> Self {
        Self { issuer, documents }
    }

    pub(crate) fn challenge(&self) -> String {
        format!(
            "Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\"",
            self.issuer
        )
    }
}

pub(crate) fn issuer(public_url: &Url) -> Option<String> {
    let secure = match public_url.scheme() {
        "https" => true,
        "http" => loopback_host(public_url),
        _ => false,
    };
    let bare =
        public_url.path() == "/" && public_url.query().is_none() && public_url.fragment().is_none();
    (secure && bare).then(|| public_url.origin().ascii_serialization())
}

pub(crate) fn resources(issuer: &str) -> [String; 2] {
    [issuer.to_owned(), format!("{issuer}/mcp")]
}

fn normalize_resource(value: &str) -> Option<String> {
    let url: Url = value.parse().ok()?;
    if url.fragment().is_some() {
        return None;
    }
    let text = url.as_str();
    Some(text.strip_suffix('/').unwrap_or(text).to_owned())
}

fn protected_resource(issuer: &str, resource: &str) -> Value {
    json!({
        "resource": resource,
        "authorization_servers": [issuer],
        "bearer_methods_supported": ["header"],
        "resource_name": "dedoduro"
    })
}

fn authorization_server(issuer: &str) -> Value {
    json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{issuer}/oauth/authorize"),
        "token_endpoint": format!("{issuer}/oauth/token"),
        "registration_endpoint": format!("{issuer}/oauth/register"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "client_id_metadata_document_supported": true,
        "authorization_response_iss_parameter_supported": true
    })
}

pub(crate) fn routes(issuer: &str) -> Router<AppState> {
    let [root, mcp] = resources(issuer);
    let root = protected_resource(issuer, &root);
    let mcp = protected_resource(issuer, &mcp);
    let server = authorization_server(issuer);
    Router::new()
        .route(
            "/.well-known/oauth-protected-resource",
            get(move || async move { Json(root) }),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(move || async move { Json(mcp) }),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(move || async move { Json(server) }),
        )
        .route("/oauth/register", post(clients::register))
        .route("/oauth/authorize", get(authorize::authorize))
        .route("/oauth/token", post(token::token))
}

pub(crate) fn ceremony_routes() -> Router<AppState> {
    authorize::ceremony_routes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issuer_needs_https_or_loopback_at_the_root() {
        for (public_url, expected) in [
            ("https://d.example", Some("https://d.example")),
            ("https://d.example/", Some("https://d.example")),
            ("https://d.example/sub", None),
            ("https://d.example/?a=1", None),
            ("http://d.example", None),
            ("http://localhost:8080", Some("http://localhost:8080")),
            ("http://dedoduro.lan:8080", None),
        ] {
            let url: Url = public_url.parse().unwrap();
            assert_eq!(issuer(&url).as_deref(), expected, "{public_url}");
        }
    }

    #[test]
    fn resource_normalization_lowercases_host_and_drops_one_slash() {
        assert_eq!(
            normalize_resource("HTTPS://Dedoduro.Test/mcp/").as_deref(),
            Some("https://dedoduro.test/mcp")
        );
        assert_eq!(
            normalize_resource("https://dedoduro.test/").as_deref(),
            Some("https://dedoduro.test")
        );
        assert_eq!(normalize_resource("https://dedoduro.test/mcp#x"), None);
        assert_eq!(normalize_resource("not a url"), None);
        assert_eq!(
            resources("https://dedoduro.test"),
            ["https://dedoduro.test", "https://dedoduro.test/mcp"]
        );
    }
}
