use dedoduro_core::ids::RecordId;
use dedodurod_test_support::{Answer, TestServer, server};
use rmcp::model::{CallToolRequestParams, ProtocolVersion};
use rmcp::service::{ClientLifecycleMode, ClientServiceExt, RunningService};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::{ClientHandler, RoleClient};
use serde_json::{Value, json};
use time::format_description::well_known::Rfc3339;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[derive(Clone, Default)]
struct Quiet;

impl ClientHandler for Quiet {}

async fn raw_post(
    server: &TestServer,
    path: &str,
    authorization: Option<&str>,
    body: &str,
) -> Answer {
    let mut request = format!(
        "POST {path} HTTP/1.1\r\nHost: dedoduro\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        body.len()
    );
    if let Some(value) = authorization {
        request.push_str(&format!("Authorization: {value}\r\n"));
    }
    request.push_str("\r\n");
    request.push_str(body);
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

struct Api<'a> {
    server: &'a TestServer,
    bearer: String,
}

async fn api(server: &TestServer) -> Api<'_> {
    let token = server.token("laptop").await;
    Api {
        server,
        bearer: format!("Bearer {}", token.expose()),
    }
}

impl Api<'_> {
    async fn post(&self, path: &str, body: Value) -> Answer {
        raw_post(self.server, path, Some(&self.bearer), &body.to_string()).await
    }

    async fn post_raw(&self, path: &str, body: &str) -> Answer {
        raw_post(self.server, path, Some(&self.bearer), body).await
    }

    async fn get(&self, path: &str) -> Answer {
        self.server.get(path, Some(&self.bearer)).await
    }

    async fn ok(&self, path: &str, body: Value) -> Value {
        let answer = self.post(path, body).await;
        assert_eq!(answer.status, 200, "{path}: {}", answer.body);
        json(&answer)
    }

    async fn refused(&self, path: &str, body: Value, status: u16) -> Value {
        let answer = self.post(path, body).await;
        assert_eq!(answer.status, status, "{path}: {}", answer.body);
        json(&answer)
    }

    async fn project(&self, title: &str, folder: &str) -> String {
        let added = self
            .ok(
                "/api/v1/add",
                json!({
                    "kind": "project",
                    "title": title,
                    "data": {"status_line": format!("{title} in progress")},
                    "refs": [{"kind": "path", "value": folder}]
                }),
            )
            .await;
        added["id"].as_str().unwrap().to_string()
    }

    async fn start(&self, session: &str, cwd: &str, level: &str) -> Value {
        self.ok(
            "/api/v1/session/start",
            json!({"session": session, "cwd": cwd, "source": "startup", "level": level}),
        )
        .await
    }
}

fn json(answer: &Answer) -> Value {
    serde_json::from_str(&answer.body).unwrap_or_else(|_| panic!("not JSON: {}", answer.body))
}

fn error_code(body: &Value) -> &str {
    body["error"].as_str().unwrap()
}

async fn mcp(server: &TestServer) -> RunningService<RoleClient, Quiet> {
    let token = server.token("agent").await;
    let config =
        StreamableHttpClientTransportConfig::with_uri(format!("http://{}/mcp", server.address))
            .auth_header(token.expose());
    let transport: StreamableHttpClientTransport<reqwest::Client> =
        StreamableHttpClientTransport::from_config(config);
    Quiet
        .serve_with_lifecycle(
            transport,
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        )
        .await
        .unwrap()
}

async fn mcp_call(
    client: &RunningService<RoleClient, Quiet>,
    tool: &'static str,
    arguments: Value,
) -> String {
    let Value::Object(arguments) = arguments else {
        panic!("arguments must be an object");
    };
    let result = client
        .call_tool(CallToolRequestParams::new(tool).with_arguments(arguments))
        .await
        .unwrap();
    assert_eq!(result.is_error, Some(false), "{tool}");
    result
        .content
        .iter()
        .filter_map(|content| content.as_text())
        .map(|content| content.text.clone())
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn api_and_mcp_return_the_same_record() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;
    let client = mcp(&server).await;
    let added = api
        .ok(
            "/api/v1/add",
            json!({"kind": "note", "project": "none", "body": "shared body", "tags": ["topic:api"]}),
        )
        .await;
    let id = added["id"].as_str().unwrap();

    let over_api = api.ok("/api/v1/get", json!({"id": id})).await;
    let over_mcp: Value =
        serde_json::from_str(&mcp_call(&client, "get", json!({"id": id})).await).unwrap();

    assert_eq!(over_api, over_mcp);
    assert_eq!(over_api["version"]["body"], "shared body");
    assert_eq!(over_api["version"]["id"], added["version"]);
}

#[tokio::test]
async fn stale_edit_is_409_with_current() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;
    let added = api
        .ok(
            "/api/v1/add",
            json!({"kind": "note", "project": "none", "body": "first"}),
        )
        .await;
    let id = added["id"].as_str().unwrap();
    let edited = api
        .ok(
            "/api/v1/edit",
            json!({"id": id, "base_version": added["version"], "body": "second"}),
        )
        .await;

    let stale = api
        .refused(
            "/api/v1/edit",
            json!({"id": id, "base_version": added["version"], "body": "third"}),
            409,
        )
        .await;

    assert_eq!(error_code(&stale), "stale_version");
    assert_eq!(stale["detail"]["current"], edited["version"]);
    let current = edited["version"].as_str().unwrap();
    assert!(stale["message"].as_str().unwrap().contains(current));
}

#[tokio::test]
async fn every_operation_answers_over_json() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;
    let first = api
        .ok(
            "/api/v1/add",
            json!({"kind": "note", "project": "none", "path": "inbox/", "name": "a", "body": "alpha needle"}),
        )
        .await;
    let second = api
        .ok(
            "/api/v1/add",
            json!({"kind": "note", "project": "none", "path": "inbox/", "name": "b", "body": "beta"}),
        )
        .await;
    let (first_id, second_id) = (
        first["id"].as_str().unwrap(),
        second["id"].as_str().unwrap(),
    );

    let linked = api
        .ok(
            "/api/v1/link",
            json!({"from": first_id, "to": second_id, "kind": "relates_to"}),
        )
        .await;
    let set = api
        .ok(
            "/api/v1/set",
            json!({"id": first_id, "pinned": true, "add_tags": ["topic:x"]}),
        )
        .await;
    let listed = api
        .ok("/api/v1/list", json!({"project": "none", "path": "inbox/"}))
        .await;
    let found = api
        .ok(
            "/api/v1/search",
            json!({"query": "needle", "project": "none"}),
        )
        .await;
    let history = api.ok("/api/v1/history", json!({"id": first_id})).await;
    let moved = api
        .ok(
            "/api/v1/move",
            json!({"project": "none", "from": "inbox/", "to": "archive/"}),
        )
        .await;
    let kinds = api.ok("/api/v1/kinds", json!({})).await;
    let kind = api.ok("/api/v1/kinds", json!({"name": "note"})).await;
    let defined = api
        .ok(
            "/api/v1/define",
            json!({"what": "kind", "name": "recipe", "summary": "A recipe", "schema": {"type": "object"}}),
        )
        .await;

    assert_eq!(linked["linked"], true);
    assert_eq!(set["updated"], first_id);
    assert_eq!(listed["items"].as_array().unwrap().len(), 2);
    assert_eq!(found[0]["id"], first_id);
    assert_eq!(history[0]["entry"], "version");
    assert_eq!(moved["moved"], 2);
    assert!(
        kinds
            .as_array()
            .unwrap()
            .iter()
            .any(|k| k["name"] == "note")
    );
    assert_eq!(kind["name"], "note");
    assert_eq!(defined["kinds_changed"], true);
}

#[tokio::test]
async fn error_envelope_for_missing_record_is_404() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;
    let missing = RecordId::new().to_string();

    let body = api
        .refused("/api/v1/get", json!({"id": missing}), 404)
        .await;

    assert_eq!(error_code(&body), "not_found");
    assert!(body["message"].as_str().unwrap().contains(&missing));
    assert!(body["detail"].is_object());
}

#[tokio::test]
async fn error_envelope_for_ambiguous_project_is_409() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;
    let alpha = api.project("alpha", "~/Workspace/shared").await;
    let beta = api.project("beta", "~/Workspace/shared").await;

    let body = api
        .refused(
            "/api/v1/add",
            json!({"kind": "note", "body": "where?", "cwd": "~/Workspace/shared", "session": "s-1"}),
            409,
        )
        .await;

    assert_eq!(error_code(&body), "ambiguous_project");
    let candidates = body["detail"]["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 2);
    let text = body["detail"]["candidates"].to_string();
    assert!(text.contains(&alpha) && text.contains(&beta), "{text}");
}

#[tokio::test]
async fn error_envelope_for_invalid_data_is_422() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;

    let body = api
        .refused(
            "/api/v1/add",
            json!({"kind": "task", "project": "none", "title": "ship", "data": {"priority": "urgent"}}),
            422,
        )
        .await;

    assert_eq!(error_code(&body), "invalid_data");
    assert_eq!(body["detail"]["kind"], "task");
    let fields = body["detail"]["fields"].as_str().unwrap();
    for name in ["due_at", "priority", "who"] {
        assert!(fields.contains(name), "{fields}");
    }
}

#[tokio::test]
async fn invalid_data_detail_redacts_secrets() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;
    let secret = concat!("ghp_", "abcdefghijklmnopqrstuvwxyz0123456789");

    let body = api
        .refused(
            "/api/v1/add",
            json!({"kind": "task", "project": "none", "title": "ship", "data": {"priority": secret}}),
            422,
        )
        .await;

    assert!(!body.to_string().contains(secret), "{body}");
}

#[tokio::test]
async fn error_envelope_for_frozen_record_is_423() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;
    let added = api
        .ok(
            "/api/v1/add",
            json!({"kind": "note", "project": "none", "body": "evidence"}),
        )
        .await;
    let id = added["id"].as_str().unwrap();
    api.ok("/api/v1/set", json!({"id": id, "frozen": true}))
        .await;

    let body = api
        .refused(
            "/api/v1/edit",
            json!({"id": id, "base_version": added["version"], "body": "changed"}),
            423,
        )
        .await;

    assert_eq!(error_code(&body), "frozen");
}

#[tokio::test]
async fn error_envelope_for_duplicate_error_is_409() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;
    let error =
        json!({"kind": "error", "project": "none", "data": {"message": "linker 'cc' not found"}});
    let first = api.ok("/api/v1/add", error.clone()).await;

    let body = api.refused("/api/v1/add", error, 409).await;

    assert_eq!(error_code(&body), "duplicate_error");
    assert_eq!(body["detail"]["matches"][0]["id"], first["id"]);
}

#[tokio::test]
async fn unfreeze_over_set_asks_for_confirmation() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;
    let added = api
        .ok(
            "/api/v1/add",
            json!({"kind": "note", "project": "none", "body": "evidence"}),
        )
        .await;
    let id = added["id"].as_str().unwrap();
    api.ok("/api/v1/set", json!({"id": id, "frozen": true}))
        .await;

    let answer = api
        .post("/api/v1/set", json!({"id": id, "frozen": false}))
        .await;

    assert_eq!(answer.status, 202, "{}", answer.body);
    let pending = json(&answer);
    assert!(pending["url"].as_str().unwrap().contains("/confirm/"));
}

#[tokio::test]
async fn malformed_body_is_400_invalid_argument() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;

    for body in ["{not json", "{}", r#"{"id": 5}"#] {
        let answer = api.post_raw("/api/v1/get", body).await;
        assert_eq!(answer.status, 400, "{body}: {}", answer.body);
        let parsed = json(&answer);
        assert_eq!(error_code(&parsed), "invalid_argument", "{body}");
        assert!(parsed["message"].is_string());
    }
}

#[tokio::test]
async fn invalid_argument_is_400() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;

    let body = api
        .refused("/api/v1/get", json!({"id": "not-an-id"}), 400)
        .await;

    assert_eq!(error_code(&body), "invalid_argument");
}

#[tokio::test]
async fn adding_a_file_directly_is_unprocessable() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;

    let body = api
        .refused(
            "/api/v1/add",
            json!({"kind": "file", "project": "none", "name": "out.txt"}),
            422,
        )
        .await;

    assert_eq!(error_code(&body), "file_needs_upload");
}

#[tokio::test]
async fn request_upload_without_storage_is_503() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;

    let answer = api
        .post(
            "/api/v1/request_upload",
            json!({"project": "none", "name": "a.bin", "mime": "application/octet-stream"}),
        )
        .await;

    assert_eq!(answer.status, 503);
}

#[tokio::test]
async fn every_route_needs_a_token() {
    let Some(server) = server().await else { return };
    let id = RecordId::new();
    let posts = [
        "add",
        "edit",
        "get",
        "history",
        "list",
        "search",
        "link",
        "set",
        "move",
        "kinds",
        "define",
        "report",
        "request_upload",
        "session/start",
        "session/s-1/end",
        "notify/delivered",
    ];
    let gets = [
        "/api/v1/panel",
        "/api/v1/session/s-1/handoff",
        "/api/v1/tokens",
        "/api/v1/notify/schedule?within=60",
        "/api/v1/reminders/due",
    ];

    for route in posts {
        let body = json!({"id": id}).to_string();
        let answer = raw_post(&server, &format!("/api/v1/{route}"), None, &body).await;
        assert_eq!(answer.status, 401, "{route}");
    }
    for route in gets {
        assert_eq!(server.get(route, None).await.status, 401, "{route}");
    }
}

#[tokio::test]
async fn session_start_creates_then_reuses_record() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;
    api.project("alpha", "~/Workspace/alpha").await;

    let first = api.start("session-1", "~/Workspace/alpha", "minimal").await;
    server.advance(60);
    let again = api.start("session-1", "~/Workspace/alpha", "minimal").await;
    let cleared = api.start("session-2", "~/Workspace/alpha", "minimal").await;

    assert_eq!(first["record"], again["record"]);
    assert_ne!(first["record"], cleared["record"]);
    let record = api.ok("/api/v1/get", json!({"id": first["record"]})).await;
    assert_eq!(record["kind"], "session");
    assert_eq!(record["version"]["status"], "open");
    assert_eq!(record["version"]["data"]["cwd"], "~/Workspace/alpha");
    let started_at = record["version"]["data"]["started_at"].as_str().unwrap();
    assert_eq!(started_at, "2026-12-15T10:00:00Z");
    assert_eq!(first["project"], "alpha");
    let current = api
        .ok(
            "/api/v1/get",
            json!({"id": "current", "session": "session-1"}),
        )
        .await;
    assert_eq!(current["id"], first["record"]);
}

#[tokio::test]
async fn session_start_returns_panel_at_level() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;
    let alpha = api.project("alpha", "~/Workspace/alpha").await;

    let off = api.start("session-1", "~/Workspace/alpha", "off").await;
    let minimal = api.start("session-2", "~/Workspace/alpha", "minimal").await;
    let short = api.start("session-3", "~/Workspace/alpha", "short").await;
    let full = api.start("session-4", "~/Workspace/alpha", "full").await;

    assert_eq!(off["panel"], "");
    assert_eq!(off["project_id"], alpha);
    let minimal = minimal["panel"].as_str().unwrap();
    assert!(minimal.starts_with("alpha: no handoff | "), "{minimal}");
    assert_eq!(minimal.lines().count(), 1);
    let short = short["panel"].as_str().unwrap();
    assert!(short.starts_with("alpha: "), "{short}");
    assert!(short.contains("alpha in progress"), "{short}");
    assert!(!short.contains("items need attention"), "{short}");
    let full = full["panel"].as_str().unwrap();
    assert!(full.starts_with("# alpha\n"), "{full}");
}

#[tokio::test]
async fn session_start_defaults_to_the_minimal_panel() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;
    api.project("alpha", "~/Workspace/alpha").await;

    let started = api
        .ok(
            "/api/v1/session/start",
            json!({"session": "session-1", "cwd": "~/Workspace/alpha"}),
        )
        .await;

    assert!(started["panel"].as_str().unwrap().starts_with("alpha: "));
}

#[tokio::test]
async fn session_start_outside_projects_creates_no_record() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;
    api.project("alpha", "~/Workspace/alpha").await;

    let elsewhere = api.start("session-1", "~/Elsewhere", "minimal").await;
    let nowhere = api
        .ok("/api/v1/session/start", json!({"session": "session-2"}))
        .await;
    note_from(&api, "session-1").await;

    for started in [&elsewhere, &nowhere] {
        assert_eq!(started["record"], Value::Null);
        assert_eq!(started["project"], Value::Null);
        assert_eq!(started["project_id"], Value::Null);
        assert_eq!(started["panel"], "");
    }
    let current = api
        .refused(
            "/api/v1/get",
            json!({"id": "current", "session": "session-1"}),
            404,
        )
        .await;
    assert_eq!(error_code(&current), "not_found");
    assert_eq!(
        current["message"],
        "this session has no record: the folder is in no project"
    );
    let sessions = api
        .ok(
            "/api/v1/list",
            json!({"project": "none", "kind": "session"}),
        )
        .await;
    assert_eq!(sessions["items"], json!([]));
    assert_eq!(handoff(&api, "session-1").await["needs_handoff"], false);
}

#[tokio::test]
async fn session_start_in_ambiguous_folder_lists_candidates() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;
    api.project("alpha", "~/Workspace/shared").await;
    api.project("beta", "~/Workspace/shared").await;

    let started = api
        .start("session-1", "~/Workspace/shared", "minimal")
        .await;

    assert_eq!(started["record"], Value::Null);
    assert_eq!(started["project"], Value::Null);
    assert_eq!(started["project_id"], Value::Null);
    let panel = started["panel"].as_str().unwrap();
    assert_eq!(panel.lines().count(), 1);
    assert!(panel.contains("alpha") && panel.contains("beta"), "{panel}");
}

#[tokio::test]
async fn session_end_closes_the_record() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;
    api.project("alpha", "~/Workspace/alpha").await;
    let started = api.start("session-1", "~/Workspace/alpha", "off").await;
    server.advance(600);
    let expected = server.now().format(&Rfc3339).unwrap();

    let ended = api.ok("/api/v1/session/session-1/end", json!({})).await;

    assert_eq!(ended["record"], started["record"]);
    let record = api
        .ok("/api/v1/get", json!({"id": started["record"]}))
        .await;
    assert_eq!(record["version"]["status"], "closed");
    assert_eq!(record["version"]["data"]["ended_at"], expected);
    assert_eq!(
        record["version"]["data"]["started_at"],
        "2026-12-15T10:00:00Z"
    );
}

#[tokio::test]
async fn session_start_reopens_a_closed_session() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;
    api.project("alpha", "~/Workspace/alpha").await;
    let started = api.start("session-1", "~/Workspace/alpha", "off").await;
    api.ok("/api/v1/session/session-1/end", json!({})).await;

    let resumed = api.start("session-1", "~/Workspace/alpha", "off").await;

    assert_eq!(resumed["record"], started["record"]);
    let record = api
        .ok("/api/v1/get", json!({"id": started["record"]}))
        .await;
    assert_eq!(record["version"]["status"], "open");
    assert!(record["version"]["data"].get("ended_at").is_none());
}

#[tokio::test]
async fn session_end_for_unknown_session_is_404() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;

    let body = api
        .refused("/api/v1/session/nobody/end", json!({}), 404)
        .await;

    assert_eq!(error_code(&body), "not_found");
}

async fn handoff(api: &Api<'_>, session: &str) -> Value {
    let answer = api.get(&format!("/api/v1/session/{session}/handoff")).await;
    assert_eq!(answer.status, 200, "{}", answer.body);
    json(&answer)
}

async fn note_from(api: &Api<'_>, session: &str) {
    api.ok(
        "/api/v1/add",
        json!({"kind": "note", "project": "none", "body": "made", "session": session}),
    )
    .await;
}

#[tokio::test]
async fn handoff_needed_after_new_records() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;
    api.project("alpha", "~/Workspace/alpha").await;
    let started = api.start("session-1", "~/Workspace/alpha", "off").await;
    server.advance(10);
    assert_eq!(handoff(&api, "session-1").await["needs_handoff"], false);
    note_from(&api, "session-1").await;
    assert_eq!(handoff(&api, "session-1").await["needs_handoff"], true);

    let record = api
        .ok("/api/v1/get", json!({"id": started["record"]}))
        .await;
    server.advance(10);
    api.ok(
        "/api/v1/edit",
        json!({"id": "current", "session": "session-1", "base_version": record["version"]["id"], "body": "done so far"}),
    )
    .await;
    server.advance(10);
    note_from(&api, "session-1").await;

    assert_eq!(handoff(&api, "session-1").await["needs_handoff"], true);
}

#[tokio::test]
async fn handoff_not_needed_when_body_is_newer() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;
    api.project("alpha", "~/Workspace/alpha").await;
    let started = api.start("session-1", "~/Workspace/alpha", "off").await;
    server.advance(10);
    note_from(&api, "session-1").await;
    server.advance(10);
    let record = api
        .ok("/api/v1/get", json!({"id": started["record"]}))
        .await;
    api.ok(
        "/api/v1/edit",
        json!({"id": "current", "session": "session-1", "base_version": record["version"]["id"], "body": "schema migrated, next: tests"}),
    )
    .await;

    assert_eq!(handoff(&api, "session-1").await["needs_handoff"], false);
}

#[tokio::test]
async fn handoff_not_needed_without_records_or_session() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;
    api.project("alpha", "~/Workspace/alpha").await;
    api.start("session-1", "~/Workspace/alpha", "off").await;
    note_from(&api, "session-2").await;

    assert_eq!(handoff(&api, "session-1").await["needs_handoff"], false);
    assert_eq!(handoff(&api, "session-2").await["needs_handoff"], false);
    assert_eq!(handoff(&api, "unknown").await["needs_handoff"], false);
}

#[tokio::test]
async fn panel_answers_for_the_folder() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;
    api.project("alpha", "~/Workspace/alpha").await;

    let minimal = api
        .get("/api/v1/panel?cwd=~/Workspace/alpha&level=minimal")
        .await;
    let full = api
        .get("/api/v1/panel?cwd=~/Workspace/alpha&level=full")
        .await;

    assert_eq!(minimal.status, 200, "{}", minimal.body);
    assert!(
        json(&minimal)["panel"]
            .as_str()
            .unwrap()
            .starts_with("alpha: ")
    );
    assert!(
        json(&full)["panel"]
            .as_str()
            .unwrap()
            .starts_with("# alpha\n")
    );
}

#[tokio::test]
async fn panel_without_a_project_is_empty() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;

    let answer = api.get("/api/v1/panel?cwd=~/Elsewhere").await;

    assert_eq!(answer.status, 200, "{}", answer.body);
    assert_eq!(json(&answer)["panel"], "");
}

#[tokio::test]
async fn panel_in_an_ambiguous_folder_gives_the_reason() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;
    api.project("alpha", "~/Workspace/shared").await;
    api.project("beta", "~/Workspace/shared").await;

    let answer = api.get("/api/v1/panel?cwd=~/Workspace/shared").await;

    assert_eq!(answer.status, 200, "{}", answer.body);
    let panel = json(&answer)["panel"].as_str().unwrap().to_string();
    assert_eq!(panel.lines().count(), 1);
    assert!(panel.contains("alpha") && panel.contains("beta"), "{panel}");
}

#[tokio::test]
async fn report_returns_markdown() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;
    api.project("alpha", "~/Workspace/alpha").await;
    api.ok(
        "/api/v1/add",
        json!({"kind": "error", "data": {"message": "disk full"}, "cwd": "~/Workspace/alpha"}),
    )
    .await;
    server.advance(60);

    let answer = api
        .post(
            "/api/v1/report",
            json!({"project": "alpha", "since": "2026-12-01T00:00:00Z"}),
        )
        .await;

    assert_eq!(answer.status, 200, "{}", answer.body);
    assert!(
        answer.headers.contains("content-type: text/markdown"),
        "{}",
        answer.headers
    );
    assert!(
        answer.body.starts_with("# Report: alpha"),
        "{}",
        answer.body
    );
    assert!(answer.body.contains("disk full"), "{}", answer.body);
}

#[tokio::test]
async fn report_without_since_is_400() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;
    api.project("alpha", "~/Workspace/alpha").await;

    let body = api
        .refused("/api/v1/report", json!({"project": "alpha"}), 400)
        .await;

    assert_eq!(error_code(&body), "invalid_argument");
}

#[tokio::test]
async fn revoked_token_is_refused_by_the_api() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;
    api.ok("/api/v1/kinds", json!({})).await;

    server.revoke("laptop").await;

    let answer = api.post("/api/v1/kinds", json!({})).await;
    assert_eq!(answer.status, 401);
}

#[tokio::test]
async fn pending_routes_answer_the_error_envelope() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;
    let missing = RecordId::new().to_string();

    let unknown = api
        .refused("/api/v1/delete", json!({"id": missing}), 404)
        .await;
    let malformed = api.post_raw("/api/v1/delete", "{nope").await;
    let pending = api
        .get(&format!("/api/v1/pending/{}", RecordId::new()))
        .await;
    let bad_path = api.get("/api/v1/pending/not-an-id").await;
    let revoke = api.post("/api/v1/tokens/nobody/revoke", json!({})).await;

    assert_eq!(error_code(&unknown), "not_found");
    assert!(unknown["message"].is_string() && unknown["detail"].is_object());
    assert_eq!(malformed.status, 400);
    assert_eq!(error_code(&json(&malformed)), "invalid_argument");
    assert_eq!(pending.status, 404);
    assert_eq!(error_code(&json(&pending)), "not_found");
    assert_eq!(bad_path.status, 400);
    assert_eq!(error_code(&json(&bad_path)), "invalid_argument");
    assert_eq!(revoke.status, 400, "{}", revoke.body);
    assert_eq!(error_code(&json(&revoke)), "invalid_argument");
    assert!(json(&revoke)["detail"].is_object());
}

#[tokio::test]
async fn wrong_method_is_405_in_the_envelope() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;

    let answer = api.get("/api/v1/add").await;

    assert_eq!(answer.status, 405, "{}", answer.body);
    let body = json(&answer);
    assert_eq!(error_code(&body), "method_not_allowed");
    assert!(body["message"].is_string() && body["detail"].is_object());
}

#[tokio::test]
async fn unknown_route_is_404_in_the_envelope() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;

    let answer = api.get("/api/v1/nothing-here").await;

    assert_eq!(answer.status, 404);
    assert_eq!(error_code(&json(&answer)), "not_found");
}

#[tokio::test]
async fn tokens_lists_labels_without_hashes() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;

    let answer = api.get("/api/v1/tokens").await;

    assert_eq!(answer.status, 200, "{}", answer.body);
    assert_eq!(json(&answer)[0]["label"], "laptop");
}

#[tokio::test]
async fn ending_a_session_does_not_count_as_a_handoff() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;
    api.project("alpha", "~/Workspace/alpha").await;
    let started = api.start("session-1", "~/Workspace/alpha", "off").await;
    server.advance(10);
    note_from(&api, "session-1").await;
    server.advance(10);
    let record = api
        .ok("/api/v1/get", json!({"id": started["record"]}))
        .await;
    api.ok(
        "/api/v1/edit",
        json!({"id": "current", "session": "session-1", "base_version": record["version"]["id"], "body": "schema migrated"}),
    )
    .await;
    server.advance(10);

    api.ok("/api/v1/session/session-1/end", json!({})).await;

    assert_eq!(handoff(&api, "session-1").await["needs_handoff"], false);
}

#[tokio::test]
async fn records_after_the_handoff_still_need_one_when_the_session_ends() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;
    api.project("alpha", "~/Workspace/alpha").await;
    let started = api.start("session-1", "~/Workspace/alpha", "off").await;
    server.advance(10);
    let record = api
        .ok("/api/v1/get", json!({"id": started["record"]}))
        .await;
    api.ok(
        "/api/v1/edit",
        json!({"id": "current", "session": "session-1", "base_version": record["version"]["id"], "body": "schema migrated"}),
    )
    .await;
    server.advance(10);
    note_from(&api, "session-1").await;
    server.advance(10);

    api.ok("/api/v1/session/session-1/end", json!({})).await;

    assert_eq!(handoff(&api, "session-1").await["needs_handoff"], true);
}

#[tokio::test]
async fn search_from_an_ambiguous_folder_covers_every_project() {
    let Some(server) = server().await else { return };
    let api = api(&server).await;
    api.project("alpha", "~/Workspace/shared").await;
    api.project("beta", "~/Workspace/shared").await;
    let gamma = api.project("gamma", "~/Workspace/gamma").await;
    let added = api
        .ok(
            "/api/v1/add",
            json!({"kind": "note", "project": gamma, "title": "linker cc missing"}),
        )
        .await;

    let hits = api
        .ok(
            "/api/v1/search",
            json!({"query": "linker", "cwd": "~/Workspace/shared", "session": "s-1"}),
        )
        .await;

    assert_eq!(hits[0]["id"], added["id"]);
    assert_eq!(hits[0]["project"], "gamma");
}
