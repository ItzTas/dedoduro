use dedodurod_test_support::{Answer, TestServer, server, server_at};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const RESOURCE_METADATA: &str =
    "Bearer resource_metadata=\"https://dedoduro.test/.well-known/oauth-protected-resource/mcp\"";

fn json(answer: &Answer) -> Value {
    serde_json::from_str(&answer.body).unwrap_or_else(|_| panic!("not JSON: {}", answer.body))
}

async fn post_json(server: &TestServer, path: &str, body: &Value) -> Answer {
    let body = body.to_string();
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: dedoduro\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(server.address).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut text = String::new();
    stream.read_to_string(&mut text).await.unwrap();
    let (headers, body) = text.split_once("\r\n\r\n").unwrap();
    Answer {
        status: headers.split(' ').nth(1).unwrap().parse().unwrap(),
        headers: headers.to_ascii_lowercase(),
        body: body.to_owned(),
    }
}

fn www_authenticate(answer: &Answer) -> &str {
    answer
        .headers
        .lines()
        .find_map(|line| line.strip_prefix("www-authenticate: "))
        .unwrap()
}

#[tokio::test]
async fn protected_resource_metadata_names_the_issuer() {
    let Some(server) = server().await else { return };
    let mcp = server
        .get("/.well-known/oauth-protected-resource/mcp", None)
        .await;
    assert_eq!(mcp.status, 200);
    assert_eq!(
        json(&mcp),
        json!({
            "resource": "https://dedoduro.test/mcp",
            "authorization_servers": ["https://dedoduro.test"],
            "bearer_methods_supported": ["header"],
            "resource_name": "dedoduro"
        })
    );
    let root = server
        .get("/.well-known/oauth-protected-resource", None)
        .await;
    assert_eq!(root.status, 200);
    assert_eq!(json(&root)["resource"], "https://dedoduro.test");
}

#[tokio::test]
async fn authorization_server_metadata_lists_s256_and_endpoints() {
    let Some(server) = server().await else { return };
    let answer = server
        .get("/.well-known/oauth-authorization-server", None)
        .await;
    assert_eq!(answer.status, 200);
    assert_eq!(
        json(&answer),
        json!({
            "issuer": "https://dedoduro.test",
            "authorization_endpoint": "https://dedoduro.test/oauth/authorize",
            "token_endpoint": "https://dedoduro.test/oauth/token",
            "registration_endpoint": "https://dedoduro.test/oauth/register",
            "response_types_supported": ["code"],
            "grant_types_supported": ["authorization_code", "refresh_token"],
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": ["none"],
            "client_id_metadata_document_supported": true,
            "authorization_response_iss_parameter_supported": true
        })
    );
}

#[tokio::test]
async fn unauthorized_mcp_points_at_resource_metadata() {
    let Some(server) = server().await else { return };
    let missing = post_json(&server, "/mcp", &json!({})).await;
    assert_eq!(missing.status, 401);
    assert_eq!(www_authenticate(&missing), RESOURCE_METADATA.to_lowercase());
    let bad = server.get("/mcp", Some("Bearer ddr_nope")).await;
    assert_eq!(bad.status, 401);
    assert_eq!(www_authenticate(&bad), RESOURCE_METADATA.to_lowercase());
    assert_eq!(missing.body, bad.body);
}

#[tokio::test]
async fn oauth_is_off_without_https() {
    let Some(server) = server_at("http://dedoduro.lan:8080").await else {
        return;
    };
    let answer = server
        .get("/.well-known/oauth-protected-resource/mcp", None)
        .await;
    assert_eq!(answer.status, 401);
    assert_eq!(www_authenticate(&answer), "bearer");
    let register = post_json(&server, "/oauth/register", &json!({})).await;
    assert_eq!(register.status, 401);
}

#[tokio::test]
async fn register_returns_a_public_client() {
    let Some(server) = server().await else { return };
    let answer = post_json(
        &server,
        "/oauth/register",
        &json!({
            "client_name": "Claude Code",
            "redirect_uris": ["http://localhost/callback", "https://app.example/cb"],
            "token_endpoint_auth_method": "none",
            "unknown_field": 1
        }),
    )
    .await;
    assert_eq!(answer.status, 201);
    assert!(answer.headers.contains("cache-control: no-store"));
    let body = json(&answer);
    assert!(body["client_id"].as_str().unwrap().starts_with("ddc_"));
    assert_eq!(body["client_id_issued_at"], server.now().unix_timestamp());
    assert_eq!(body["client_name"], "Claude Code");
    assert_eq!(
        body["redirect_uris"],
        json!(["http://localhost/callback", "https://app.example/cb"])
    );
    assert_eq!(
        body["grant_types"],
        json!(["authorization_code", "refresh_token"])
    );
    assert_eq!(body["response_types"], json!(["code"]));
    assert_eq!(body["token_endpoint_auth_method"], "none");
}

#[tokio::test]
async fn register_refuses_non_loopback_http_redirect() {
    let Some(server) = server().await else { return };
    let answer = post_json(
        &server,
        "/oauth/register",
        &json!({"redirect_uris": ["http://app.example/cb"]}),
    )
    .await;
    assert_eq!(answer.status, 400);
    assert_eq!(json(&answer)["error"], "invalid_redirect_uri");
    let empty = post_json(&server, "/oauth/register", &json!({"redirect_uris": []})).await;
    assert_eq!(empty.status, 400);
    assert_eq!(json(&empty)["error"], "invalid_redirect_uri");
}

#[tokio::test]
async fn register_stops_at_one_hundred_unused_clients() {
    let Some(server) = server().await else { return };
    let body = json!({"redirect_uris": ["http://localhost/callback"]});
    for _ in 0..100 {
        assert_eq!(
            post_json(&server, "/oauth/register", &body).await.status,
            201
        );
    }
    let refused = post_json(&server, "/oauth/register", &body).await;
    assert_eq!(refused.status, 429);
    assert_eq!(json(&refused), json!({"error": "too_many_clients"}));
    server.advance(25 * 3600);
    assert_eq!(
        post_json(&server, "/oauth/register", &body).await.status,
        201
    );
}

struct CountingDocuments {
    calls: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl dedodurod::ClientDocuments for CountingDocuments {
    async fn fetch(&self, url: &url::Url) -> Result<Vec<u8>, dedodurod::FetchError> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(json!({
            "client_id": url.as_str(),
            "client_name": "Claude Code",
            "redirect_uris": ["http://localhost/callback"]
        })
        .to_string()
        .into_bytes())
    }
}

#[tokio::test]
async fn metadata_document_clients_are_cached_for_a_day() {
    let Some(server) = server().await else { return };
    let documents = std::sync::Arc::new(CountingDocuments {
        calls: std::sync::atomic::AtomicUsize::new(0),
    });
    let state = dedodurod::app::AppState::new(
        server.clock(),
        server.db.connection().clone(),
        dedodurod_test_support::PUBLIC_URL.parse().unwrap(),
    )
    .with_client_documents(documents.clone());
    let oauth = state.oauth().unwrap();
    let id = "https://app.example/client.json";
    let first = dedodurod::oauth::client(&state, oauth, id).await.unwrap();
    assert_eq!(first.name, "Claude Code");
    dedodurod::oauth::client(&state, oauth, id).await.unwrap();
    let calls = || documents.calls.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(calls(), 1);
    server.advance(25 * 3600);
    dedodurod::oauth::client(&state, oauth, id).await.unwrap();
    assert_eq!(calls(), 2);
    let unknown = dedodurod::oauth::client(&state, oauth, "ddc_missing").await;
    assert!(matches!(
        unknown,
        Err(dedodurod::oauth::ClientRefusal::Unknown)
    ));
}

struct AnyDocument;

#[async_trait::async_trait]
impl dedodurod::ClientDocuments for AnyDocument {
    async fn fetch(&self, url: &url::Url) -> Result<Vec<u8>, dedodurod::FetchError> {
        Ok(json!({
            "client_id": url.as_str(),
            "client_name": "Claude Code",
            "redirect_uris": ["http://localhost/callback"]
        })
        .to_string()
        .into_bytes())
    }
}

#[tokio::test]
async fn unused_metadata_documents_are_capped_and_cleaned() {
    let Some(server) = server().await else { return };
    let state = dedodurod::app::AppState::new(
        server.clock(),
        server.db.connection().clone(),
        dedodurod_test_support::PUBLIC_URL.parse().unwrap(),
    )
    .with_client_documents(std::sync::Arc::new(AnyDocument));
    let oauth = state.oauth().unwrap();
    let id = |number: usize| format!("https://app.example/{number}.json");
    for number in 0..100 {
        dedodurod::oauth::client(&state, oauth, &id(number))
            .await
            .unwrap();
    }
    let refused = dedodurod::oauth::client(&state, oauth, &id(100)).await;
    assert!(matches!(
        refused,
        Err(dedodurod::oauth::ClientRefusal::TooManyDocuments)
    ));
    dedodurod::oauth::client(&state, oauth, &id(0))
        .await
        .unwrap();
    server.advance(25 * 3600);
    dedodurod::oauth::client(&state, oauth, &id(100))
        .await
        .unwrap();
}
