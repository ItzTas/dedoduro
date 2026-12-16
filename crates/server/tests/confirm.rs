use dedoduro_core::error::CoreError;
use dedoduro_core::ids::PendingId;
use dedodurod::admin;
use dedodurod_test_support::{Advancer, Answer, PUBLIC_URL, TestServer, server, server_at};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ClientCapabilities, ClientConfig,
    ElicitRequestParams, ElicitResult, ElicitationAction, ElicitationCapability, Implementation,
    ProtocolVersion, UrlElicitationCapability,
};
use rmcp::service::{ClientLifecycleMode, ClientServiceExt, RequestContext, RunningService};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::{ClientHandler, ErrorData, RoleClient};
use sea_orm::{ConnectionTrait, DbBackend, Statement};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use time::format_description::well_known::Rfc3339;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use url::Url;
use webauthn_authenticator_rs::WebauthnAuthenticator;
use webauthn_authenticator_rs::softpasskey::SoftPasskey;
use webauthn_rs::prelude::{
    CreationChallengeResponse, PublicKeyCredential, RequestChallengeResponse,
};

fn json(answer: &Answer) -> Value {
    serde_json::from_str(&answer.body).unwrap_or_else(|_| panic!("not JSON: {}", answer.body))
}

async fn post(
    address: SocketAddr,
    path: &str,
    token: Option<&str>,
    body: Option<&Value>,
) -> Answer {
    let headers = token
        .map(|token| ("Authorization", format!("Bearer {token}")))
        .into_iter()
        .collect::<Vec<_>>();
    post_with(address, path, &headers, body).await
}

async fn post_with(
    address: SocketAddr,
    path: &str,
    headers: &[(&str, String)],
    body: Option<&Value>,
) -> Answer {
    let body = body.map(Value::to_string).unwrap_or_default();
    let mut request = format!(
        "POST {path} HTTP/1.1\r\nHost: dedoduro\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    request.push_str(&body);
    let mut stream = TcpStream::connect(address).await.unwrap();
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

fn origin() -> Url {
    PUBLIC_URL.parse().unwrap()
}

fn owner() -> Arc<Mutex<SoftPasskey>> {
    Arc::new(Mutex::new(SoftPasskey::new(true)))
}

async fn register(server: &TestServer, passkey: &Arc<Mutex<SoftPasskey>>) -> String {
    let (code, link) = admin::passkey_code(server.db.connection(), &server.clock(), &origin())
        .await
        .unwrap();
    let code = code.expose().to_string();
    assert_eq!(
        link.as_str(),
        format!("{PUBLIC_URL}/passkey/register?code={code}")
    );
    let page = server
        .get(&format!("/passkey/register?code={code}"), None)
        .await;
    assert_eq!(page.status, 200, "{}", page.body);
    let start = post(
        server.address,
        "/passkey/register/start",
        None,
        Some(&json!({"code": code})),
    )
    .await;
    assert_eq!(start.status, 200, "{}", start.body);
    let options: CreationChallengeResponse = serde_json::from_str(&start.body).unwrap();
    let credential = passkey
        .lock()
        .unwrap()
        .do_registration(origin(), options)
        .unwrap();
    let finish = post(
        server.address,
        "/passkey/register/finish",
        None,
        Some(&json!({"code": code, "label": "laptop", "credential": credential})),
    )
    .await;
    assert_eq!(finish.status, 200, "{}", finish.body);
    code
}

async fn start(address: SocketAddr, pending: &str) -> Answer {
    post(
        address,
        &format!("/confirm/{pending}/start"),
        None,
        Some(&json!({})),
    )
    .await
}

fn sign(passkey: &Arc<Mutex<SoftPasskey>>, start: &Answer) -> PublicKeyCredential {
    assert_eq!(start.status, 200, "{}", start.body);
    let options: RequestChallengeResponse = serde_json::from_str(&start.body).unwrap();
    passkey
        .lock()
        .unwrap()
        .do_authentication(origin(), options)
        .unwrap()
}

async fn finish(address: SocketAddr, pending: &str, credential: &PublicKeyCredential) -> Answer {
    post(
        address,
        &format!("/confirm/{pending}/finish"),
        None,
        Some(&serde_json::to_value(credential).unwrap()),
    )
    .await
}

async fn confirm(address: SocketAddr, passkey: &Arc<Mutex<SoftPasskey>>, pending: &str) -> Answer {
    let started = start(address, pending).await;
    let credential = sign(passkey, &started);
    finish(address, pending, &credential).await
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

async fn exists(server: &TestServer, id: &str) -> bool {
    count(
        server,
        &format!("SELECT count(*) FROM records WHERE id = '{id}'"),
    )
    .await
        == 1
}

async fn add_note(server: &TestServer, token: &str, title: &str) -> String {
    let client = connect(
        server,
        token,
        Browser::new(server, None, ElicitationAction::Cancel),
    )
    .await;
    let answer = ok(
        &client,
        "add",
        json!({"kind": "note", "project": "none", "title": title, "body": "evidence"}),
    )
    .await;
    answer
        .lines()
        .find_map(|line| line.strip_prefix("id: "))
        .unwrap()
        .to_string()
}

async fn api_delete(server: &TestServer, token: &str, id: &str) -> Value {
    let reply = post(
        server.address,
        "/api/v1/delete",
        Some(token),
        Some(&json!({"id": id})),
    )
    .await;
    assert_eq!(reply.status, 202, "{}", reply.body);
    json(&reply)
}

async fn state(server: &TestServer, token: &str, pending: &str) -> Value {
    let reply = server
        .get(
            &format!("/api/v1/pending/{pending}"),
            Some(&format!("Bearer {}", token)),
        )
        .await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    json(&reply)
}

fn pending_of(answer: &Value) -> String {
    answer["id"].as_str().unwrap().to_string()
}

#[derive(Clone)]
enum AfterAccept {
    Nothing,
    Confirm,
    Advance(Advancer),
}

#[derive(Clone)]
struct Browser {
    address: SocketAddr,
    passkey: Option<Arc<Mutex<SoftPasskey>>>,
    reply: ElicitationAction,
    after_accept: AfterAccept,
    legacy: bool,
    url_elicitation: bool,
    seen: Arc<Mutex<Vec<(String, String, String)>>>,
}

impl Browser {
    fn new(
        server: &TestServer,
        passkey: Option<Arc<Mutex<SoftPasskey>>>,
        reply: ElicitationAction,
    ) -> Self {
        Self {
            address: server.address,
            passkey,
            reply,
            after_accept: AfterAccept::Nothing,
            legacy: false,
            url_elicitation: true,
            seen: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn seen(&self) -> Vec<(String, String, String)> {
        self.seen.lock().unwrap().clone()
    }
}

impl ClientHandler for Browser {
    async fn create_elicitation(
        &self,
        request: ElicitRequestParams,
        _context: RequestContext<RoleClient>,
    ) -> Result<ElicitResult, ErrorData> {
        let ElicitRequestParams::UrlElicitationParams {
            message,
            url,
            elicitation_id,
            ..
        } = request
        else {
            return Ok(ElicitResult::new(ElicitationAction::Decline));
        };
        self.seen
            .lock()
            .unwrap()
            .push((message, url.clone(), elicitation_id));
        let pending = url.rsplit('/').next().unwrap().to_string();
        match (&self.after_accept, &self.passkey) {
            (AfterAccept::Advance(advance), _) => advance(121),
            (AfterAccept::Confirm, Some(passkey)) => {
                let (address, passkey) = (self.address, passkey.clone());
                tokio::spawn(async move {
                    let done = confirm(address, &passkey, &pending).await;
                    assert_eq!(done.status, 200, "{}", done.body);
                });
            }
            (_, Some(passkey)) => {
                let done = confirm(self.address, passkey, &pending).await;
                assert_eq!(done.status, 200, "{}", done.body);
            }
            (_, None) => {}
        }
        Ok(ElicitResult::new(self.reply.clone()))
    }

    fn get_info(&self) -> ClientConfig {
        let mut capabilities = ClientCapabilities::default();
        if self.url_elicitation {
            capabilities.elicitation =
                Some(ElicitationCapability::new().with_url(UrlElicitationCapability::new()));
        }
        let mut config = ClientConfig::new(capabilities, Implementation::new("browser", "1"));
        if self.legacy {
            config.protocol_version = ProtocolVersion::V_2025_11_25;
        }
        config
    }
}

type Client = RunningService<RoleClient, Browser>;

async fn connect(server: &TestServer, token: &str, browser: Browser) -> Client {
    let config =
        StreamableHttpClientTransportConfig::with_uri(format!("http://{}/mcp", server.address))
            .auth_header(token);
    let transport: StreamableHttpClientTransport<reqwest::Client> =
        StreamableHttpClientTransport::from_config(config);
    let lifecycle = if browser.legacy {
        ClientLifecycleMode::Initialize
    } else {
        ClientLifecycleMode::Discover {
            preferred_versions: vec![ProtocolVersion::V_2026_07_28],
        }
    };
    browser
        .serve_with_lifecycle(transport, lifecycle)
        .await
        .unwrap()
}

async fn call(client: &Client, tool: &'static str, arguments: Value) -> CallToolResult {
    let Value::Object(arguments) = arguments else {
        panic!("arguments must be an object");
    };
    client
        .call_tool(CallToolRequestParams::new(tool).with_arguments(arguments))
        .await
        .unwrap()
}

fn text(result: &CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|content| content.as_text())
        .map(|content| content.text.clone())
        .collect::<Vec<_>>()
        .join("\n")
}

async fn ok(client: &Client, tool: &'static str, arguments: Value) -> String {
    let result = call(client, tool, arguments).await;
    let answer = text(&result);
    assert_eq!(result.is_error, Some(false), "{tool}: {answer}");
    answer
}

fn pending_in(answer: &str) -> String {
    let start = answer.find("/confirm/").unwrap() + "/confirm/".len();
    answer[start..start + 36].to_string()
}

#[tokio::test]
async fn register_passkey_with_code() {
    let Some(server) = server().await else { return };
    let passkey = owner();

    let code = register(&server, &passkey).await;

    assert_eq!(count(&server, "SELECT count(*) FROM passkeys").await, 1);
    assert_eq!(
        count(
            &server,
            "SELECT count(*) FROM passkey_codes WHERE used_at IS NOT NULL"
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &server,
            &format!(
                "SELECT count(*) FROM passkey_codes WHERE hash = sha256(convert_to('{code}', 'UTF8'))"
            )
        )
        .await,
        1
    );
}

#[tokio::test]
async fn used_code_is_refused() {
    let Some(server) = server().await else { return };
    let code = register(&server, &owner()).await;
    let (expired, _) = admin::passkey_code(server.db.connection(), &server.clock(), &origin())
        .await
        .unwrap();
    server.advance(15 * 60);

    for code in [code.as_str(), expired.expose(), "unknown"] {
        let page = server
            .get(&format!("/passkey/register?code={code}"), None)
            .await;
        let start = post(
            server.address,
            "/passkey/register/start",
            None,
            Some(&json!({"code": code})),
        )
        .await;

        assert_eq!(page.status, 403);
        assert!(
            page.body.contains("dedodurod passkey code"),
            "{}",
            page.body
        );
        assert_eq!(start.status, 403, "{}", start.body);
    }
    assert_eq!(count(&server, "SELECT count(*) FROM passkeys").await, 1);
}

#[tokio::test]
async fn delete_waits_for_confirmation() {
    let Some(server) = server().await else { return };
    let passkey = owner();
    register(&server, &passkey).await;
    let token = server.token("laptop").await;
    let id = add_note(&server, token.expose(), "evidence").await;
    let browser = Browser::new(&server, None, ElicitationAction::Cancel);
    let client = connect(&server, token.expose(), browser.clone()).await;

    let answer = ok(&client, "delete", json!({"id": id})).await;

    let pending = pending_in(&answer);
    assert!(
        answer.starts_with(&format!(
            "pending: confirm at {PUBLIC_URL}/confirm/{pending} (expires 10:10 UTC)"
        )),
        "{answer}"
    );
    let summary = format!("deletes note \"evidence\" ({id})");
    assert!(answer.contains(&summary), "{answer}");
    assert_eq!(
        browser.seen(),
        vec![(
            summary,
            format!("{PUBLIC_URL}/confirm/{pending}"),
            pending.clone()
        )]
    );
    assert!(exists(&server, &id).await);
    assert_eq!(
        count(&server, "SELECT count(*) FROM pending_actions").await,
        1
    );
    assert_eq!(
        state(&server, token.expose(), &pending).await["state"],
        "waiting"
    );

    let done = confirm(server.address, &passkey, &pending).await;

    assert_eq!(done.status, 200, "{}", done.body);
    assert!(
        json(&done)["message"]
            .as_str()
            .unwrap()
            .starts_with(&format!("deleted note \"evidence\" ({id})"))
    );
    assert!(!exists(&server, &id).await);
    let after = state(&server, token.expose(), &pending).await;
    assert_eq!(after["state"], "done");
    assert_eq!(
        after["outcome"],
        format!("deleted note \"evidence\" ({id})")
    );
}

#[tokio::test]
async fn elicitation_accept_after_confirmation_reports_done() {
    let Some(server) = server().await else { return };
    let passkey = owner();
    register(&server, &passkey).await;
    let token = server.token("laptop").await;
    let id = add_note(&server, token.expose(), "evidence").await;
    let browser = Browser::new(&server, Some(passkey), ElicitationAction::Accept);
    let client = connect(&server, token.expose(), browser).await;

    let answer = ok(&client, "delete", json!({"id": id})).await;

    assert_eq!(answer, format!("done: deleted note \"evidence\" ({id})"));
    assert!(!exists(&server, &id).await);
    assert_eq!(
        count(&server, "SELECT count(*) FROM pending_actions").await,
        1
    );
}

#[tokio::test]
async fn legacy_client_waits_on_url_elicitation() {
    let Some(server) = server().await else { return };
    let passkey = owner();
    register(&server, &passkey).await;
    let token = server.token("laptop").await;
    let id = add_note(&server, token.expose(), "evidence").await;
    let mut browser = Browser::new(&server, Some(passkey), ElicitationAction::Accept);
    browser.legacy = true;
    let client = connect(&server, token.expose(), browser.clone()).await;

    let answer = ok(&client, "delete", json!({"id": id})).await;

    assert_eq!(answer, format!("done: deleted note \"evidence\" ({id})"));
    assert_eq!(browser.seen().len(), 1);
    assert!(!exists(&server, &id).await);
}

#[tokio::test]
async fn legacy_client_waits_for_the_owner_after_accepting() {
    let Some(server) = server().await else { return };
    let passkey = owner();
    register(&server, &passkey).await;
    let token = server.token("laptop").await;
    let id = add_note(&server, token.expose(), "evidence").await;
    let mut browser = Browser::new(&server, Some(passkey), ElicitationAction::Accept);
    browser.legacy = true;
    browser.after_accept = AfterAccept::Confirm;
    let client = connect(&server, token.expose(), browser).await;

    let answer = ok(&client, "delete", json!({"id": id})).await;

    assert_eq!(answer, format!("done: deleted note \"evidence\" ({id})"));
    assert!(!exists(&server, &id).await);
}

#[tokio::test]
async fn legacy_client_stops_waiting_after_two_minutes() {
    let Some(server) = server().await else { return };
    let token = server.token("laptop").await;
    let id = add_note(&server, token.expose(), "evidence").await;
    let mut browser = Browser::new(&server, None, ElicitationAction::Accept);
    browser.legacy = true;
    browser.after_accept = AfterAccept::Advance(server.advancer());
    let client = connect(&server, token.expose(), browser).await;

    let answer = ok(&client, "delete", json!({"id": id})).await;

    assert!(answer.starts_with("pending: confirm at "), "{answer}");
    assert!(exists(&server, &id).await);
}

#[tokio::test]
async fn declined_elicitation_can_never_be_approved() {
    let Some(server) = server().await else { return };
    let passkey = owner();
    register(&server, &passkey).await;
    let token = server.token("laptop").await;
    let id = add_note(&server, token.expose(), "evidence").await;
    let client = connect(
        &server,
        token.expose(),
        Browser::new(&server, None, ElicitationAction::Decline),
    )
    .await;

    let answer = ok(&client, "delete", json!({"id": id})).await;
    let pending = state(&server, token.expose(), &only_pending(&server).await).await;
    let started = start(server.address, pending["id"].as_str().unwrap()).await;
    let container = admin::confirm(
        server.db.connection(),
        &server.clock(),
        pending["id"].as_str().unwrap().parse().unwrap(),
    )
    .await
    .unwrap_err();

    assert!(answer.starts_with("declined: nothing ran"), "{answer}");
    assert_eq!(pending["state"], "declined");
    assert_eq!(started.status, 409, "{}", started.body);
    assert!(matches!(container, CoreError::PendingDecided(_)));
    assert!(exists(&server, &id).await);
}

async fn only_pending(server: &TestServer) -> String {
    let row = server
        .db
        .connection()
        .query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            "SELECT id::text FROM pending_actions",
        ))
        .await
        .unwrap()
        .unwrap();
    row.try_get_by_index::<String>(0).unwrap()
}

#[tokio::test]
async fn retry_with_another_tokens_state_is_refused() {
    let Some(server) = server().await else { return };
    let laptop = server.token("laptop").await;
    let phone = server.token("phone").await;
    let id = add_note(&server, laptop.expose(), "evidence").await;
    let requested = api_delete(&server, laptop.expose(), &id).await;
    let client = connect(
        &server,
        phone.expose(),
        Browser::new(&server, None, ElicitationAction::Accept),
    )
    .await;
    let mut params = CallToolRequestParams::new("delete")
        .with_arguments(json!({"id": id}).as_object().unwrap().clone());
    params.request_state = Some(pending_of(&requested));
    params.input_responses = Some(
        [("confirm".to_string(), json!({"action": "accept"}))]
            .into_iter()
            .collect(),
    );

    let response = client.call_tool_once(params).await.unwrap();

    let CallToolResponse::Complete(result) = response else {
        panic!("a retry gets a final answer");
    };
    assert_eq!(result.is_error, Some(true));
    assert!(
        text(&result).starts_with("invalid argument"),
        "{}",
        text(&result)
    );
    assert_eq!(
        count(&server, "SELECT count(*) FROM pending_actions").await,
        1
    );
    assert!(exists(&server, &id).await);
}

#[tokio::test]
async fn api_delete_with_token_only_stays_pending() {
    let Some(server) = server().await else { return };
    register(&server, &owner()).await;
    let token = server.token("laptop").await;
    let id = add_note(&server, token.expose(), "evidence").await;

    let requested = api_delete(&server, token.expose(), &id).await;
    let pending = pending_of(&requested);
    let forged = finish(
        server.address,
        &pending,
        &serde_json::from_value(json!({
            "id": "AAAA",
            "rawId": "AAAA",
            "response": {"authenticatorData": "AAAA", "clientDataJSON": "AAAA", "signature": "AAAA"},
            "type": "public-key"
        }))
        .unwrap(),
    )
    .await;
    let anonymous = post(
        server.address,
        "/api/v1/delete",
        None,
        Some(&json!({"id": id})),
    )
    .await;

    assert_eq!(requested["url"], format!("{PUBLIC_URL}/confirm/{pending}"));
    assert_eq!(
        requested["summary"],
        format!("deletes note \"evidence\" ({id})")
    );
    assert_eq!(
        requested["expires_at"],
        (server.now() + time::Duration::minutes(10))
            .format(&Rfc3339)
            .unwrap()
    );
    assert_eq!(forged.status, 400, "{}", forged.body);
    assert_eq!(anonymous.status, 401);
    assert_eq!(
        state(&server, token.expose(), &pending).await["state"],
        "waiting"
    );
    assert!(exists(&server, &id).await);
}

#[tokio::test]
async fn expired_pending_action_never_runs() {
    let Some(server) = server().await else { return };
    let passkey = owner();
    register(&server, &passkey).await;
    let token = server.token("laptop").await;
    let id = add_note(&server, token.expose(), "evidence").await;
    let pending = pending_of(&api_delete(&server, token.expose(), &id).await);
    let credential = sign(&passkey, &start(server.address, &pending).await);

    server.advance(11 * 60);
    let late = finish(server.address, &pending, &credential).await;
    let container = admin::confirm(
        server.db.connection(),
        &server.clock(),
        pending.parse::<PendingId>().unwrap(),
    )
    .await
    .unwrap_err();

    assert_eq!(late.status, 410, "{}", late.body);
    assert!(matches!(container, CoreError::PendingExpired(_)));
    assert_eq!(
        state(&server, token.expose(), &pending).await["state"],
        "expired"
    );
    assert!(exists(&server, &id).await);
}

#[tokio::test]
async fn confirmation_is_bound_to_one_action() {
    let Some(server) = server().await else { return };
    let passkey = owner();
    register(&server, &passkey).await;
    let token = server.token("laptop").await;
    let first = add_note(&server, token.expose(), "first").await;
    let second = add_note(&server, token.expose(), "second").await;
    let for_first = pending_of(&api_delete(&server, token.expose(), &first).await);
    let for_second = pending_of(&api_delete(&server, token.expose(), &second).await);
    let credential = sign(&passkey, &start(server.address, &for_first).await);
    let started_second = start(server.address, &for_second).await;
    assert_eq!(started_second.status, 200);

    let crossed = finish(server.address, &for_second, &credential).await;
    let both_exist = exists(&server, &first).await && exists(&server, &second).await;
    let own = finish(server.address, &for_first, &credential).await;

    assert_eq!(crossed.status, 403, "{}", crossed.body);
    assert!(both_exist);
    assert_eq!(own.status, 200, "{}", own.body);
    assert!(!exists(&server, &first).await);
    assert!(exists(&server, &second).await);
    assert_eq!(
        state(&server, token.expose(), &for_second).await["state"],
        "waiting"
    );
}

#[tokio::test]
async fn changed_target_runs_nothing_and_says_so() {
    let Some(server) = server().await else { return };
    let passkey = owner();
    register(&server, &passkey).await;
    let token = server.token("laptop").await;
    let id = add_note(&server, token.expose(), "evidence").await;
    let client = connect(
        &server,
        token.expose(),
        Browser::new(&server, None, ElicitationAction::Cancel),
    )
    .await;
    let pending = pending_in(&ok(&client, "delete", json!({"id": id})).await);
    ok(
        &client,
        "add",
        json!({"kind": "comment", "body": "late", "links": [{"kind": "comments_on", "to": id}]}),
    )
    .await;
    let mut params = CallToolRequestParams::new("delete")
        .with_arguments(json!({"id": id}).as_object().unwrap().clone());
    params.request_state = Some(pending.clone());

    let confirmed = confirm(server.address, &passkey, &pending).await;
    let page = server.get(&format!("/confirm/{pending}"), None).await;
    let status = state(&server, token.expose(), &pending).await;
    let response = client.call_tool_once(params).await.unwrap();

    let changed = format!(
        "the target of pending action {pending} changed after the request, so nothing ran; request it again"
    );
    assert_eq!(confirmed.status, 409, "{}", confirmed.body);
    assert_eq!(json(&confirmed)["error"], changed);
    assert_eq!(page.status, 200);
    assert!(page.body.contains(&changed), "{}", page.body);
    assert_eq!(status["state"], "changed");
    let CallToolResponse::Complete(result) = response else {
        panic!("a retry gets a final answer");
    };
    assert_eq!(
        text(&result),
        format!(
            "changed: nothing ran; the target changed after the request: deletes note \"evidence\" ({id}). Request it again"
        )
    );
    assert!(exists(&server, &id).await);
}

#[tokio::test]
async fn decline_button_declines_the_action() {
    let Some(server) = server().await else { return };
    register(&server, &owner()).await;
    let token = server.token("laptop").await;
    let id = add_note(&server, token.expose(), "evidence").await;
    let pending = pending_of(&api_delete(&server, token.expose(), &id).await);
    let page = server.get(&format!("/confirm/{pending}"), None).await;

    let declined = post(
        server.address,
        &format!("/confirm/{pending}/decline"),
        None,
        None,
    )
    .await;
    let again = post(
        server.address,
        &format!("/confirm/{pending}/decline"),
        None,
        None,
    )
    .await;
    let approved = admin::confirm(
        server.db.connection(),
        &server.clock(),
        pending.parse().unwrap(),
    )
    .await
    .unwrap_err();
    let after = server.get(&format!("/confirm/{pending}"), None).await;

    assert!(
        page.body.contains(&format!(
            "data-ceremony=\"decline\" data-start=\"{pending}/decline\""
        )),
        "{}",
        page.body
    );
    assert_eq!(declined.status, 200, "{}", declined.body);
    assert_eq!(
        json(&declined)["message"],
        format!("declined: nothing ran; deletes note \"evidence\" ({id})")
    );
    assert_eq!(again.status, 409, "{}", again.body);
    assert!(matches!(approved, CoreError::PendingDecided(_)));
    assert!(
        after
            .body
            .contains("the owner declined this action; nothing ran"),
        "{}",
        after.body
    );
    assert_eq!(
        state(&server, token.expose(), &pending).await["state"],
        "declined"
    );
    assert!(exists(&server, &id).await);
}

#[tokio::test]
async fn cross_site_posts_are_refused() {
    let Some(server) = server().await else { return };
    let passkey = owner();
    register(&server, &passkey).await;
    let (code, _) = admin::passkey_code(server.db.connection(), &server.clock(), &origin())
        .await
        .unwrap();
    let token = server.token("laptop").await;
    let id = add_note(&server, token.expose(), "evidence").await;
    let pending = pending_of(&api_delete(&server, token.expose(), &id).await);
    let evil = [("Origin", "https://evil.example".to_string())];
    let fetched = [("Sec-Fetch-Site", "cross-site".to_string())];
    let same = [
        ("Origin", PUBLIC_URL.to_string()),
        ("Sec-Fetch-Site", "same-origin".to_string()),
    ];
    let start_path = format!("/confirm/{pending}/start");

    let refused = [
        post_with(
            server.address,
            &format!("/confirm/{pending}/decline"),
            &evil,
            None,
        )
        .await,
        post_with(server.address, &start_path, &evil, Some(&json!({}))).await,
        post_with(server.address, &start_path, &fetched, Some(&json!({}))).await,
        post_with(
            server.address,
            "/passkey/register/start",
            &evil,
            Some(&json!({"code": code.expose()})),
        )
        .await,
    ];
    let waiting = state(&server, token.expose(), &pending).await;
    let started = post_with(server.address, &start_path, &same, Some(&json!({}))).await;
    let credential = sign(&passkey, &started);
    let done = post_with(
        server.address,
        &format!("/confirm/{pending}/finish"),
        &same,
        Some(&serde_json::to_value(&credential).unwrap()),
    )
    .await;

    for answer in &refused {
        assert_eq!(answer.status, 403, "{}", answer.body);
        assert_eq!(json(answer)["error"], "cross-site requests are refused");
    }
    assert_eq!(waiting["state"], "waiting");
    assert_eq!(done.status, 200, "{}", done.body);
    assert!(!exists(&server, &id).await);
}

#[tokio::test]
async fn revoke_spares_a_token_reissued_under_the_same_label() {
    let Some(server) = server().await else { return };
    let laptop = server.token("laptop").await;
    server.token("phone").await;
    let requested = post(
        server.address,
        "/api/v1/tokens/phone/revoke",
        Some(laptop.expose()),
        None,
    )
    .await;
    let pending = pending_of(&json(&requested));
    server.revoke("phone").await;
    let reissued = server.token("phone").await;

    let approved = admin::confirm(
        server.db.connection(),
        &server.clock(),
        pending.parse().unwrap(),
    )
    .await
    .unwrap_err();
    let still_open = server
        .get(
            "/api/v1/tokens",
            Some(&format!("Bearer {}", reissued.expose())),
        )
        .await;

    assert!(matches!(approved, CoreError::PendingChanged(_)));
    assert_eq!(still_open.status, 200);
    assert_eq!(
        state(&server, laptop.expose(), &pending).await["state"],
        "changed"
    );
}

#[tokio::test]
async fn container_confirm_runs_action() {
    let Some(server) = server().await else { return };
    let token = server.token("laptop").await;
    let id = add_note(&server, token.expose(), "evidence").await;
    let pending = pending_of(&api_delete(&server, token.expose(), &id).await);

    let outcome = admin::confirm(
        server.db.connection(),
        &server.clock(),
        pending.parse().unwrap(),
    )
    .await
    .unwrap();

    assert_eq!(outcome.summary, format!("deleted note \"evidence\" ({id})"));
    assert!(!exists(&server, &id).await);
    assert_eq!(
        state(&server, token.expose(), &pending).await["state"],
        "done"
    );
}

#[tokio::test]
async fn unfreeze_needs_confirmation() {
    let Some(server) = server().await else { return };
    let token = server.token("laptop").await;
    let id = add_note(&server, token.expose(), "evidence").await;
    let mut browser = Browser::new(&server, None, ElicitationAction::Accept);
    browser.url_elicitation = false;
    let client = connect(&server, token.expose(), browser.clone()).await;
    ok(&client, "set", json!({"id": id, "frozen": true})).await;

    let mixed = call(
        &client,
        "set",
        json!({"id": id, "frozen": false, "pinned": true}),
    )
    .await;
    let answer = ok(&client, "set", json!({"id": id, "frozen": false})).await;
    let pending = pending_in(&answer);
    let frozen_while_waiting = count(
        &server,
        &format!("SELECT count(*) FROM records WHERE id = '{id}' AND frozen"),
    )
    .await;
    admin::confirm(
        server.db.connection(),
        &server.clock(),
        pending.parse().unwrap(),
    )
    .await
    .unwrap();

    assert_eq!(mixed.is_error, Some(true));
    assert!(text(&mixed).contains("frozen: false"), "{}", text(&mixed));
    assert_eq!(
        answer,
        format!(
            "pending: confirm at {PUBLIC_URL}/confirm/{pending} (expires 10:10 UTC)\nnot run yet: unfreezes note \"evidence\" ({id})"
        )
    );
    assert!(browser.seen().is_empty());
    assert_eq!(frozen_while_waiting, 1);
    assert_eq!(
        count(
            &server,
            &format!(
                "SELECT count(*) FROM records WHERE id = '{id}' AND NOT frozen AND NOT pinned"
            ),
        )
        .await,
        1
    );
}

#[tokio::test]
async fn revoke_token_needs_confirmation() {
    let Some(server) = server().await else { return };
    let laptop = server.token("laptop").await;
    let phone = server.token("phone").await;
    server.token("tablet").await;
    server.revoke("tablet").await;

    let requested = post(
        server.address,
        "/api/v1/tokens/phone/revoke",
        Some(laptop.expose()),
        None,
    )
    .await;
    let revoked_already = post(
        server.address,
        "/api/v1/tokens/tablet/revoke",
        Some(laptop.expose()),
        None,
    )
    .await;
    let still_open = server
        .get(
            "/api/v1/tokens",
            Some(&format!("Bearer {}", phone.expose())),
        )
        .await;
    admin::confirm(
        server.db.connection(),
        &server.clock(),
        pending_of(&json(&requested)).parse().unwrap(),
    )
    .await
    .unwrap();
    let closed = server
        .get(
            "/api/v1/tokens",
            Some(&format!("Bearer {}", phone.expose())),
        )
        .await;

    assert_eq!(requested.status, 202, "{}", requested.body);
    assert_eq!(
        json(&requested)["summary"],
        "revokes the token labelled \"phone\""
    );
    assert_eq!(revoked_already.status, 400, "{}", revoked_already.body);
    assert_eq!(still_open.status, 200);
    assert_eq!(closed.status, 401);
}

#[tokio::test]
async fn confirm_page_escapes_the_summary() {
    let Some(server) = server().await else { return };
    register(&server, &owner()).await;
    let token = server.token("laptop").await;
    let id = add_note(&server, token.expose(), "<script>alert(1)</script>").await;
    let pending = pending_of(&api_delete(&server, token.expose(), &id).await);

    let page = server.get(&format!("/confirm/{pending}"), None).await;

    assert_eq!(page.status, 200);
    assert!(
        page.body
            .contains("&#34;&#60;script&#62;alert(1)&#60;/script&#62;&#34;"),
        "{}",
        page.body
    );
    assert!(!page.body.contains("<script>alert(1)"), "{}", page.body);
    assert!(
        page.headers
            .contains("content-security-policy: default-src 'none'")
    );
    assert!(page.body.contains("10:10 UTC"), "{}", page.body);
}

#[tokio::test]
async fn confirm_page_names_the_container_command_without_https() {
    let Some(server) = server_at("http://dedoduro.lan:8080").await else {
        return;
    };
    let token = server.token("laptop").await;
    let id = add_note(&server, token.expose(), "evidence").await;
    let pending = pending_of(&api_delete(&server, token.expose(), &id).await);

    let page = server.get(&format!("/confirm/{pending}"), None).await;
    let started = start(server.address, &pending).await;

    assert_eq!(page.status, 200);
    assert!(page.body.contains("HTTPS"), "{}", page.body);
    assert!(
        page.body.contains(&format!("dedodurod confirm {pending}")),
        "{}",
        page.body
    );
    assert_eq!(started.status, 409, "{}", started.body);
    assert!(exists(&server, &id).await);
}
