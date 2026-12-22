use dedodurod_test_support::{
    Answer, FakeDocuments, Owner, TestServer, owner, register, server, server_at,
    server_with_client_documents, sign,
};
use sea_orm::{ConnectionTrait, DbBackend, Statement, TransactionTrait};
use serde_json::{Value, json};
use std::collections::HashMap;
use url::Url;
use webauthn_rs::prelude::PublicKeyCredential;

const RESOURCE_METADATA: &str =
    "Bearer resource_metadata=\"https://dedoduro.test/.well-known/oauth-protected-resource/mcp\"";
const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
const DOCUMENT: &str = "https://app.example/client.json";

fn json(answer: &Answer) -> Value {
    serde_json::from_str(&answer.body).unwrap_or_else(|_| panic!("not JSON: {}", answer.body))
}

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

async fn count(server: &TestServer, sql: &str) -> i64 {
    server
        .db
        .connection()
        .query_one_raw(Statement::from_string(DbBackend::Postgres, sql))
        .await
        .unwrap()
        .unwrap()
        .try_get_by_index::<i64>(0)
        .unwrap()
}

fn document(url: &str) -> Value {
    json!({
        "client_id": url,
        "client_name": "Claude Code",
        "redirect_uris": ["http://localhost/callback"]
    })
}

async fn registered_client(server: &TestServer, redirect_uri: &str) -> String {
    let answer = post_json(
        server,
        "/oauth/register",
        &json!({"client_name": "Claude Code", "redirect_uris": [redirect_uri]}),
    )
    .await;
    assert_eq!(answer.status, 201, "{}", answer.body);
    json(&answer)["client_id"].as_str().unwrap().to_owned()
}

fn authorize_path(client_id: &str, changes: &[(&str, Option<&str>)]) -> String {
    let mut params: Vec<(&str, &str)> = vec![
        ("response_type", "code"),
        ("client_id", client_id),
        ("redirect_uri", "http://localhost:49152/callback"),
        ("code_challenge", CHALLENGE),
        ("code_challenge_method", "S256"),
        ("state", "abc"),
        ("scope", "diary"),
    ];
    for (name, value) in changes {
        params.retain(|(existing, _)| existing != name);
        if let Some(value) = value {
            params.push((name, value));
        }
    }
    let query = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(params)
        .finish();
    format!("/oauth/authorize?{query}")
}

fn location(answer: &Answer) -> Url {
    answer
        .headers
        .lines()
        .find_map(|line| line.strip_prefix("location: "))
        .unwrap_or_else(|| panic!("no location in {}", answer.headers))
        .parse()
        .unwrap()
}

fn parameters(url: &Url) -> HashMap<String, String> {
    url.query_pairs()
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect()
}

fn request_id(page: &Answer) -> String {
    let marker = "data-start=\"authorize/";
    let from = page.body.find(marker).unwrap() + marker.len();
    page.body[from..from + 36].to_owned()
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
        count(
            &server,
            &format!(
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
        count(
            &server,
            &format!(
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
    assert_eq!(count(&server, "SELECT count(*) FROM oauth_codes").await, 1);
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
    assert_eq!(count(&server, "SELECT count(*) FROM oauth_codes").await, 0);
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
    assert_eq!(
        count(&server, "SELECT count(*) FROM oauth_requests").await,
        0
    );
    assert_eq!(start_sign_in(&server, &id).await.status, 410);
    let again = server
        .post_json(&format!("/oauth/authorize/{id}/deny"), &json!({}), &[])
        .await;
    assert_eq!(again.status, 410, "{}", again.body);
    assert_eq!(count(&server, "SELECT count(*) FROM oauth_codes").await, 0);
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
    assert_eq!(count(&server, &rows(&abandoned)).await, 0);
    assert_eq!(count(&server, &rows(&finished)).await, 1);
    assert_eq!(count(&server, "SELECT count(*) FROM oauth_codes").await, 1);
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
    assert_eq!(count(&server, &oldest).await, 1);
    let newest = request_id(&server.get(&path, None).await);
    let unfinished = "SELECT count(*) FROM oauth_requests WHERE finished_at IS NULL";
    assert_eq!(count(&server, unfinished).await, 1000);
    assert_eq!(count(&server, &oldest).await, 0);
    assert_eq!(
        count(
            &server,
            &format!("SELECT count(*) FROM oauth_requests WHERE id = '{newest}'")
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &server,
            "SELECT count(*) FROM oauth_requests WHERE finished_at IS NOT NULL"
        )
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
        while count(&server, waiting).await == 0 {
            polls += 1;
            assert!(polls < 100_000, "the trim never waited for the row");
        }
        finishing.commit().await.unwrap();
    };
    let (page, ()) = tokio::join!(server.get(&path, None), commit_once_the_trim_waits);
    assert_eq!(page.status, 200, "{}", page.body);
    assert_eq!(count(&server, "SELECT count(*) FROM oauth_codes").await, 1);
    assert_eq!(
        count(
            &server,
            "SELECT count(*) FROM oauth_requests WHERE finished_at IS NOT NULL"
        )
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
    assert_eq!(
        count(&server, "SELECT count(*) FROM oauth_requests").await,
        1
    );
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
        count(
            &server,
            &format!(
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
    assert_eq!(count(&server, "SELECT count(*) FROM oauth_codes").await, 0);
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
    assert_eq!(count(&server, "SELECT count(*) FROM oauth_codes").await, 0);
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
        count(
            &server,
            "SELECT count(*) FROM oauth_requests WHERE finished_at IS NULL"
        )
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
