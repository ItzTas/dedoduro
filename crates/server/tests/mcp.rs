use dedoduro_core::ids::RecordId;
use dedoduro_core::panel::{PanelLevel, render};
use dedoduro_core::store::{Store, StoreConfig};
use dedodurod_test_support::{TestServer, server};
use rmcp::model::{CallToolRequestParams, CallToolResult, ProtocolVersion};
use rmcp::service::{
    ClientInitializeError, ClientLifecycleMode, ClientServiceExt, NotificationContext,
    RunningService,
};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::{ClientHandler, RoleClient};
use sea_orm::{ConnectionTrait, DbBackend, Statement};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Notify;

const TOOLS: [&str; 13] = [
    "add",
    "define",
    "delete",
    "edit",
    "get",
    "history",
    "kinds",
    "link",
    "list",
    "move",
    "request_upload",
    "search",
    "set",
];
const HOOK_FIELDS: [&str; 4] = ["session", "agent", "cwd", "git_remote"];
const GITHUB_PAT: &str = concat!("ghp_", "abcdefghijklmnopqrstuvwxyz0123456789");

#[derive(Clone, Default)]
struct Watcher {
    tools_changed: Arc<Notify>,
}

impl ClientHandler for Watcher {
    async fn on_tool_list_changed(&self, _context: NotificationContext<RoleClient>) {
        self.tools_changed.notify_one();
    }
}

type Client = RunningService<RoleClient, Watcher>;

async fn connect(
    server: &TestServer,
    token: Option<&str>,
    watcher: Watcher,
) -> Result<Client, Box<ClientInitializeError>> {
    let mut config =
        StreamableHttpClientTransportConfig::with_uri(format!("http://{}/mcp", server.address));
    if let Some(token) = token {
        config = config.auth_header(token);
    }
    let transport: StreamableHttpClientTransport<reqwest::Client> =
        StreamableHttpClientTransport::from_config(config);
    watcher
        .serve_with_lifecycle(
            transport,
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        )
        .await
        .map_err(Box::new)
}

async fn client(server: &TestServer) -> Client {
    let token = server.token("laptop").await;
    connect(server, Some(token.expose()), Watcher::default())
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

async fn refused(client: &Client, tool: &'static str, arguments: Value) -> String {
    let result = call(client, tool, arguments).await;
    let answer = text(&result);
    assert_eq!(result.is_error, Some(true), "{tool}: {answer}");
    answer
}

fn field(answer: &str, name: &str) -> String {
    answer
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{name}: ")))
        .unwrap_or_else(|| panic!("no {name} in {answer}"))
        .to_string()
}

async fn add_project(client: &Client, title: &str, folder: &str) -> String {
    let answer = ok(
        client,
        "add",
        json!({
            "kind": "project",
            "title": title,
            "data": {"status_line": format!("{title} in progress")},
            "refs": [{"kind": "path", "value": folder}]
        }),
    )
    .await;
    field(&answer, "id")
}

async fn add_note(client: &Client, body: &str) -> (String, String) {
    let answer = ok(
        client,
        "add",
        json!({"kind": "note", "project": "none", "body": body}),
    )
    .await;
    (field(&answer, "id"), field(&answer, "version"))
}

async fn initialize_status(server: &TestServer, host: Option<&str>, token: &str) -> u16 {
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"host-check","version":"1"}}}"#;
    let request = format!(
        "POST /mcp HTTP/1.1\r\n{}Authorization: Bearer {token}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        host.map(|host| format!("Host: {host}\r\n"))
            .unwrap_or_default(),
        body.len()
    );
    let mut stream = TcpStream::connect(server.address).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut line = Vec::new();
    let mut byte = [0_u8; 1];
    while !line.ends_with(b"\r\n") {
        stream.read_exact(&mut byte).await.unwrap();
        line.push(byte[0]);
    }
    let line = String::from_utf8(line).unwrap();
    line.split(' ').nth(1).unwrap().parse().unwrap()
}

fn record(answer: &str) -> Value {
    serde_json::from_str(answer).unwrap_or_else(|_| panic!("not JSON: {answer}"))
}

#[tokio::test]
async fn lists_thirteen_tools() {
    let Some(server) = server().await else { return };
    let client = client(&server).await;

    let tools = client.list_all_tools().await.unwrap();

    let mut names: Vec<&str> = tools.iter().map(|tool| tool.name.as_ref()).collect();
    names.sort_unstable();
    assert_eq!(names, TOOLS);
    for tool in &tools {
        let properties = tool
            .input_schema
            .get("properties")
            .and_then(Value::as_object);
        for hook in HOOK_FIELDS {
            assert!(
                properties.is_none_or(|properties| !properties.contains_key(hook)),
                "{} shows {hook}, which the dedoduro plugin fills in",
                tool.name
            );
        }
    }
    let add = tools.iter().find(|tool| tool.name == "add").unwrap();
    let description = add.description.as_deref().unwrap();
    for kind in [
        "note", "log", "error", "solution", "task", "document", "session", "project", "comment",
        "folder",
    ] {
        assert!(
            description
                .lines()
                .any(|line| line.starts_with(&format!("- {kind}: "))),
            "add lacks a line for {kind}: {description}"
        );
    }
}

#[tokio::test]
async fn inline_junit_is_not_in_the_tool_schema() {
    let Some(server) = server().await else { return };
    let client = client(&server).await;

    let tools = client.list_all_tools().await.unwrap();

    let add = tools.iter().find(|tool| tool.name == "add").unwrap();
    let properties = add.input_schema["properties"].as_object().unwrap();
    assert!(properties.contains_key("junit"));
    assert!(!properties.contains_key("junit_xml"), "{properties:?}");
}

#[tokio::test]
async fn tool_list_is_under_budget() {
    let Some(server) = server().await else { return };
    let client = client(&server).await;

    let listed = client.list_tools(None).await.unwrap();

    let characters = serde_json::to_string(&listed).unwrap().chars().count();
    let tokens = characters / 4;
    println!("tools/list: {characters} characters, about {tokens} tokens");
    assert!(tokens < 2_000, "{tokens} tokens");
}

#[tokio::test]
async fn add_get_edit_round_trip() {
    let Some(server) = server().await else { return };
    let client = client(&server).await;
    let project = add_project(&client, "alpha", "~/Workspace/alpha").await;

    let added = ok(
        &client,
        "add",
        json!({
            "kind": "note",
            "title": "deploy notes",
            "body": format!("token {GITHUB_PAT} leaked"),
            "tags": ["stack:rust"],
            "session": "session-1",
            "agent": "agent-1",
            "cwd": "~/Workspace/alpha/src",
            "git_remote": "git@github.com:someone/alpha.git"
        }),
    )
    .await;
    let id = field(&added, "id");
    let first = field(&added, "version");
    assert_eq!(field(&added, "redacted"), "github-pat");

    let read = record(&ok(&client, "get", json!({"id": id})).await);
    assert_eq!(read["project"], project);
    assert_eq!(read["version"]["id"], first);
    assert_eq!(
        read["version"]["body"],
        "token [REDACTED:github-pat] leaked"
    );
    assert_eq!(read["author"]["label"], "laptop");
    assert_eq!(read["author"]["session"], "session-1");
    assert_eq!(read["author"]["agent"], "agent-1");
    assert_eq!(read["tags"], json!(["stack:rust"]));

    let edited = ok(
        &client,
        "edit",
        json!({
            "id": id,
            "base_version": first,
            "body": "rotated the token",
            "session": "session-2",
            "cwd": "~/Workspace/alpha"
        }),
    )
    .await;
    let second = field(&edited, "version");
    assert_ne!(second, first);
    assert!(!edited.contains("redacted"), "{edited}");

    let read = record(&ok(&client, "get", json!({"id": id})).await);
    assert_eq!(read["version"]["id"], second);
    assert_eq!(read["version"]["body"], "rotated the token");
    assert_eq!(read["version"]["title"], "deploy notes");
    assert_eq!(read["version"]["author"]["session"], "session-2");
    assert_eq!(read["author"]["session"], "session-1");
    let old = record(&ok(&client, "get", json!({"id": id, "version": first})).await);
    assert_eq!(old["version"]["body"], "token [REDACTED:github-pat] leaked");
    let history = ok(&client, "history", json!({"id": id})).await;
    assert!(
        history.contains(&first) && history.contains(&second),
        "{history}"
    );
}

#[tokio::test]
async fn edit_current_targets_the_session_record() {
    let Some(server) = server().await else { return };
    let client = client(&server).await;
    let missing = refused(
        &client,
        "edit",
        json!({"id": "current", "base_version": RecordId::new().to_string(), "body": "x", "session": "session-9"}),
    )
    .await;
    assert_eq!(
        missing,
        "not found: this session has no record: the folder is in no project"
    );
    let added = ok(
        &client,
        "add",
        json!({
            "kind": "session",
            "project": "none",
            "data": {"started_at": "2026-12-15T09:00:00Z"}
        }),
    )
    .await;
    let id = field(&added, "id");
    server
        .db
        .connection()
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE records SET claude_session = 'session-9' WHERE id = $1::uuid",
            [id.clone().into()],
        ))
        .await
        .unwrap();

    let current = record(
        &ok(
            &client,
            "get",
            json!({"id": "current", "session": "session-9"}),
        )
        .await,
    );
    let edited = ok(
        &client,
        "edit",
        json!({
            "id": "current",
            "base_version": current["version"]["id"],
            "body": "schema migrated, next: folder tests",
            "session": "session-9"
        }),
    )
    .await;

    assert_eq!(current["id"], id);
    assert_eq!(field(&edited, "id"), id);
    let read = record(&ok(&client, "get", json!({"id": id})).await);
    assert_eq!(
        read["version"]["body"],
        "schema migrated, next: folder tests"
    );
}

#[tokio::test]
async fn stale_edit_answers_with_current_version() {
    let Some(server) = server().await else { return };
    let client = client(&server).await;
    let (id, first) = add_note(&client, "first").await;
    let second = field(
        &ok(
            &client,
            "edit",
            json!({"id": id, "base_version": first, "body": "second"}),
        )
        .await,
        "version",
    );

    let answer = refused(
        &client,
        "edit",
        json!({"id": id, "base_version": first, "body": "third"}),
    )
    .await;

    assert!(answer.contains(&second), "{answer}");
    assert!(answer.contains("current version"), "{answer}");
    let read = record(&ok(&client, "get", json!({"id": id})).await);
    assert_eq!(read["version"]["body"], "second");
}

#[tokio::test]
async fn ambiguous_project_answer_lists_candidates() {
    let Some(server) = server().await else { return };
    let client = client(&server).await;
    let alpha = add_project(&client, "alpha", "~/Workspace/shared").await;
    let beta = add_project(&client, "beta", "~/Workspace/shared").await;

    let answer = refused(
        &client,
        "add",
        json!({"kind": "note", "body": "where does this go?", "cwd": "~/Workspace/shared", "session": "session-1"}),
    )
    .await;

    assert!(answer.contains(&format!("alpha ({alpha})")), "{answer}");
    assert!(answer.contains(&format!("beta ({beta})")), "{answer}");
}

#[tokio::test]
async fn duplicate_error_answer_shows_solution() {
    let Some(server) = server().await else { return };
    let client = client(&server).await;
    let error = field(
        &ok(
            &client,
            "add",
            json!({"kind": "error", "project": "none", "data": {"message": "linker 'cc' not found"}}),
        )
        .await,
        "id",
    );
    ok(
        &client,
        "add",
        json!({
            "kind": "solution",
            "project": "none",
            "title": "install base-devel",
            "status": "works",
            "links": [{"kind": "solves", "to": error}]
        }),
    )
    .await;

    let answer = refused(
        &client,
        "add",
        json!({"kind": "error", "project": "none", "data": {"message": "linker 'cc' not found"}}),
    )
    .await;

    assert!(
        answer.contains("exists: linker 'cc' not found (solved 2026-12-15)"),
        "{answer}"
    );
    assert!(answer.contains("install base-devel"), "{answer}");
    assert!(answer.contains(&error), "{answer}");
    assert!(answer.contains("distinct: true"), "{answer}");
}

#[tokio::test]
async fn invalid_data_answer_lists_fields() {
    let Some(server) = server().await else { return };
    let client = client(&server).await;

    let answer = refused(
        &client,
        "add",
        json!({"kind": "task", "project": "none", "title": "ship", "data": {"priority": "urgent"}}),
    )
    .await;

    assert!(answer.contains("urgent"), "{answer}");
    for name in ["due_at", "priority", "who"] {
        assert!(answer.contains(name), "{answer}");
    }
}

#[tokio::test]
async fn get_project_returns_panel() {
    let Some(server) = server().await else { return };
    let client = client(&server).await;
    let project = add_project(&client, "alpha", "~/Workspace/alpha").await;
    let now = server.now();
    let store = Store::new(
        server.db.connection().clone(),
        Arc::new(move || now),
        StoreConfig::default(),
    );
    let panel = store
        .panel(project.parse().unwrap(), Some("session-1"))
        .await
        .unwrap();

    let answer = ok(
        &client,
        "get",
        json!({"id": project, "session": "session-1"}),
    )
    .await;

    assert!(
        answer.starts_with(&render(&panel, PanelLevel::Full)),
        "{answer}"
    );
    assert!(answer.contains("alpha in progress"), "{answer}");
    assert!(answer.contains(&format!("id: {project}")), "{answer}");
}

#[tokio::test]
async fn define_kind_notifies_tool_list_changed() {
    let Some(server) = server().await else { return };
    let token = server.token("laptop").await;
    let watcher = Watcher::default();
    let changed = watcher.tools_changed.clone();
    let client = connect(&server, Some(token.expose()), watcher)
        .await
        .unwrap();
    assert_eq!(
        client.peer_info().unwrap().protocol_version,
        ProtocolVersion::V_2026_07_28
    );

    ok(
        &client,
        "define",
        json!({
            "what": "kind",
            "name": "decision",
            "summary": "A choice and the reason for it",
            "schema": {"type": "object", "properties": {"choice": {"type": "string"}}}
        }),
    )
    .await;

    tokio::time::timeout(Duration::from_secs(5), changed.notified())
        .await
        .expect("no notifications/tools/list_changed");
    let tools = client.list_all_tools().await.unwrap();
    let add = tools.iter().find(|tool| tool.name == "add").unwrap();
    assert!(
        add.description
            .as_deref()
            .unwrap()
            .contains("- decision: A choice and the reason for it"),
        "{:?}",
        add.description
    );
}

#[tokio::test]
async fn call_without_token_is_rejected() {
    let Some(server) = server().await else { return };

    let token = server.token("laptop").await;
    server.revoke("laptop").await;

    let anonymous = connect(&server, None, Watcher::default()).await;
    let unknown = connect(&server, Some("ddr_unknown"), Watcher::default()).await;
    let revoked = connect(&server, Some(token.expose()), Watcher::default()).await;
    let raw = server.get("/mcp", None).await;

    assert!(anonymous.is_err());
    assert!(unknown.is_err());
    assert!(revoked.is_err());
    assert_eq!(raw.status, 401);
    assert!(raw.headers.contains("www-authenticate: bearer"));
    assert_eq!(raw.body, "unauthorized");
}

#[tokio::test]
async fn mcp_answers_only_the_public_and_loopback_hosts() {
    let Some(server) = server().await else { return };
    let token = server.token("laptop").await;

    let evil = initialize_status(&server, Some("evil.example"), token.expose()).await;
    let missing = initialize_status(&server, None, token.expose()).await;
    let public = initialize_status(&server, Some("dedoduro.test"), token.expose()).await;
    let address = server.address.to_string();
    let loopback = initialize_status(&server, Some(&address), token.expose()).await;

    assert_eq!(evil, 403);
    assert_eq!(missing, 400);
    assert_eq!(public, 200);
    assert_eq!(loopback, 200);
}

#[tokio::test]
async fn set_applies_every_change_or_none() {
    let Some(server) = server().await else { return };
    let client = client(&server).await;
    let (evidence, _) = add_note(&client, "sent in SEI").await;
    let (other, _) = add_note(&client, "draft").await;

    ok(
        &client,
        "set",
        json!({"id": evidence, "frozen": true, "pinned": true, "add_tags": ["sei:37101"]}),
    )
    .await;
    let answer = refused(
        &client,
        "set",
        json!({"id": other, "pinned": true, "add_tags": ["stage:draft"], "project": "nowhere"}),
    )
    .await;

    let frozen = record(&ok(&client, "get", json!({"id": evidence})).await);
    assert_eq!(frozen["frozen"], true);
    assert_eq!(frozen["pinned"], true);
    assert_eq!(frozen["tags"], json!(["sei:37101"]));
    assert!(answer.contains("no project is named nowhere"), "{answer}");
    let untouched = record(&ok(&client, "get", json!({"id": other})).await);
    assert_eq!(untouched["pinned"], false);
    assert_eq!(untouched["tags"], json!([]));
}

#[tokio::test]
async fn invalid_data_answer_redacts_secrets() {
    let Some(server) = server().await else { return };
    let client = client(&server).await;
    ok(
        &client,
        "define",
        json!({
            "what": "kind",
            "name": "decision",
            "summary": "A choice and the reason for it",
            "schema": {"type": "object", "properties": {"votes": {"type": "integer"}}}
        }),
    )
    .await;

    let answer = refused(
        &client,
        "add",
        json!({"kind": "decision", "project": "none", "data": {"votes": GITHUB_PAT}}),
    )
    .await;

    assert!(answer.contains("[REDACTED:github-pat]"), "{answer}");
    assert!(!answer.contains(GITHUB_PAT), "{answer}");
}

#[tokio::test]
async fn report_view_refuses_list_only_fields() {
    let Some(server) = server().await else { return };
    let client = client(&server).await;
    add_project(&client, "alpha", "~/Workspace/alpha").await;

    let answer = refused(
        &client,
        "list",
        json!({
            "project": "alpha",
            "view": "report",
            "since": "2026-12-01T00:00:00Z",
            "kind": "note",
            "limit": 5
        }),
    )
    .await;

    assert!(answer.contains("kind, limit"), "{answer}");
}

#[tokio::test]
async fn editing_a_repeating_reminder_to_done_answers_its_next_date() {
    let Some(server) = server().await else { return };
    let client = client(&server).await;
    let added = ok(
        &client,
        "add",
        json!({
            "kind": "reminder", "project": "none", "title": "check the backup",
            "data": {"at": "2026-12-10T09:00:00Z", "repeat": "monthly"}
        }),
    )
    .await;

    let edited = ok(
        &client,
        "edit",
        json!({
            "id": field(&added, "id"), "base_version": field(&added, "version"),
            "status": "done"
        }),
    )
    .await;

    assert_eq!(field(&edited, "next"), "2027-01-10 09:00");
}

#[tokio::test]
async fn request_upload_without_storage_says_storage_is_off() {
    let Some(server) = server().await else { return };
    let client = client(&server).await;

    let answer = refused(&client, "request_upload", json!({})).await;

    assert!(answer.contains("[storage] section"), "{answer}");
}

#[tokio::test]
async fn adding_a_file_directly_points_to_request_upload() {
    let Some(server) = server().await else { return };
    let client = client(&server).await;

    let answer = refused(
        &client,
        "add",
        json!({"kind": "file", "project": "none", "name": "out.txt"}),
    )
    .await;

    assert!(answer.contains("request_upload"), "{answer}");
}

#[tokio::test]
async fn list_report_view_renders_markdown() {
    let Some(server) = server().await else { return };
    let client = client(&server).await;
    let project = add_project(&client, "alpha", "~/Workspace/alpha").await;
    ok(
        &client,
        "add",
        json!({"kind": "error", "data": {"message": "disk full"}, "cwd": "~/Workspace/alpha"}),
    )
    .await;
    server.advance(60);

    let listed = record(
        &ok(
            &client,
            "list",
            json!({"kind": "error", "cwd": "~/Workspace/alpha"}),
        )
        .await,
    );
    let report = ok(
        &client,
        "list",
        json!({
            "project": "alpha",
            "view": "report",
            "since": "2026-12-01T00:00:00Z"
        }),
    )
    .await;

    assert_eq!(listed["items"][0]["title"], "disk full");
    assert_eq!(listed["items"][0]["project"], project);
    assert!(report.starts_with("# Report: alpha"), "{report}");
    assert!(report.contains("disk full"), "{report}");
}

#[tokio::test]
async fn kinds_lists_kinds_and_describes_one() {
    let Some(server) = server().await else { return };
    let client = client(&server).await;
    add_project(&client, "alpha", "~/Workspace/alpha").await;
    ok(
        &client,
        "define",
        json!({"what": "status", "kind": "task", "project": "alpha", "name": "in_review", "category": "active"}),
    )
    .await;

    let all = ok(&client, "kinds", json!({})).await;
    let task = record(
        &ok(
            &client,
            "kinds",
            json!({"name": "task", "cwd": "~/Workspace/alpha"}),
        )
        .await,
    );

    assert!(
        all.contains("task: Work that must outlive the session"),
        "{all}"
    );
    assert!(all.contains("\nreminder: "), "{all}");
    assert!(all.contains("\nfile: "), "{all}");
    assert!(task["fields"].as_str().unwrap().contains("priority"));
    let statuses: Vec<&str> = task["statuses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|status| status["name"].as_str().unwrap())
        .collect();
    assert!(
        statuses.contains(&"todo") && statuses.contains(&"in_review"),
        "{statuses:?}"
    );
    let links: Vec<&str> = task["link_kinds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|link| link["name"].as_str().unwrap())
        .collect();
    assert!(
        links.contains(&"part_of") && links.contains(&"relates_to"),
        "{links:?}"
    );
    assert!(!links.contains(&"solves"), "{links:?}");
    assert!(task["type_rules"].is_array());
}

#[tokio::test]
async fn search_without_project_covers_every_project() {
    let Some(server) = server().await else { return };
    let client = client(&server).await;
    add_project(&client, "alpha", "~/Workspace/alpha").await;
    add_project(&client, "beta", "~/Workspace/beta").await;
    let beta_note = field(
        &ok(
            &client,
            "add",
            json!({"kind": "note", "project": "beta", "title": "linker cc missing", "body": "install base-devel"}),
        )
        .await,
        "id",
    );

    let from_alpha = record(
        &ok(
            &client,
            "search",
            json!({"query": "linker", "cwd": "~/Workspace/alpha/src", "session": "session-1"}),
        )
        .await,
    );
    let only_alpha = record(
        &ok(
            &client,
            "search",
            json!({"query": "linker", "project": "alpha", "cwd": "~/Workspace/alpha"}),
        )
        .await,
    );

    assert_eq!(from_alpha[0]["id"], beta_note);
    assert_eq!(from_alpha[0]["project"], "beta");
    assert_eq!(only_alpha, json!([]));
}

#[tokio::test]
async fn define_answer_lists_what_was_redacted() {
    let Some(server) = server().await else { return };
    let client = client(&server).await;

    let answer = ok(
        &client,
        "define",
        json!({"what": "type_rule", "pattern": "vault/**", "type": format!("key {GITHUB_PAT}")}),
    )
    .await;
    let refused = refused(
        &client,
        "define",
        json!({"what": "status", "kind": "task", "name": GITHUB_PAT, "category": "active"}),
    )
    .await;

    assert_eq!(answer, "defined\nredacted: github-pat");
    assert_eq!(
        refused,
        "invalid argument: the status name looks like a secret (github-pat); pick another name"
    );
}

#[tokio::test]
async fn kinds_in_an_ambiguous_folder_gives_the_global_statuses_with_a_note() {
    let Some(server) = server().await else { return };
    let client = client(&server).await;
    add_project(&client, "alpha", "~/Workspace/shared").await;
    add_project(&client, "beta", "~/Workspace/shared").await;
    ok(
        &client,
        "define",
        json!({"what": "status", "kind": "task", "project": "alpha", "name": "in_review", "category": "active"}),
    )
    .await;

    let task = record(
        &ok(
            &client,
            "kinds",
            json!({"name": "task", "cwd": "~/Workspace/shared", "session": "session-1"}),
        )
        .await,
    );

    let statuses: Vec<&str> = task["statuses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|status| status["name"].as_str().unwrap())
        .collect();
    assert_eq!(statuses, ["todo", "doing", "blocked", "done", "dropped"]);
    let note = task["note"].as_str().unwrap();
    assert_eq!(note.lines().count(), 1);
    assert!(
        note.contains("alpha") && note.contains("beta") && note.contains("global statuses"),
        "{note}"
    );
}
