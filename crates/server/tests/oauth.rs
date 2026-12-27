use dedodurod::admin;
use dedodurod::{ClientDocuments, FetchError};
use dedodurod_test_support::{
    Answer, CHALLENGE, FakeDocuments, Owner, TestServer, authorize_path, json, location, owner,
    parameters, register, registered_client, request_id, server, server_at,
    server_with_client_documents, sign,
};
use rmcp::RoleClient;
use rmcp::model::{CallToolRequestParams, ProtocolVersion};
use rmcp::service::{ClientLifecycleMode, ClientServiceExt, RunningService};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use sea_orm::{ConnectionTrait, TransactionTrait};
use serde_json::{Value, json};
use std::sync::Arc;
use url::Url;
use webauthn_rs::prelude::PublicKeyCredential;

const RESOURCE_METADATA: &str =
    "Bearer resource_metadata=\"https://dedoduro.test/.well-known/oauth-protected-resource/mcp\"";
const DOCUMENT: &str = "https://app.example/client.json";
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const REDIRECT: &str = "http://localhost:49152/callback";

async fn post_json(server: &TestServer, path: &str, body: &Value) -> Answer {
    server.post_json(path, body, &[]).await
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
async fn register_limits_the_length_of_a_redirect_uri_and_of_the_body() {
    let Some(server) = server().await else { return };
    let prefix = "https://app.example/";
    let uri = |length: usize| format!("{prefix}{}", "a".repeat(length - prefix.len()));
    let registration = |uri: String| json!({"redirect_uris": [uri]});

    let longest = post_json(&server, "/oauth/register", &registration(uri(2048))).await;
    let too_long = post_json(&server, "/oauth/register", &registration(uri(2049))).await;
    let huge = post_json(&server, "/oauth/register", &registration(uri(64 * 1024))).await;

    assert_eq!(longest.status, 201, "{}", longest.body);
    assert_eq!(too_long.status, 400);
    assert_eq!(json(&too_long)["error"], "invalid_redirect_uri");
    assert_eq!(huge.status, 413);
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

fn document(url: &str) -> Value {
    json!({
        "client_id": url,
        "client_name": "Claude Code",
        "redirect_uris": ["http://localhost/callback"]
    })
}

async fn sign_in_page(server: &TestServer) -> String {
    let client_id = registered_client(server, "http://localhost/callback").await;
    let page = server.get(&authorize_path(&client_id, &[]), None).await;
    assert_eq!(page.status, 200, "{}", page.body);
    request_id(&page)
}

async fn finish_sign_in(server: &TestServer, id: &str, credential: &PublicKeyCredential) -> Answer {
    server
        .post_json(
            &format!("/oauth/authorize/{id}/finish"),
            &serde_json::to_value(credential).unwrap(),
            &[],
        )
        .await
}

async fn start_sign_in(server: &TestServer, id: &str) -> Answer {
    server
        .post_json(&format!("/oauth/authorize/{id}/start"), &json!({}), &[])
        .await
}

async fn signed_in(server: &TestServer, passkey: &Owner, id: &str) -> Answer {
    let started = start_sign_in(server, id).await;
    let credential = sign(passkey, &started);
    finish_sign_in(server, id, &credential).await
}

#[tokio::test]
async fn authorize_shows_client_and_redirect_host() {
    let Some(server) = server().await else { return };
    let passkey = owner();
    register(&server, &passkey).await;
    let client_id = registered_client(&server, "http://localhost/callback").await;
    let page = server.get(&authorize_path(&client_id, &[]), None).await;
    assert_eq!(page.status, 200, "{}", page.body);
    assert!(page.headers.contains("cache-control: no-store"));
    assert!(
        page.body
            .contains("Claude Code wants to read and write your dedoduro diary.")
    );
    assert!(
        page.body
            .contains("registered itself; its name is not verified")
    );
    assert!(page.body.contains("localhost:49152"));
    assert!(page.body.contains("an app on this computer"));
    assert!(page.body.contains("data-ceremony=\"sign-in\""));
    assert!(page.body.contains("data-ceremony=\"deny\""));
    assert!(!page.body.contains("No passkey yet"));
}

#[tokio::test]
async fn authorize_without_a_registered_passkey_says_how_to_add_one() {
    let Some(server) = server().await else { return };
    let client_id = registered_client(&server, "https://app.example/cb").await;
    let page = server
        .get(
            &authorize_path(
                &client_id,
                &[("redirect_uri", Some("https://app.example/cb"))],
            ),
            None,
        )
        .await;
    assert_eq!(page.status, 200, "{}", page.body);
    assert!(
        page.body
            .contains("No passkey yet: run dedodurod passkey code inside the container")
    );
    assert!(!page.body.contains("data-ceremony=\"sign-in\""));
    assert!(page.body.contains("data-ceremony=\"deny\""));
    assert!(!page.body.contains("an app on this computer"));
    assert!(page.body.contains("the browser goes back to app.example."));
}

#[tokio::test]
async fn authorize_with_unknown_client_does_not_redirect() {
    let Some(server) = server().await else { return };
    let missing = server.get(&authorize_path("ddc_missing", &[]), None).await;
    assert_eq!(missing.status, 400);
    assert!(!missing.headers.contains("location:"));
    assert!(missing.body.contains("the client is not registered"));
    let none = server
        .get(&authorize_path("", &[("client_id", None)]), None)
        .await;
    assert_eq!(none.status, 400);
    assert!(!none.headers.contains("location:"));
}

#[tokio::test]
async fn authorize_with_unregistered_redirect_does_not_redirect() {
    let Some(server) = server().await else { return };
    let client_id = registered_client(&server, "http://localhost/callback").await;
    for redirect in [
        Some("http://localhost:49152/other"),
        Some("https://evil.example/callback"),
        None,
    ] {
        let answer = server
            .get(
                &authorize_path(&client_id, &[("redirect_uri", redirect)]),
                None,
            )
            .await;
        assert_eq!(answer.status, 400, "{redirect:?}");
        assert!(!answer.headers.contains("location:"), "{redirect:?}");
    }
}

#[tokio::test]
async fn authorize_without_s256_redirects_with_invalid_request() {
    let Some(server) = server().await else { return };
    let client_id = registered_client(&server, "http://localhost/callback").await;
    for changes in [
        [("code_challenge_method", Some("plain"))],
        [("code_challenge_method", None)],
        [("code_challenge", None)],
        [(
            "code_challenge",
            Some("E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-c"),
        )],
        [(
            "code_challenge",
            Some("E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cMx"),
        )],
        [(
            "code_challenge",
            Some("E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw+cM"),
        )],
        [(
            "code_challenge",
            Some("E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-c="),
        )],
    ] {
        let answer = server
            .get(&authorize_path(&client_id, &changes), None)
            .await;
        assert_eq!(answer.status, 303, "{changes:?}");
        let url = location(&answer);
        assert_eq!(url.origin().ascii_serialization(), "http://localhost:49152");
        let found = parameters(&url);
        assert_eq!(found["error"], "invalid_request");
        assert!(found["error_description"].eq_ignore_ascii_case("PKCE with S256 is required"));
        assert_eq!(found["state"], "abc");
        assert_eq!(found["iss"], "https://dedoduro.test");
        assert!(answer.headers.contains("iss=https%3a%2f%2fdedoduro.test"));
    }
}

#[tokio::test]
async fn authorize_with_other_response_type_redirects_with_unsupported_response_type() {
    let Some(server) = server().await else { return };
    let client_id = registered_client(&server, "http://localhost/callback").await;
    let answer = server
        .get(
            &authorize_path(&client_id, &[("response_type", Some("token"))]),
            None,
        )
        .await;
    assert_eq!(answer.status, 303);
    assert_eq!(
        parameters(&location(&answer))["error"],
        "unsupported_response_type"
    );
}

#[tokio::test]
async fn authorize_with_foreign_resource_redirects_with_invalid_target() {
    let Some(server) = server().await else { return };
    let client_id = registered_client(&server, "http://localhost/callback").await;
    let answer = server
        .get(
            &authorize_path(
                &client_id,
                &[("resource", Some("https://other.example/mcp"))],
            ),
            None,
        )
        .await;
    assert_eq!(answer.status, 303);
    let found = parameters(&location(&answer));
    assert_eq!(found["error"], "invalid_target");
    assert_eq!(found["state"], "abc");
    assert_eq!(found["iss"], "https://dedoduro.test");
    let own = server
        .get(
            &authorize_path(
                &client_id,
                &[("resource", Some("https://Dedoduro.test/mcp/"))],
            ),
            None,
        )
        .await;
    assert_eq!(own.status, 200, "{}", own.body);
}

#[tokio::test]
async fn authorize_stores_the_request_with_the_default_resource() {
    let Some(server) = server().await else { return };
    let client_id = registered_client(&server, "http://localhost/callback").await;
    let page = server.get(&authorize_path(&client_id, &[]), None).await;
    let id = request_id(&page);
    assert_eq!(
        server.count(&format!(
                "SELECT count(*) FROM oauth_requests WHERE id = '{id}' AND resource = 'https://dedoduro.test/mcp' AND state = 'abc' AND expires_at = created_at + interval '10 minutes'"
            )
        )
        .await,
        1
    );
}

#[tokio::test]
async fn passkey_sign_in_redirects_with_code_state_and_iss() {
    let Some(server) = server().await else { return };
    let passkey = owner();
    register(&server, &passkey).await;
    let client_id = registered_client(&server, "http://localhost/callback?tenant=7").await;
    let page = server
        .get(
            &authorize_path(
                &client_id,
                &[(
                    "redirect_uri",
                    Some("http://localhost:49152/callback?tenant=7"),
                )],
            ),
            None,
        )
        .await;
    assert_eq!(page.status, 200, "{}", page.body);
    let id = request_id(&page);
    let done = signed_in(&server, &passkey, &id).await;
    assert_eq!(done.status, 200, "{}", done.body);
    let redirect: Url = json(&done)["redirect"].as_str().unwrap().parse().unwrap();
    assert_eq!(
        redirect.origin().ascii_serialization(),
        "http://localhost:49152"
    );
    assert_eq!(redirect.path(), "/callback");
    let found = parameters(&redirect);
    assert_eq!(found["tenant"], "7");
    assert_eq!(found["state"], "abc");
    assert_eq!(found["iss"], "https://dedoduro.test");
    let code = &found["code"];
    assert!(code.starts_with("ddk_"));
    assert_eq!(
        server.count(&format!(
                "SELECT count(*) FROM oauth_codes c JOIN oauth_requests r ON r.id = c.request_id WHERE r.id = '{id}' AND r.finished_at IS NOT NULL AND c.used_at IS NULL AND c.expires_at = r.finished_at + interval '10 minutes' AND c.hash = decode('{}', 'hex')",
                hex(&dedodurod::auth::hash_token(code))
            )
        )
        .await,
        1
    );
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[tokio::test]
async fn sign_in_works_once() {
    let Some(server) = server().await else { return };
    let passkey = owner();
    register(&server, &passkey).await;
    let id = sign_in_page(&server).await;
    let started = start_sign_in(&server, &id).await;
    let credential = sign(&passkey, &started);
    assert_eq!(finish_sign_in(&server, &id, &credential).await.status, 200);
    let again = finish_sign_in(&server, &id, &credential).await;
    assert_eq!(again.status, 410);
    assert_eq!(
        json(&again)["error"],
        "this sign-in expired; start it again from the app"
    );
    assert_eq!(start_sign_in(&server, &id).await.status, 410);
    assert_eq!(server.count("SELECT count(*) FROM oauth_codes").await, 1);
}

#[tokio::test]
async fn sign_in_with_an_unknown_request_is_gone() {
    let Some(server) = server().await else { return };
    let unknown = "0193a4e0-0000-7000-8000-000000000000";
    assert_eq!(start_sign_in(&server, unknown).await.status, 410);
    let deny = server
        .post_json(&format!("/oauth/authorize/{unknown}/deny"), &json!({}), &[])
        .await;
    assert_eq!(deny.status, 410);
}

#[tokio::test]
async fn sign_in_needs_a_registered_passkey() {
    let Some(server) = server().await else { return };
    let id = sign_in_page(&server).await;
    let started = start_sign_in(&server, &id).await;
    assert_eq!(started.status, 409, "{}", started.body);
}

#[tokio::test]
async fn sign_in_expires_after_ten_minutes() {
    let Some(server) = server().await else { return };
    let passkey = owner();
    register(&server, &passkey).await;
    let id = sign_in_page(&server).await;
    let started = start_sign_in(&server, &id).await;
    let credential = sign(&passkey, &started);
    server.advance(601);
    assert_eq!(start_sign_in(&server, &id).await.status, 410);
    assert_eq!(finish_sign_in(&server, &id, &credential).await.status, 410);
    assert_eq!(server.count("SELECT count(*) FROM oauth_codes").await, 0);
}

#[tokio::test]
async fn deny_redirects_with_access_denied() {
    let Some(server) = server().await else { return };
    let id = sign_in_page(&server).await;
    let denied = server
        .post_json(&format!("/oauth/authorize/{id}/deny"), &json!({}), &[])
        .await;
    assert_eq!(denied.status, 200, "{}", denied.body);
    let redirect: Url = json(&denied)["redirect"].as_str().unwrap().parse().unwrap();
    assert_eq!(
        redirect.origin().ascii_serialization(),
        "http://localhost:49152"
    );
    let found = parameters(&redirect);
    assert_eq!(found["error"], "access_denied");
    assert_eq!(found["state"], "abc");
    assert_eq!(found["iss"], "https://dedoduro.test");
    assert_eq!(server.count("SELECT count(*) FROM oauth_requests").await, 0);
    assert_eq!(start_sign_in(&server, &id).await.status, 410);
    let again = server
        .post_json(&format!("/oauth/authorize/{id}/deny"), &json!({}), &[])
        .await;
    assert_eq!(again.status, 410, "{}", again.body);
    assert_eq!(server.count("SELECT count(*) FROM oauth_codes").await, 0);
}

#[tokio::test]
async fn metadata_document_client_is_fetched_and_cached() {
    let documents = FakeDocuments::new();
    documents.serve(DOCUMENT, &document(DOCUMENT));
    let Some(server) = server_with_client_documents(documents.clone()).await else {
        return;
    };
    let path = authorize_path(DOCUMENT, &[]);
    let first = server.get(&path, None).await;
    assert_eq!(first.status, 200, "{}", first.body);
    assert!(first.body.contains("Claude Code"));
    assert!(first.body.contains("app.example"));
    assert!(!first.body.contains("registered itself"));
    assert_eq!(server.get(&path, None).await.status, 200);
    assert_eq!(documents.fetches(), 1);
    server.advance(86_401);
    assert_eq!(server.get(&path, None).await.status, 200);
    assert_eq!(documents.fetches(), 2);
}

#[tokio::test]
async fn metadata_document_with_other_client_id_is_refused() {
    let documents = FakeDocuments::new();
    documents.serve(DOCUMENT, &document("https://evil.example/client.json"));
    let Some(server) = server_with_client_documents(documents).await else {
        return;
    };
    let answer = server.get(&authorize_path(DOCUMENT, &[]), None).await;
    assert_eq!(answer.status, 400);
    assert!(!answer.headers.contains("location:"));
    assert!(
        answer
            .body
            .contains("client_id does not equal the document URL")
    );
}

struct Unreachable;

#[async_trait::async_trait]
impl ClientDocuments for Unreachable {
    async fn fetch(&self, url: &Url) -> Result<Vec<u8>, FetchError> {
        if url.path() == "/private" {
            return Err(FetchError::PrivateAddress("10.1.2.3".parse().unwrap()));
        }
        Err(FetchError::Resolve(std::io::Error::other(
            "no such name: internal.example",
        )))
    }
}

#[tokio::test]
async fn a_host_without_a_public_address_gets_one_answer_that_names_no_address() {
    let Some(server) = server_with_client_documents(Arc::new(Unreachable)).await else {
        return;
    };

    for path in ["private", "unknown"] {
        let client_id = format!("https://internal.example/{path}");
        let page = server.get(&authorize_path(&client_id, &[]), None).await;

        assert_eq!(page.status, 400);
        assert!(
            page.body
                .contains("the client id host has no public address"),
            "{}",
            page.body
        );
        assert!(!page.body.contains("10.1.2.3"), "{}", page.body);
        assert!(!page.body.contains("internal.example"), "{}", page.body);
    }
}

#[tokio::test]
async fn authorize_escapes_the_client_name() {
    let documents = FakeDocuments::new();
    let mut hostile = document(DOCUMENT);
    hostile["client_name"] = json!("<script>alert(1)</script>");
    documents.serve(DOCUMENT, &hostile);
    let Some(server) = server_with_client_documents(documents).await else {
        return;
    };

    let page = server.get(&authorize_path(DOCUMENT, &[]), None).await;

    assert_eq!(page.status, 200, "{}", page.body);
    assert!(
        page.body
            .contains("&#60;script&#62;alert(1)&#60;/script&#62; wants to read"),
        "{}",
        page.body
    );
    assert!(!page.body.contains("<script>alert(1)"), "{}", page.body);
}

#[tokio::test]
async fn unused_metadata_documents_are_capped_and_cleaned() {
    let documents = FakeDocuments::new();
    let id = |number: usize| format!("https://app.example/{number}.json");
    for number in 0..=100 {
        documents.serve(&id(number), &document(&id(number)));
    }
    let Some(server) = server_with_client_documents(documents).await else {
        return;
    };
    for number in 0..100 {
        let answer = server.get(&authorize_path(&id(number), &[]), None).await;
        assert_eq!(answer.status, 200, "{number}: {}", answer.body);
    }
    let refused = server.get(&authorize_path(&id(100), &[]), None).await;
    assert_eq!(refused.status, 400);
    assert!(
        refused
            .body
            .contains("too many unused client documents are stored; try again later")
    );
    assert_eq!(
        server.get(&authorize_path(&id(0), &[]), None).await.status,
        200
    );
    server.advance(25 * 3600);
    assert_eq!(
        server
            .get(&authorize_path(&id(100), &[]), None)
            .await
            .status,
        200
    );
}

#[tokio::test]
async fn expired_unfinished_requests_are_cleaned_up_and_finished_ones_stay() {
    let Some(server) = server().await else { return };
    let passkey = owner();
    register(&server, &passkey).await;
    let client_id = registered_client(&server, "http://localhost/callback").await;
    let path = authorize_path(&client_id, &[]);
    let finished = request_id(&server.get(&path, None).await);
    assert_eq!(signed_in(&server, &passkey, &finished).await.status, 200);
    let abandoned = request_id(&server.get(&path, None).await);
    server.advance(600);
    assert_eq!(server.get(&path, None).await.status, 200);
    let rows = |id: &str| format!("SELECT count(*) FROM oauth_requests WHERE id = '{id}'");
    assert_eq!(server.count(&rows(&abandoned)).await, 0);
    assert_eq!(server.count(&rows(&finished)).await, 1);
    assert_eq!(server.count("SELECT count(*) FROM oauth_codes").await, 1);
}

#[tokio::test]
async fn authorize_keeps_at_most_one_thousand_unfinished_requests() {
    let Some(server) = server().await else { return };
    let client_id = registered_client(&server, "http://localhost/callback").await;
    let path = authorize_path(&client_id, &[]);
    let first = request_id(&server.get(&path, None).await);
    for (age, amount, finished) in [
        ("1 millisecond", 999, "NULL"),
        ("1 minute", 1, "created_at"),
    ] {
        server
            .db
            .connection()
            .execute_unprepared(&format!(
                "INSERT INTO oauth_requests (id, client_id, redirect_uri, code_challenge, resource, created_at, expires_at, finished_at) SELECT gen_random_uuid(), client_id, redirect_uri, code_challenge, resource, created_at - n * interval '{age}', expires_at, {finished} FROM oauth_requests, generate_series(1, {amount}) n WHERE id = '{first}'"
            ))
            .await
            .unwrap();
    }
    let oldest = format!(
        "SELECT count(*) FROM oauth_requests r, oauth_requests f WHERE f.id = '{first}' AND r.created_at = f.created_at - interval '999 milliseconds'"
    );
    assert_eq!(server.count(&oldest).await, 1);
    let newest = request_id(&server.get(&path, None).await);
    let unfinished = "SELECT count(*) FROM oauth_requests WHERE finished_at IS NULL";
    assert_eq!(server.count(unfinished).await, 1000);
    assert_eq!(server.count(&oldest).await, 0);
    assert_eq!(
        server
            .count(&format!(
                "SELECT count(*) FROM oauth_requests WHERE id = '{newest}'"
            ))
            .await,
        1
    );
    assert_eq!(
        server
            .count("SELECT count(*) FROM oauth_requests WHERE finished_at IS NOT NULL")
            .await,
        1
    );
}

#[tokio::test]
async fn a_request_finishing_while_the_cap_trims_keeps_its_code() {
    let Some(server) = server().await else { return };
    let client_id = registered_client(&server, "http://localhost/callback").await;
    let path = authorize_path(&client_id, &[]);
    let first = request_id(&server.get(&path, None).await);
    server
        .db
        .connection()
        .execute_unprepared(&format!(
            "INSERT INTO oauth_requests (id, client_id, redirect_uri, code_challenge, resource, created_at, expires_at) SELECT gen_random_uuid(), client_id, redirect_uri, code_challenge, resource, created_at - n * interval '1 millisecond', expires_at FROM oauth_requests, generate_series(1, 999) n WHERE id = '{first}'"
        ))
        .await
        .unwrap();
    let finishing = server.db.connection().begin().await.unwrap();
    finishing
        .execute_unprepared(
            "WITH oldest AS (UPDATE oauth_requests SET finished_at = created_at WHERE id = (SELECT id FROM oauth_requests ORDER BY created_at, id LIMIT 1) RETURNING id) INSERT INTO oauth_codes (hash, request_id, expires_at) SELECT '\\x00', id, now() FROM oldest",
        )
        .await
        .unwrap();
    let commit_once_the_trim_waits = async {
        let waiting = "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock'";
        let mut polls = 0;
        while server.count(waiting).await == 0 {
            polls += 1;
            assert!(polls < 100_000, "the trim never waited for the row");
        }
        finishing.commit().await.unwrap();
    };
    let (page, ()) = tokio::join!(server.get(&path, None), commit_once_the_trim_waits);
    assert_eq!(page.status, 200, "{}", page.body);
    assert_eq!(server.count("SELECT count(*) FROM oauth_codes").await, 1);
    assert_eq!(
        server
            .count("SELECT count(*) FROM oauth_requests WHERE finished_at IS NOT NULL")
            .await,
        1
    );
}

#[tokio::test]
async fn authorize_with_a_control_character_in_the_redirect_uri_does_not_redirect() {
    let Some(server) = server().await else { return };
    let client_id = registered_client(&server, "http://localhost/callback").await;
    for redirect in [
        "http://localhost:1/callback\0",
        "\u{1}http://localhost:1/callback",
        "http://localhost:1/callback ",
        "http://localhost:1/call\nback",
    ] {
        let answer = server
            .get(
                &authorize_path(&client_id, &[("redirect_uri", Some(redirect))]),
                None,
            )
            .await;
        assert_eq!(answer.status, 400, "{redirect:?}");
        assert!(!answer.headers.contains("location:"), "{redirect:?}");
    }
}

#[tokio::test]
async fn authorize_with_a_nul_in_the_state_redirects_without_it() {
    let Some(server) = server().await else { return };
    let client_id = registered_client(&server, "http://localhost/callback").await;
    let answer = server
        .get(
            &authorize_path(&client_id, &[("state", Some("a\0b"))]),
            None,
        )
        .await;
    assert_eq!(answer.status, 303, "{}", answer.body);
    let found = parameters(&location(&answer));
    assert_eq!(found["error"], "invalid_request");
    assert!(found["error_description"].eq_ignore_ascii_case("state contains a NUL character"));
    assert!(!found.contains_key("state"));
}

#[tokio::test]
async fn authorize_with_oversized_state_redirects_without_it() {
    let Some(server) = server().await else { return };
    let client_id = registered_client(&server, "http://localhost/callback").await;
    let longest = "a".repeat(2048);
    let accepted = server
        .get(
            &authorize_path(&client_id, &[("state", Some(&longest))]),
            None,
        )
        .await;
    assert_eq!(accepted.status, 200, "{}", accepted.body);
    let too_long = "a".repeat(2049);
    for response_type in ["code", "token"] {
        let refused = server
            .get(
                &authorize_path(
                    &client_id,
                    &[
                        ("state", Some(&too_long)),
                        ("response_type", Some(response_type)),
                    ],
                ),
                None,
            )
            .await;
        assert_eq!(refused.status, 303);
        let found = parameters(&location(&refused));
        assert_eq!(found["error"], "invalid_request");
        assert!(found["error_description"].eq_ignore_ascii_case("state is longer than 2048 bytes"));
        assert_eq!(found["iss"], "https://dedoduro.test");
        assert!(!found.contains_key("state"));
    }
    assert_eq!(server.count("SELECT count(*) FROM oauth_requests").await, 1);
}

#[tokio::test]
async fn authorize_stores_the_redirect_uri_as_sent() {
    let Some(server) = server().await else { return };
    let client_id = registered_client(&server, "http://localhost").await;
    let page = server
        .get(
            &authorize_path(
                &client_id,
                &[("redirect_uri", Some("http://localhost:8080"))],
            ),
            None,
        )
        .await;
    assert_eq!(page.status, 200, "{}", page.body);
    let id = request_id(&page);
    assert_eq!(
        server.count(&format!(
                "SELECT count(*) FROM oauth_requests WHERE id = '{id}' AND redirect_uri = 'http://localhost:8080'"
            )
        )
        .await,
        1
    );
}

#[tokio::test]
async fn credential_signed_for_another_request_is_refused() {
    let Some(server) = server().await else { return };
    let passkey = owner();
    register(&server, &passkey).await;
    let first = sign_in_page(&server).await;
    let second = sign_in_page(&server).await;
    let credential = sign(&passkey, &start_sign_in(&server, &first).await);
    assert_eq!(start_sign_in(&server, &second).await.status, 200);
    let refused = finish_sign_in(&server, &second, &credential).await;
    assert_eq!(refused.status, 403, "{}", refused.body);
    assert_eq!(json(&refused)["error"], "the passkey check failed");
    assert_eq!(server.count("SELECT count(*) FROM oauth_codes").await, 0);
}

#[tokio::test]
async fn credential_from_an_unregistered_passkey_is_refused() {
    let Some(server) = server().await else { return };
    let Some(elsewhere) = dedodurod_test_support::server().await else {
        return;
    };
    register(&server, &owner()).await;
    let stranger = owner();
    register(&elsewhere, &stranger).await;
    let id = sign_in_page(&server).await;
    let mut theirs = start_sign_in(&elsewhere, &sign_in_page(&elsewhere).await).await;
    let mut options = json(&theirs);
    options["publicKey"]["challenge"] =
        json(&start_sign_in(&server, &id).await)["publicKey"]["challenge"].clone();
    theirs.body = options.to_string();
    let refused = finish_sign_in(&server, &id, &sign(&stranger, &theirs)).await;
    assert_eq!(refused.status, 403, "{}", refused.body);
    assert_eq!(json(&refused)["error"], "the passkey check failed");
    assert_eq!(server.count("SELECT count(*) FROM oauth_codes").await, 0);
}

#[tokio::test]
async fn cross_site_sign_in_post_is_refused() {
    let Some(server) = server().await else { return };
    let id = sign_in_page(&server).await;
    for action in ["start", "finish", "deny"] {
        let answer = server
            .post_json(
                &format!("/oauth/authorize/{id}/{action}"),
                &json!({}),
                &["Sec-Fetch-Site: cross-site"],
            )
            .await;
        assert_eq!(answer.status, 403, "{action}: {}", answer.body);
    }
    assert_eq!(
        server
            .count("SELECT count(*) FROM oauth_requests WHERE finished_at IS NULL")
            .await,
        1
    );
}

#[tokio::test]
async fn authorize_is_absent_without_https() {
    let Some(server) = server_at("http://dedoduro.lan:8080").await else {
        return;
    };
    let answer = server.get(&authorize_path("ddc_x", &[]), None).await;
    assert_eq!(answer.status, 401);
}

#[tokio::test]
async fn authorize_with_a_nul_in_the_client_id_is_an_unknown_client() {
    let Some(server) = server().await else { return };
    let answer = server.get(&authorize_path("ddc_\0", &[]), None).await;
    assert_eq!(answer.status, 400, "{}", answer.body);
    assert!(!answer.headers.contains("location:"));
    assert!(answer.body.contains("the client is not registered"));
}

const PADDED_REDIRECTS: [&str; 5] = [
    "http://localhost/callback\0",
    "\u{1}http://localhost/callback",
    "http://localhost/callback ",
    " https://app.example/cb",
    "https://app.example/c\nb",
];

#[tokio::test]
async fn register_refuses_a_redirect_with_control_characters_or_spaces() {
    let Some(server) = server().await else { return };
    for redirect in PADDED_REDIRECTS {
        let answer = post_json(
            &server,
            "/oauth/register",
            &json!({"redirect_uris": [redirect]}),
        )
        .await;
        assert_eq!(answer.status, 400, "{redirect:?}: {}", answer.body);
        assert_eq!(
            json(&answer)["error"],
            "invalid_redirect_uri",
            "{redirect:?}"
        );
    }
}

#[tokio::test]
async fn metadata_document_with_a_padded_redirect_is_invalid() {
    let documents = FakeDocuments::new();
    let mut padded = document(DOCUMENT);
    padded["redirect_uris"] = json!(["http://localhost/callback", "https://app.example/cb "]);
    documents.serve(DOCUMENT, &padded);
    let Some(server) = server_with_client_documents(documents).await else {
        return;
    };
    let answer = server.get(&authorize_path(DOCUMENT, &[]), None).await;
    assert_eq!(answer.status, 400, "{}", answer.body);
    assert!(
        answer
            .body
            .contains("the client metadata document is invalid")
    );
}

type Mcp = RunningService<RoleClient, ()>;

struct Tokens {
    access: String,
    refresh: String,
}

async fn owned_server() -> Option<(TestServer, Owner)> {
    let server = server().await?;
    let passkey = owner();
    register(&server, &passkey).await;
    Some((server, passkey))
}

async fn authorized_code(server: &TestServer, passkey: &Owner, client_id: &str) -> String {
    let page = server.get(&authorize_path(client_id, &[]), None).await;
    assert_eq!(page.status, 200, "{}", page.body);
    let done = signed_in(server, passkey, &request_id(&page)).await;
    assert_eq!(done.status, 200, "{}", done.body);
    let redirect: Url = json(&done)["redirect"].as_str().unwrap().parse().unwrap();
    parameters(&redirect)["code"].clone()
}

async fn post_token(
    server: &TestServer,
    pairs: &[(&str, &str)],
    changes: &[(&str, Option<&str>)],
) -> Answer {
    let mut pairs = pairs.to_vec();
    for (name, value) in changes {
        pairs.retain(|(existing, _)| existing != name);
        if let Some(value) = value {
            pairs.push((name, value));
        }
    }
    server.post_form("/oauth/token", &pairs).await
}

async fn exchange(
    server: &TestServer,
    client_id: &str,
    code: &str,
    changes: &[(&str, Option<&str>)],
) -> Answer {
    let pairs = [
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", REDIRECT),
        ("client_id", client_id),
        ("code_verifier", VERIFIER),
    ];
    post_token(server, &pairs, changes).await
}

async fn refresh(
    server: &TestServer,
    client_id: &str,
    token: &str,
    changes: &[(&str, Option<&str>)],
) -> Answer {
    let pairs = [
        ("grant_type", "refresh_token"),
        ("refresh_token", token),
        ("client_id", client_id),
    ];
    post_token(server, &pairs, changes).await
}

fn issued(answer: &Answer) -> Tokens {
    assert_eq!(answer.status, 200, "{}", answer.body);
    let body = json(answer);
    Tokens {
        access: body["access_token"].as_str().unwrap().to_owned(),
        refresh: body["refresh_token"].as_str().unwrap().to_owned(),
    }
}

async fn granted(server: &TestServer, passkey: &Owner, client_id: &str) -> Tokens {
    let code = authorized_code(server, passkey, client_id).await;
    issued(&exchange(server, client_id, &code, &[]).await)
}

async fn signed_in_client() -> Option<(TestServer, Owner, String, Tokens)> {
    let (server, passkey) = owned_server().await?;
    let client_id = registered_client(&server, "http://localhost/callback").await;
    let tokens = granted(&server, &passkey, &client_id).await;
    Some((server, passkey, client_id, tokens))
}

async fn api(server: &TestServer, bearer: &str) -> Answer {
    server
        .get("/api/v1/tokens", Some(&format!("Bearer {bearer}")))
        .await
}

fn assert_refused(answer: &Answer, error: &str) {
    assert_eq!(answer.status, 400, "{}", answer.body);
    assert_eq!(json(answer)["error"], error, "{}", answer.body);
    assert!(json(answer)["error_description"].is_string());
    assert!(answer.headers.contains("cache-control: no-store"));
}

async fn labels(server: &TestServer) -> Vec<String> {
    admin::list_tokens(server.db.connection())
        .await
        .unwrap()
        .into_iter()
        .map(|token| token.label)
        .collect()
}

async fn mcp(server: &TestServer, access: &str) -> Mcp {
    let config =
        StreamableHttpClientTransportConfig::with_uri(format!("http://{}/mcp", server.address))
            .auth_header(access);
    let transport: StreamableHttpClientTransport<reqwest::Client> =
        StreamableHttpClientTransport::from_config(config);
    ().serve_with_lifecycle(
        transport,
        ClientLifecycleMode::Discover {
            preferred_versions: vec![ProtocolVersion::V_2026_07_28],
        },
    )
    .await
    .unwrap()
}

async fn tool(client: &Mcp, name: &'static str, arguments: Value) -> String {
    let Value::Object(arguments) = arguments else {
        panic!("arguments must be an object");
    };
    let result = client
        .call_tool(CallToolRequestParams::new(name).with_arguments(arguments))
        .await
        .unwrap();
    let text: String = result
        .content
        .iter()
        .filter_map(|content| content.as_text())
        .map(|content| content.text.clone())
        .collect();
    assert_eq!(result.is_error, Some(false), "{name}: {text}");
    text
}

async fn add_and_get(client: &Mcp) -> Value {
    let added = tool(
        client,
        "add",
        json!({"kind": "note", "title": "from OAuth", "project": "none"}),
    )
    .await;
    let id = added
        .lines()
        .find_map(|line| line.strip_prefix("id: "))
        .unwrap_or_else(|| panic!("no id in {added}"));
    let read = tool(client, "get", json!({"id": id})).await;
    let from = read.find('{').unwrap();
    serde_json::from_str(&read[from..]).unwrap_or_else(|_| panic!("not JSON: {read}"))
}

#[tokio::test]
async fn code_exchange_returns_tokens_without_caching() {
    let Some((server, passkey)) = owned_server().await else {
        return;
    };
    let client_id = registered_client(&server, "http://localhost/callback").await;
    let code = authorized_code(&server, &passkey, &client_id).await;
    let answer = exchange(
        &server,
        &client_id,
        &code,
        &[("resource", Some("https://Dedoduro.test/mcp/"))],
    )
    .await;
    assert!(answer.headers.contains("cache-control: no-store"));
    let tokens = issued(&answer);
    assert_eq!(
        json(&answer),
        json!({
            "access_token": tokens.access,
            "token_type": "Bearer",
            "expires_in": 3600,
            "refresh_token": tokens.refresh
        })
    );
    assert!(tokens.access.starts_with("dda_"));
    assert!(tokens.refresh.starts_with("ddf_"));
    for (kind, token, lifetime) in [
        ("access", &tokens.access, "1 hour"),
        ("refresh", &tokens.refresh, "720 hours"),
    ] {
        let stored = format!(
            "SELECT count(*) FROM oauth_tokens WHERE kind = '{kind}' AND hash = decode('{}', 'hex') AND expires_at = created_at + interval '{lifetime}'",
            hex(&dedodurod::auth::hash_token(token))
        );
        assert_eq!(server.count(&stored).await, 1, "{kind}");
    }
}

#[tokio::test]
async fn access_token_opens_mcp_and_api() {
    let Some((server, _, _, tokens)) = signed_in_client().await else {
        return;
    };
    let client = mcp(&server, &tokens.access).await;
    let tools = client.list_all_tools().await.unwrap();
    assert!(tools.iter().any(|tool| tool.name == "add"));
    assert_eq!(api(&server, &tokens.access).await.status, 200);
    assert_eq!(
        server
            .count("SELECT count(*) FROM tokens WHERE last_used_at IS NOT NULL")
            .await,
        1
    );
}

#[tokio::test]
async fn code_works_once_and_replay_revokes_the_grant() {
    let Some((server, passkey)) = owned_server().await else {
        return;
    };
    let client_id = registered_client(&server, "http://localhost/callback").await;
    let code = authorized_code(&server, &passkey, &client_id).await;
    let tokens = issued(&exchange(&server, &client_id, &code, &[]).await);
    assert_eq!(api(&server, &tokens.access).await.status, 200);
    assert_refused(
        &exchange(&server, &client_id, &code, &[]).await,
        "invalid_grant",
    );
    assert_eq!(api(&server, &tokens.access).await.status, 401);
    assert_refused(
        &refresh(&server, &client_id, &tokens.refresh, &[]).await,
        "invalid_grant",
    );
    assert_eq!(server.count("SELECT count(*) FROM oauth_grants").await, 1);
}

#[tokio::test]
async fn replay_with_wrong_verifier_does_not_revoke() {
    let Some((server, passkey)) = owned_server().await else {
        return;
    };
    let client_id = registered_client(&server, "http://localhost/callback").await;
    let other = registered_client(&server, "http://localhost/callback").await;
    let code = authorized_code(&server, &passkey, &client_id).await;
    let tokens = issued(&exchange(&server, &client_id, &code, &[]).await);
    for change in [
        ("code_verifier", Some("not-the-verifier")),
        ("redirect_uri", Some("http://localhost:1/callback")),
        ("client_id", Some(other.as_str())),
        ("resource", Some("https://dedoduro.test")),
    ] {
        assert_refused(
            &exchange(&server, &client_id, &code, &[change]).await,
            "invalid_grant",
        );
    }
    assert_eq!(api(&server, &tokens.access).await.status, 200);
}

#[tokio::test]
async fn wrong_verifier_or_redirect_is_invalid_grant() {
    let Some((server, passkey)) = owned_server().await else {
        return;
    };
    let client_id = registered_client(&server, "http://localhost/callback").await;
    let other = registered_client(&server, "http://localhost/callback").await;
    let code = authorized_code(&server, &passkey, &client_id).await;
    for change in [
        ("code_verifier", Some(CHALLENGE)),
        ("redirect_uri", Some("http://localhost:49152/callback/")),
        ("redirect_uri", Some("http://localhost/callback")),
        ("client_id", Some(other.as_str())),
        ("resource", Some("https://dedoduro.test")),
        ("resource", Some("not a url")),
        ("code", Some("ddk_unknown")),
    ] {
        assert_refused(
            &exchange(&server, &client_id, &code, &[change]).await,
            "invalid_grant",
        );
    }
    assert!(labels(&server).await.is_empty());
    issued(&exchange(&server, &client_id, &code, &[]).await);
}

#[tokio::test]
async fn expired_code_is_invalid_grant() {
    let Some((server, passkey)) = owned_server().await else {
        return;
    };
    let client_id = registered_client(&server, "http://localhost/callback").await;
    let code = authorized_code(&server, &passkey, &client_id).await;
    server.advance(600);
    assert_refused(
        &exchange(&server, &client_id, &code, &[]).await,
        "invalid_grant",
    );
    assert!(labels(&server).await.is_empty());
    assert_eq!(
        server
            .count("SELECT count(*) FROM oauth_codes WHERE used_at IS NULL")
            .await,
        1
    );
}

#[tokio::test]
async fn exchange_needs_no_redirect_uri() {
    let Some((server, passkey)) = owned_server().await else {
        return;
    };
    let client_id = registered_client(&server, "http://localhost/callback").await;
    let code = authorized_code(&server, &passkey, &client_id).await;
    let tokens = issued(&exchange(&server, &client_id, &code, &[("redirect_uri", None)]).await);
    assert_eq!(api(&server, &tokens.access).await.status, 200);
}

#[tokio::test]
async fn replaying_an_expired_code_still_revokes_the_grant() {
    let Some((server, passkey)) = owned_server().await else {
        return;
    };
    let client_id = registered_client(&server, "http://localhost/callback").await;
    let code = authorized_code(&server, &passkey, &client_id).await;
    let tokens = issued(&exchange(&server, &client_id, &code, &[]).await);
    server.advance(600);
    assert_refused(
        &exchange(&server, &client_id, &code, &[]).await,
        "invalid_grant",
    );
    assert_eq!(api(&server, &tokens.access).await.status, 401);
}

#[tokio::test]
async fn reusing_a_rotated_refresh_token_after_it_expired_still_revokes_the_grant() {
    let Some((server, _, client_id, first)) = signed_in_client().await else {
        return;
    };
    server.advance(86_400);
    let second = issued(&refresh(&server, &client_id, &first.refresh, &[]).await);
    server.advance(29 * 86_400);
    assert_refused(
        &refresh(&server, &client_id, &first.refresh, &[]).await,
        "invalid_grant",
    );
    assert_refused(
        &refresh(&server, &client_id, &second.refresh, &[]).await,
        "invalid_grant",
    );
}

#[tokio::test]
async fn refresh_rotates_and_old_refresh_revokes_the_grant() {
    let Some((server, _, client_id, first)) = signed_in_client().await else {
        return;
    };
    let answer = refresh(&server, &client_id, &first.refresh, &[]).await;
    assert!(answer.headers.contains("cache-control: no-store"));
    let second = issued(&answer);
    assert_ne!(second.access, first.access);
    assert_ne!(second.refresh, first.refresh);
    assert_eq!(api(&server, &second.access).await.status, 200);
    assert_eq!(server.count("SELECT count(*) FROM oauth_grants").await, 1);
    assert_refused(
        &refresh(&server, &client_id, &first.refresh, &[]).await,
        "invalid_grant",
    );
    assert_eq!(api(&server, &first.access).await.status, 401);
    assert_eq!(api(&server, &second.access).await.status, 401);
    assert_refused(
        &refresh(&server, &client_id, &second.refresh, &[]).await,
        "invalid_grant",
    );
}

#[tokio::test]
async fn refresh_with_another_client_or_resource_consumes_nothing() {
    let Some((server, _, client_id, tokens)) = signed_in_client().await else {
        return;
    };
    let other = registered_client(&server, "http://localhost/callback").await;
    for change in [
        ("client_id", Some(other.as_str())),
        ("resource", Some("https://dedoduro.test")),
        ("refresh_token", Some("ddf_unknown")),
        ("refresh_token", Some(tokens.access.as_str())),
    ] {
        assert_refused(
            &refresh(&server, &client_id, &tokens.refresh, &[change]).await,
            "invalid_grant",
        );
    }
    let next = issued(
        &refresh(
            &server,
            &client_id,
            &tokens.refresh,
            &[("resource", Some("https://Dedoduro.test/mcp/"))],
        )
        .await,
    );
    assert_refused(
        &refresh(
            &server,
            &client_id,
            &tokens.refresh,
            &[("client_id", Some(&other))],
        )
        .await,
        "invalid_grant",
    );
    assert_eq!(api(&server, &next.access).await.status, 200);
}

#[tokio::test]
async fn refresh_token_lasts_thirty_days_from_its_rotation() {
    let Some((server, _, client_id, first)) = signed_in_client().await else {
        return;
    };
    server.advance(30 * 86_400 - 1);
    let second = issued(&refresh(&server, &client_id, &first.refresh, &[]).await);
    server.advance(30 * 86_400);
    assert_refused(
        &refresh(&server, &client_id, &second.refresh, &[]).await,
        "invalid_grant",
    );
    assert_eq!(
        server
            .count("SELECT count(*) FROM tokens WHERE revoked_at IS NULL")
            .await,
        1
    );
}

#[tokio::test]
async fn access_token_expires_after_an_hour() {
    let Some((server, _, client_id, tokens)) = signed_in_client().await else {
        return;
    };
    server.advance(3599);
    assert_eq!(api(&server, &tokens.access).await.status, 200);
    server.advance(1);
    assert_eq!(api(&server, &tokens.access).await.status, 401);
    let next = issued(&refresh(&server, &client_id, &tokens.refresh, &[]).await);
    assert_eq!(api(&server, &next.access).await.status, 200);
}

#[tokio::test]
async fn refresh_token_is_not_a_bearer() {
    let Some((server, _, _, tokens)) = signed_in_client().await else {
        return;
    };
    assert_eq!(api(&server, &tokens.refresh).await.status, 401);
    let answer = server
        .post_json(
            "/mcp",
            &json!({}),
            &[&format!("Authorization: Bearer {}", tokens.refresh)],
        )
        .await;
    assert_eq!(answer.status, 401);
}

#[tokio::test]
async fn grant_shows_in_token_list_with_client_name() {
    let Some((server, _, _, tokens)) = signed_in_client().await else {
        return;
    };
    let listed = json(&api(&server, &tokens.access).await);
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["label"], "Claude Code");
    assert_eq!(listed[0]["client"], "Claude Code");
    assert_eq!(listed[0]["revoked_at"], Value::Null);
}

#[tokio::test]
async fn second_grant_of_same_client_gets_numbered_label() {
    let Some((server, passkey, client_id, _)) = signed_in_client().await else {
        return;
    };
    granted(&server, &passkey, &client_id).await;
    server.advance(1);
    granted(&server, &passkey, &client_id).await;
    assert_eq!(
        labels(&server).await,
        ["Claude Code", "Claude Code (2)", "Claude Code (3)"]
    );
    server.revoke("Claude Code").await;
    server.advance(1);
    granted(&server, &passkey, &client_id).await;
    assert_eq!(labels(&server).await.last().unwrap(), "Claude Code");
}

#[tokio::test]
async fn clients_sharing_a_name_signing_in_at_once_get_distinct_labels() {
    let Some((server, passkey)) = owned_server().await else {
        return;
    };
    let first = registered_client(&server, "http://localhost/callback").await;
    let second = registered_client(&server, "http://localhost/callback").await;
    let first_code = authorized_code(&server, &passkey, &first).await;
    let second_code = authorized_code(&server, &passkey, &second).await;
    let (one, two) = tokio::join!(
        exchange(&server, &first, &first_code, &[]),
        exchange(&server, &second, &second_code, &[])
    );
    issued(&one);
    issued(&two);
    let mut found = labels(&server).await;
    found.sort();
    assert_eq!(found, ["Claude Code", "Claude Code (2)"]);
}

fn exactly_one_issued(one: Answer, two: Answer) -> Tokens {
    let (winner, loser) = if one.status == 200 {
        (one, two)
    } else {
        (two, one)
    };
    assert_refused(&loser, "invalid_grant");
    issued(&winner)
}

#[tokio::test]
async fn simultaneous_redemptions_of_one_code_count_as_a_replay() {
    let Some((server, passkey)) = owned_server().await else {
        return;
    };
    let client_id = registered_client(&server, "http://localhost/callback").await;
    let code = authorized_code(&server, &passkey, &client_id).await;
    let (one, two) = tokio::join!(
        exchange(&server, &client_id, &code, &[]),
        exchange(&server, &client_id, &code, &[])
    );
    let tokens = exactly_one_issued(one, two);
    assert_eq!(api(&server, &tokens.access).await.status, 401);
}

#[tokio::test]
async fn simultaneous_uses_of_one_refresh_token_count_as_a_replay() {
    let Some((server, _, client_id, tokens)) = signed_in_client().await else {
        return;
    };
    let (one, two) = tokio::join!(
        refresh(&server, &client_id, &tokens.refresh, &[]),
        refresh(&server, &client_id, &tokens.refresh, &[])
    );
    let next = exactly_one_issued(one, two);
    assert_eq!(api(&server, &next.access).await.status, 401);
}

#[tokio::test]
async fn revoking_the_grant_stops_its_tokens() {
    let Some((server, _, client_id, tokens)) = signed_in_client().await else {
        return;
    };
    admin::revoke_token(server.db.connection(), &server.clock(), "Claude Code")
        .await
        .unwrap();
    assert_eq!(api(&server, &tokens.access).await.status, 401);
    assert_refused(
        &refresh(&server, &client_id, &tokens.refresh, &[]).await,
        "invalid_grant",
    );
}

#[tokio::test]
async fn unauthorized_answers_are_identical() {
    let Some((server, passkey, client_id, expired)) = signed_in_client().await else {
        return;
    };
    server.advance(3600);
    let revoked = granted(&server, &passkey, &client_id).await;
    server.revoke("Claude Code (2)").await;
    let unknown = api(&server, "dda_unknown").await;
    assert_eq!(unknown.status, 401);
    assert_eq!(www_authenticate(&unknown), RESOURCE_METADATA.to_lowercase());
    for bearer in [&expired.access, &revoked.access, &expired.refresh] {
        let answer = api(&server, bearer).await;
        assert_eq!(answer.status, unknown.status);
        assert_eq!(www_authenticate(&answer), www_authenticate(&unknown));
        assert_eq!(answer.body, unknown.body);
    }
}

#[tokio::test]
async fn access_token_needs_a_resource_of_this_server() {
    let Some((server, _, _, tokens)) = signed_in_client().await else {
        return;
    };
    server
        .db
        .connection()
        .execute_unprepared("UPDATE oauth_grants SET resource = 'https://old.example/mcp'")
        .await
        .unwrap();
    assert_eq!(api(&server, &tokens.access).await.status, 401);
}

#[tokio::test]
async fn records_written_with_oauth_carry_the_grant_label() {
    let Some((server, _, _, tokens)) = signed_in_client().await else {
        return;
    };
    let read = add_and_get(&mcp(&server, &tokens.access).await).await;
    assert_eq!(read["author"]["label"], "Claude Code");
}

#[tokio::test]
async fn full_flow_with_metadata_document_client() {
    let documents = FakeDocuments::new();
    documents.serve(DOCUMENT, &document(DOCUMENT));
    let Some(server) = server_with_client_documents(documents.clone()).await else {
        return;
    };
    let passkey = owner();
    register(&server, &passkey).await;
    let tokens = granted(&server, &passkey, DOCUMENT).await;
    let read = add_and_get(&mcp(&server, &tokens.access).await).await;
    assert_eq!(read["version"]["author"]["label"], "Claude Code");
    server.advance(25 * 3600);
    issued(&refresh(&server, DOCUMENT, &tokens.refresh, &[]).await);
    assert_eq!(documents.fetches(), 1);
}

#[tokio::test]
async fn a_client_with_a_grant_outlives_the_unused_client_cleanup() {
    let Some((server, _, client_id, tokens)) = signed_in_client().await else {
        return;
    };
    server.advance(25 * 3600);
    registered_client(&server, "http://localhost/callback").await;
    issued(&refresh(&server, &client_id, &tokens.refresh, &[]).await);
}

#[tokio::test]
async fn token_endpoint_reads_clients_only_from_the_database() {
    let documents = FakeDocuments::new();
    documents.serve(DOCUMENT, &document(DOCUMENT));
    let Some(server) = server_with_client_documents(documents.clone()).await else {
        return;
    };
    for client_id in [DOCUMENT, "ddc_missing", "ddc_\0"] {
        let answer = refresh(&server, client_id, "ddf_unknown", &[]).await;
        assert_eq!(answer.status, 401, "{client_id:?}: {}", answer.body);
        assert_eq!(json(&answer), json!({"error": "invalid_client"}));
        assert!(answer.headers.contains("cache-control: no-store"));
    }
    assert_eq!(documents.fetches(), 0);
}

#[tokio::test]
async fn token_request_needs_each_parameter_once_in_a_form() {
    let Some(server) = server().await else { return };
    for name in ["grant_type", "code", "client_id", "code_verifier"] {
        for value in [None, Some("")] {
            assert_refused(
                &exchange(&server, "ddc_x", "ddk_x", &[(name, value)]).await,
                "invalid_request",
            );
        }
    }
    for name in ["refresh_token", "client_id"] {
        assert_refused(
            &refresh(&server, "ddc_x", "ddf_x", &[(name, None)]).await,
            "invalid_request",
        );
    }
    let repeated = server
        .post_form(
            "/oauth/token",
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", "ddf_x"),
                ("client_id", "ddc_x"),
                ("client_id", "ddc_x"),
            ],
        )
        .await;
    assert_refused(&repeated, "invalid_request");
    let repeated_redirect = server
        .post_form(
            "/oauth/token",
            &[
                ("grant_type", "authorization_code"),
                ("code", "ddk_x"),
                ("client_id", "ddc_x"),
                ("code_verifier", VERIFIER),
                ("redirect_uri", REDIRECT),
                ("redirect_uri", REDIRECT),
            ],
        )
        .await;
    assert_refused(&repeated_redirect, "invalid_request");
    let not_a_form = post_json(
        &server,
        "/oauth/token",
        &json!({"grant_type": "refresh_token"}),
    )
    .await;
    assert_refused(&not_a_form, "invalid_request");
    assert_refused(
        &exchange(
            &server,
            "ddc_x",
            "ddk_x",
            &[("grant_type", Some("password"))],
        )
        .await,
        "unsupported_grant_type",
    );
}

#[tokio::test]
async fn token_calls_delete_rows_expired_more_than_a_day_ago() {
    let Some((server, _, client_id, _)) = signed_in_client().await else {
        return;
    };
    let requests = "SELECT count(*) FROM oauth_requests";
    let tokens = "SELECT count(*) FROM oauth_tokens";
    server.advance(600 + 86_400);
    refresh(&server, &client_id, "ddf_unknown", &[]).await;
    assert_eq!(server.count(requests).await, 1);
    assert_eq!(server.count(tokens).await, 2);
    server.advance(1);
    refresh(&server, &client_id, "ddf_unknown", &[]).await;
    assert_eq!(server.count(requests).await, 0);
    assert_eq!(server.count("SELECT count(*) FROM oauth_codes").await, 0);
    server.advance(2999);
    refresh(&server, &client_id, "ddf_unknown", &[]).await;
    assert_eq!(server.count(tokens).await, 2);
    server.advance(1);
    refresh(&server, &client_id, "ddf_unknown", &[]).await;
    assert_eq!(server.count(tokens).await, 1);
}

#[tokio::test]
async fn exchange_waiting_on_a_client_being_deleted_is_invalid_grant() {
    let Some((server, passkey)) = owned_server().await else {
        return;
    };
    let client_id = registered_client(&server, "http://localhost/callback").await;
    let other = registered_client(&server, "http://localhost/callback").await;
    let code = authorized_code(&server, &passkey, &client_id).await;
    let deleting = server.db.connection().begin().await.unwrap();
    deleting
        .execute_unprepared(&format!(
            "UPDATE oauth_requests SET client_id = '{other}' WHERE client_id = '{client_id}'; DELETE FROM oauth_clients WHERE id = '{client_id}'"
        ))
        .await
        .unwrap();
    let commit_once_the_exchange_waits = async {
        let waiting = "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock'";
        let mut polls = 0;
        while server.count(waiting).await == 0 {
            polls += 1;
            assert!(polls < 100_000, "the exchange never waited for the client");
        }
        deleting.commit().await.unwrap();
    };
    let (answer, ()) = tokio::join!(
        exchange(&server, &client_id, &code, &[]),
        commit_once_the_exchange_waits
    );
    assert_refused(&answer, "invalid_grant");
    for table in ["oauth_grants", "oauth_tokens", "tokens"] {
        let rows = format!("SELECT count(*) FROM {table}");
        assert_eq!(server.count(&rows).await, 0, "{table}");
    }
}
