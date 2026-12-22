use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use dedoduro_core::secret::Secret;
use dedodurod::auth::hash_token;
use dedodurod::config::OidcConfig;
use dedodurod_test_support::{
    Answer, TestServer, authorize_path, json, parameters, registered_client, request_id, server,
    server_with_oidc, server_with_oidc_at,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use url::Url;

const CLIENT_ID: &str = "dedoduro";
const CLIENT_SECRET: &str = "pa:ss%wo+rd";
const SUBJECT: &str = "owner-1234";
const NOT_THE_OWNER: &str = "you signed in as someone who is not this diary";
const UNUSABLE: &str = "the sign-in provider";

#[derive(Default)]
struct Behaviour {
    issuer: Option<String>,
    authorization_endpoint: Option<String>,
    token_endpoint: Option<String>,
    claims: Value,
    token_answer: Option<(u16, String)>,
    token_padding: usize,
    discovery_padding: usize,
}

struct Exchange {
    authorization: String,
    form: HashMap<String, String>,
}

struct Provider {
    issuer: String,
    behaviour: Mutex<Behaviour>,
    exchanges: Mutex<Vec<Exchange>>,
}

impl Provider {
    async fn serve() -> Arc<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let provider = Arc::new(Self {
            issuer: format!("http://{}", listener.local_addr().unwrap()),
            behaviour: Mutex::new(Behaviour::default()),
            exchanges: Mutex::new(Vec::new()),
        });
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/token", post(token))
            .route("/elsewhere", post(token))
            .with_state(provider.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        provider
    }

    fn config(&self) -> OidcConfig {
        OidcConfig {
            issuer: self.issuer.clone(),
            client_id: CLIENT_ID.to_owned(),
            client_secret: Secret::new(CLIENT_SECRET.to_owned()),
            subject: SUBJECT.to_owned(),
            name: "Keycloak".to_owned(),
            only: false,
        }
    }

    fn change(&self, change: impl FnOnce(&mut Behaviour)) {
        change(&mut self.behaviour.lock().unwrap());
    }

    fn claims(&self, server: &TestServer, nonce: &str) -> Value {
        json!({
            "iss": self.issuer,
            "sub": SUBJECT,
            "aud": [CLIENT_ID, "account"],
            "azp": CLIENT_ID,
            "exp": server.now().unix_timestamp() + 60,
            "nonce": nonce,
        })
    }

    fn exchanges(&self) -> usize {
        self.exchanges.lock().unwrap().len()
    }
}

async fn discovery(State(provider): State<Arc<Provider>>) -> Json<Value> {
    let behaviour = provider.behaviour.lock().unwrap();
    let issuer = behaviour.issuer.as_ref().unwrap_or(&provider.issuer);
    let token_endpoint = behaviour
        .token_endpoint
        .clone()
        .unwrap_or_else(|| format!("{}/token", provider.issuer));
    let authorization_endpoint = behaviour
        .authorization_endpoint
        .clone()
        .unwrap_or_else(|| format!("{}/auth?tenant=7", provider.issuer));
    Json(json!({
        "issuer": issuer,
        "authorization_endpoint": authorization_endpoint,
        "token_endpoint": token_endpoint,
        "padding": "x".repeat(behaviour.discovery_padding),
    }))
}

async fn token(
    State(provider): State<Arc<Provider>>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let authorization = headers
        .get(header::AUTHORIZATION)
        .map(|value| value.to_str().unwrap().to_owned())
        .unwrap_or_default();
    provider.exchanges.lock().unwrap().push(Exchange {
        authorization,
        form,
    });
    let behaviour = provider.behaviour.lock().unwrap();
    if let Some((status, body)) = &behaviour.token_answer {
        let status = StatusCode::from_u16(*status).unwrap();
        let location = [(header::LOCATION, format!("{}/elsewhere", provider.issuer))];
        return (status, location, body.clone()).into_response();
    }
    let payload = URL_SAFE_NO_PAD.encode(behaviour.claims.to_string());
    Json(json!({
        "id_token": format!("e30.{payload}.c2ln"),
        "padding": "x".repeat(behaviour.token_padding),
    }))
    .into_response()
}

struct SignIn {
    state: String,
    nonce: String,
    cookie: String,
}

async fn consent_page(server: &TestServer) -> Answer {
    let client_id = registered_client(server, "http://localhost/callback").await;
    let page = server.get(&authorize_path(&client_id, &[]), None).await;
    assert_eq!(page.status, 200, "{}", page.body);
    page
}

async fn pending_request(server: &TestServer) -> String {
    request_id(&consent_page(server).await)
}

async fn post_start(server: &TestServer, id: &str, headers: &[&str]) -> Answer {
    server
        .post_json(&format!("/oauth/authorize/{id}/oidc"), &json!({}), headers)
        .await
}

async fn start(server: &TestServer, id: &str) -> SignIn {
    let answer = post_start(server, id, &[]).await;
    assert_eq!(answer.status, 200, "{}", answer.body);
    let url: Url = json(&answer)["redirect"].as_str().unwrap().parse().unwrap();
    let query = parameters(&url);
    let cookie = answer.header("set-cookie").unwrap();
    SignIn {
        state: query["state"].clone(),
        nonce: query["nonce"].clone(),
        cookie: cookie.split(';').next().unwrap().to_owned(),
    }
}

async fn callback(server: &TestServer, query: &[(&str, &str)], cookie: Option<&str>) -> Answer {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(query)
        .finish();
    let cookie = cookie.map(|cookie| format!("Cookie: theme=dark; {cookie}"));
    let headers: Vec<&str> = cookie.iter().map(String::as_str).collect();
    server
        .get_with_headers(&format!("/oauth/oidc/callback?{query}"), &headers)
        .await
}

async fn come_back(server: &TestServer, sign_in: &SignIn) -> Answer {
    callback(
        server,
        &[("code", "provider-code"), ("state", &sign_in.state)],
        Some(&sign_in.cookie),
    )
    .await
}

async fn codes(server: &TestServer) -> i64 {
    server.count("SELECT count(*) FROM oauth_codes").await
}

async fn requests(server: &TestServer) -> i64 {
    server.count("SELECT count(*) FROM oauth_requests").await
}

fn redirected_code(answer: &Answer) -> HashMap<String, String> {
    assert_eq!(answer.status, 303, "{}", answer.body);
    let redirect: Url = answer.header("location").unwrap().parse().unwrap();
    assert_eq!(
        redirect.origin().ascii_serialization(),
        "http://localhost:49152"
    );
    parameters(&redirect)
}

fn assert_cookie_cleared(answer: &Answer) {
    assert_eq!(
        answer.header("set-cookie"),
        Some("__Host-dedoduro_oidc=; Secure; HttpOnly; SameSite=Lax; Path=/; Max-Age=0"),
        "{}",
        answer.headers
    );
}

async fn setup() -> Option<(TestServer, Arc<Provider>)> {
    let provider = Provider::serve().await;
    let server = server_with_oidc(provider.config()).await?;
    Some((server, provider))
}

#[tokio::test]
async fn oidc_sign_in_redirects_back_with_code() {
    let Some((server, provider)) = setup().await else {
        return;
    };
    let page = consent_page(&server).await;
    let id = request_id(&page);
    assert!(page.body.contains("data-ceremony=\"oidc\""));
    assert!(
        page.body
            .contains(&format!("data-start=\"authorize/{id}/oidc\""))
    );
    assert!(page.body.contains("Sign in with Keycloak"));
    assert!(page.body.contains("No passkey yet"));

    let started = post_start(&server, &id, &[]).await;
    let cookie = started.header("set-cookie").unwrap().to_owned();
    let url: Url = json(&started)["redirect"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let query = parameters(&url);
    let state = &query["state"];
    assert_eq!(
        cookie,
        format!(
            "__Host-dedoduro_oidc={state}; Secure; HttpOnly; SameSite=Lax; Path=/; Max-Age=600"
        )
    );
    assert_eq!(
        url.as_str().split('?').next().unwrap(),
        format!("{}/auth", provider.issuer)
    );
    assert_eq!(query["tenant"], "7");
    assert_eq!(query["response_type"], "code");
    assert_eq!(query["client_id"], CLIENT_ID);
    assert_eq!(
        query["redirect_uri"],
        "https://dedoduro.test/oauth/oidc/callback"
    );
    assert_eq!(query["scope"], "openid");
    assert_eq!(query["code_challenge_method"], "S256");
    assert_eq!(state.len(), 43);
    assert_eq!(query["nonce"].len(), 43);
    assert_ne!(*state, query["nonce"]);

    provider.change(|behaviour| behaviour.claims = provider.claims(&server, &query["nonce"]));
    let done = callback(
        &server,
        &[("code", "provider-code"), ("state", state)],
        Some(&format!("__Host-dedoduro_oidc={state}")),
    )
    .await;

    let found = redirected_code(&done);
    assert_cookie_cleared(&done);
    assert!(found["code"].starts_with("ddk_"));
    assert_eq!(found["state"], "abc");
    assert_eq!(found["iss"], "https://dedoduro.test");
    assert_eq!(codes(&server).await, 1);

    let exchanges = provider.exchanges.lock().unwrap();
    let [exchange] = exchanges.as_slice() else {
        panic!("{} exchanges", exchanges.len());
    };
    let form = &exchange.form;
    assert_eq!(form["grant_type"], "authorization_code");
    assert_eq!(form["code"], "provider-code");
    assert_eq!(
        form["redirect_uri"],
        "https://dedoduro.test/oauth/oidc/callback"
    );
    assert_eq!(form["code_verifier"].len(), 43);
    assert_eq!(
        URL_SAFE_NO_PAD.encode(hash_token(&form["code_verifier"])),
        query["code_challenge"]
    );
    let basic = exchange.authorization.strip_prefix("Basic ").unwrap();
    assert_eq!(
        String::from_utf8(STANDARD.decode(basic).unwrap()).unwrap(),
        "dedoduro:pa%3Ass%25wo%2Brd"
    );
}

#[tokio::test]
async fn a_loopback_address_signs_in_with_an_unprefixed_cookie() {
    let provider = Provider::serve().await;
    let Some(server) = server_with_oidc_at("http://127.0.0.1:8080", provider.config()).await else {
        return;
    };
    let page = consent_page(&server).await;
    assert!(page.body.contains("data-ceremony=\"oidc\""));
    assert!(!page.body.contains("cannot sign in here"), "{}", page.body);
    let id = request_id(&page);

    let started = post_start(&server, &id, &[]).await;
    let url: Url = json(&started)["redirect"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let query = parameters(&url);
    let state = &query["state"];
    assert_eq!(
        started.header("set-cookie").unwrap(),
        format!("dedoduro_oidc={state}; HttpOnly; SameSite=Lax; Path=/; Max-Age=600")
    );
    provider.change(|behaviour| behaviour.claims = provider.claims(&server, &query["nonce"]));
    let sent = [("code", "provider-code"), ("state", state.as_str())];

    let prefixed = callback(
        &server,
        &sent,
        Some(&format!("__Host-dedoduro_oidc={state}")),
    )
    .await;
    let done = callback(&server, &sent, Some(&format!("dedoduro_oidc={state}"))).await;

    assert_eq!(prefixed.status, 400, "{}", prefixed.body);
    redirected_code(&done);
    for answer in [prefixed, done] {
        assert_eq!(
            answer.header("set-cookie"),
            Some("dedoduro_oidc=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0")
        );
    }
}

#[tokio::test]
async fn oidc_is_ignored_while_oauth_is_off() {
    let provider = Provider::serve().await;
    let Some(server) = server_with_oidc_at("http://dedoduro.lan:8080", provider.config()).await
    else {
        return;
    };

    let health = server.get("/healthz", None).await;
    let start = post_start(&server, "0198c1de-0000-7000-8000-000000000000", &[]).await;
    let back = server.get("/oauth/oidc/callback?state=x", None).await;

    assert_eq!(health.status, 200, "{}", health.body);
    assert_eq!(start.status, 401, "{}", start.body);
    assert_eq!(back.status, 401, "{}", back.body);
}

#[tokio::test]
async fn oidc_wrong_subject_is_refused() {
    let Some((server, provider)) = setup().await else {
        return;
    };
    let id = pending_request(&server).await;
    let sign_in = start(&server, &id).await;
    let mut claims = provider.claims(&server, &sign_in.nonce);
    claims["sub"] = json!("somebody-else");
    provider.change(|behaviour| behaviour.claims = claims);

    let answer = come_back(&server, &sign_in).await;

    assert_eq!(answer.status, 403, "{}", answer.body);
    assert!(answer.body.contains(NOT_THE_OWNER), "{}", answer.body);
    assert!(answer.header("location").is_none());
    assert_cookie_cleared(&answer);
    assert_eq!(codes(&server).await, 0);
    assert_eq!(requests(&server).await, 0);
}

#[tokio::test]
async fn oidc_refuses_wrong_nonce_audience_issuer_or_azp() {
    let Some((server, provider)) = setup().await else {
        return;
    };
    let id = pending_request(&server).await;
    for (claim, value) in [
        ("nonce", json!("another-nonce")),
        ("nonce", Value::Null),
        ("aud", json!("another-client")),
        ("aud", json!(["account"])),
        ("iss", json!("https://other.example")),
        ("azp", json!("another-client")),
    ] {
        let sign_in = start(&server, &id).await;
        let mut claims = provider.claims(&server, &sign_in.nonce);
        claims[claim] = value.clone();
        claims["sub"] = json!("somebody-else");
        provider.change(|behaviour| behaviour.claims = claims);

        let answer = come_back(&server, &sign_in).await;

        assert_eq!(answer.status, 502, "{claim} {value}: {}", answer.body);
        assert!(answer.body.contains(UNUSABLE), "{claim}: {}", answer.body);
        assert_cookie_cleared(&answer);
    }
    assert_eq!(codes(&server).await, 0);
    assert_eq!(requests(&server).await, 1);
}

#[tokio::test]
async fn oidc_expired_id_token_is_refused() {
    let Some((server, provider)) = setup().await else {
        return;
    };
    let id = pending_request(&server).await;
    let sign_in = start(&server, &id).await;
    let mut claims = provider.claims(&server, &sign_in.nonce);
    claims["exp"] = json!(server.now().unix_timestamp());
    provider.change(|behaviour| behaviour.claims = claims);

    let answer = come_back(&server, &sign_in).await;

    assert_eq!(answer.status, 502, "{}", answer.body);
    assert_eq!(codes(&server).await, 0);
}

#[tokio::test]
async fn oidc_failed_exchange_leaves_the_request_to_try_again() {
    let Some((server, provider)) = setup().await else {
        return;
    };
    let id = pending_request(&server).await;
    for (status, body) in [
        (400, "{\"error\": \"invalid_grant\"}".to_owned()),
        (307, String::new()),
        (200, "not JSON".to_owned()),
        (200, "{\"access_token\": \"a\"}".to_owned()),
        (200, "{\"id_token\": \"a.b.c\"}".to_owned()),
    ] {
        let sign_in = start(&server, &id).await;
        let before = provider.exchanges();
        provider.change(|behaviour| behaviour.token_answer = Some((status, body)));

        let answer = come_back(&server, &sign_in).await;

        assert_eq!(answer.status, 502, "{status}: {}", answer.body);
        assert!(!answer.body.contains("invalid_grant"), "{}", answer.body);
        assert!(
            answer.body.contains("go back and try again"),
            "{}",
            answer.body
        );
        assert_eq!(provider.exchanges(), before + 1, "{status}");
    }
    let sign_in = start(&server, &id).await;
    let claims = provider.claims(&server, &sign_in.nonce);
    provider.change(|behaviour| {
        behaviour.token_answer = None;
        behaviour.token_padding = 65 * 1024;
        behaviour.claims = claims;
    });
    let large = come_back(&server, &sign_in).await;
    assert_eq!(large.status, 502, "{}", large.body);

    let sign_in = start(&server, &id).await;
    let claims = provider.claims(&server, &sign_in.nonce);
    provider.change(|behaviour| {
        behaviour.token_padding = 0;
        behaviour.claims = claims;
    });
    redirected_code(&come_back(&server, &sign_in).await);
}

#[tokio::test]
async fn oidc_state_works_once() {
    let Some((server, provider)) = setup().await else {
        return;
    };
    let id = pending_request(&server).await;
    let replaced = start(&server, &id).await;
    let failed = start(&server, &id).await;
    provider.change(|behaviour| behaviour.token_answer = Some((400, String::new())));

    let stale = come_back(&server, &replaced).await;
    assert_eq!(stale.status, 400, "{}", stale.body);
    assert_cookie_cleared(&stale);
    assert_eq!(come_back(&server, &failed).await.status, 502);
    let replayed = come_back(&server, &failed).await;
    assert_eq!(replayed.status, 400, "{}", replayed.body);
    assert_eq!(provider.exchanges(), 1);

    let sign_in = start(&server, &id).await;
    let claims = provider.claims(&server, &sign_in.nonce);
    provider.change(|behaviour| {
        behaviour.token_answer = None;
        behaviour.claims = claims;
    });
    redirected_code(&come_back(&server, &sign_in).await);
    let again = come_back(&server, &sign_in).await;

    assert_eq!(again.status, 400, "{}", again.body);
    assert_eq!(provider.exchanges(), 2);
    assert_eq!(codes(&server).await, 1);
}

#[tokio::test]
async fn oidc_sign_in_expires_with_the_request() {
    let Some((server, provider)) = setup().await else {
        return;
    };
    let id = pending_request(&server).await;
    let sign_in = start(&server, &id).await;
    server.advance(600);

    let late = come_back(&server, &sign_in).await;
    let restart = post_start(&server, &id, &[]).await;

    assert_eq!(late.status, 400, "{}", late.body);
    assert_eq!(restart.status, 410, "{}", restart.body);
    assert!(restart.header("set-cookie").is_none());
    assert_eq!(provider.exchanges(), 0);
    assert_eq!(codes(&server).await, 0);
}

#[tokio::test]
async fn oidc_callback_from_another_browser_is_refused() {
    let Some((server, provider)) = setup().await else {
        return;
    };
    let id = pending_request(&server).await;
    let sign_in = start(&server, &id).await;
    let claims = provider.claims(&server, &sign_in.nonce);
    provider.change(|behaviour| behaviour.claims = claims);
    let query = [("code", "provider-code"), ("state", sign_in.state.as_str())];

    let unprefixed = format!("dedoduro_oidc={}", sign_in.state);
    for cookie in [
        None,
        Some("__Host-dedoduro_oidc=another-state"),
        Some(unprefixed.as_str()),
    ] {
        let answer = callback(&server, &query, cookie).await;
        assert_eq!(answer.status, 400, "{cookie:?}: {}", answer.body);
        assert_cookie_cleared(&answer);
    }
    let denial = callback(
        &server,
        &[("error", "access_denied"), ("state", &sign_in.state)],
        None,
    )
    .await;
    assert_eq!(denial.status, 400, "{}", denial.body);
    let stateless = callback(&server, &[("code", "c")], Some(&sign_in.cookie)).await;
    assert_eq!(stateless.status, 400, "{}", stateless.body);
    assert_eq!(provider.exchanges(), 0);
    assert_eq!(codes(&server).await, 0);

    redirected_code(&come_back(&server, &sign_in).await);
}

#[tokio::test]
async fn cross_site_oidc_start_is_refused() {
    let Some((server, _provider)) = setup().await else {
        return;
    };
    let id = pending_request(&server).await;
    for header in ["Sec-Fetch-Site: cross-site", "Origin: https://evil.example"] {
        let answer = post_start(&server, &id, &[header]).await;
        assert_eq!(answer.status, 403, "{header}: {}", answer.body);
        assert!(answer.header("set-cookie").is_none());
    }
    let link = server
        .get(&format!("/oauth/authorize/{id}/oidc"), None)
        .await;
    assert_eq!(link.status, 405, "{}", link.body);
    assert_eq!(
        server
            .count("SELECT count(*) FROM oauth_requests WHERE oidc_state_hash IS NOT NULL")
            .await,
        0
    );
}

#[tokio::test]
async fn oidc_provider_error_redirects_with_access_denied() {
    let Some((server, provider)) = setup().await else {
        return;
    };
    let id = pending_request(&server).await;
    let sign_in = start(&server, &id).await;

    let answer = callback(
        &server,
        &[("error", "login_required"), ("state", &sign_in.state)],
        Some(&sign_in.cookie),
    )
    .await;

    let found = redirected_code(&answer);
    assert_eq!(found["error"], "access_denied");
    assert_eq!(found["state"], "abc");
    assert_eq!(found["iss"], "https://dedoduro.test");
    assert_cookie_cleared(&answer);
    assert_eq!(provider.exchanges(), 0);
    assert_eq!(requests(&server).await, 0);
}

#[tokio::test]
async fn oidc_only_hides_the_passkey_button() {
    let provider = Provider::serve().await;
    let config = OidcConfig {
        only: true,
        ..provider.config()
    };
    let Some(server) = server_with_oidc(config).await else {
        return;
    };
    let page = consent_page(&server).await;
    assert!(page.body.contains("data-ceremony=\"oidc\""));
    assert!(page.body.contains("data-ceremony=\"deny\""));
    assert!(!page.body.contains("data-ceremony=\"sign-in\""));
    assert!(!page.body.contains("with a passkey"), "{}", page.body);
    assert!(!page.body.contains("No passkey yet"), "{}", page.body);
}

#[tokio::test]
async fn discovery_with_other_issuer_is_refused() {
    let Some((server, provider)) = setup().await else {
        return;
    };
    let id = pending_request(&server).await;
    provider.change(|behaviour| behaviour.issuer = Some(format!("{}/", provider.issuer)));

    let answer = post_start(&server, &id, &[]).await;

    assert_eq!(answer.status, 502, "{}", answer.body);
    assert!(json(&answer)["error"].as_str().unwrap().contains(UNUSABLE));
    assert!(!answer.body.contains(&provider.issuer));
    assert!(answer.header("set-cookie").is_none());

    provider.change(|behaviour| behaviour.issuer = None);
    start(&server, &id).await;
}

#[tokio::test]
async fn discovery_refuses_a_plain_http_endpoint_and_a_large_document() {
    let Some((server, provider)) = setup().await else {
        return;
    };
    let id = pending_request(&server).await;
    provider.change(|behaviour| {
        behaviour.token_endpoint = Some("http://provider.example/token".to_owned());
    });
    let plain = post_start(&server, &id, &[]).await;
    assert_eq!(plain.status, 502, "{}", plain.body);

    provider.change(|behaviour| {
        behaviour.token_endpoint = None;
        behaviour.authorization_endpoint = Some("http://provider.example/auth".to_owned());
    });
    let plain = post_start(&server, &id, &[]).await;
    assert_eq!(plain.status, 502, "{}", plain.body);

    provider.change(|behaviour| {
        behaviour.authorization_endpoint = None;
        behaviour.discovery_padding = 65 * 1024;
    });
    let large = post_start(&server, &id, &[]).await;
    assert_eq!(large.status, 502, "{}", large.body);
}

#[tokio::test]
async fn oidc_routes_are_absent_without_configuration() {
    let Some(server) = server().await else { return };
    let id = pending_request(&server).await;

    let start = post_start(&server, &id, &[]).await;
    let back = server.get("/oauth/oidc/callback?state=x", None).await;

    assert_eq!(start.status, 401, "{}", start.body);
    assert_eq!(back.status, 401, "{}", back.body);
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
    assert!(!page.body.contains("data-ceremony=\"oidc\""));
}
