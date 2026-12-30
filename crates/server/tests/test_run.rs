use dedodurod::storage::Storage;
use dedodurod_test_support::{Answer, PUBLIC_URL, TestServer, server, server_with_storage};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const NEXTEST: &str = include_str!("../../core/testdata/junit/nextest.xml");
const PAT: &str = concat!("ghp_", "abcdefghijklmnopqrstuvwxyz0123456789");

struct Harness {
    server: TestServer,
    bearer: String,
}

async fn harness() -> Option<Harness> {
    let server = server_with_storage(Storage::memory()).await?;
    let token = server.token("laptop").await;
    Some(Harness {
        server,
        bearer: format!("Bearer {}", token.expose()),
    })
}

async fn exchange(server: &TestServer, head: String, body: Vec<u8>) -> Answer {
    let mut stream = TcpStream::connect(server.address).await.unwrap();
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(&body).await.unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap_or_default();
    let text = String::from_utf8_lossy(&raw).into_owned();
    Answer::parse(&text)
}

fn json_of(answer: &Answer) -> Value {
    serde_json::from_str(&answer.body).unwrap()
}

impl Harness {
    async fn post(&self, path: &str, body: Value) -> Answer {
        let body = body.to_string();
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: dedoduro\r\nConnection: close\r\nAuthorization: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            self.bearer,
            body.len()
        );
        exchange(&self.server, head, body.into_bytes()).await
    }

    async fn requested(&self) -> Value {
        let answer = self
            .post(
                "/api/v1/request_upload",
                json!({"project": "none", "path": "test-runs/", "name": "report.xml", "mime": "application/xml"}),
            )
            .await;
        assert_eq!(answer.status, 200, "{}", answer.body);
        json_of(&answer)
    }

    async fn put(&self, requested: &Value, xml: &str) -> Value {
        let target = requested["url"]
            .as_str()
            .unwrap()
            .strip_prefix(PUBLIC_URL)
            .unwrap();
        let head = format!(
            "PUT {target} HTTP/1.1\r\nHost: dedoduro\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
            xml.len()
        );
        let sent = exchange(&self.server, head, xml.as_bytes().to_vec()).await;
        assert_eq!(sent.status, 200, "{}", sent.body);
        json_of(&sent)
    }

    async fn uploaded(&self, xml: &str) -> (Value, Value) {
        let requested = self.requested().await;
        let sent = self.put(&requested, xml).await;
        (requested, sent)
    }

    async fn record(&self, id: &str) -> Value {
        let answer = self.post("/api/v1/get", json!({"id": id})).await;
        assert_eq!(answer.status, 200, "{}", answer.body);
        json_of(&answer)
    }
}

fn run_request(upload: &Value, data: Value) -> Value {
    json!({"kind": "test_run", "project": "none", "title": "nextest on local", "junit": upload, "data": data})
}

#[tokio::test]
async fn add_with_junit_upload_creates_finished_run() {
    let Some(harness) = harness().await else {
        return;
    };
    let (requested, sent) = harness.uploaded(NEXTEST).await;

    let added = harness
        .post(
            "/api/v1/add",
            run_request(
                &requested["upload"],
                json!({"command": "cargo nextest run", "environment": "laptop"}),
            ),
        )
        .await;

    assert_eq!(added.status, 200, "{}", added.body);
    let run = harness
        .record(json_of(&added)["id"].as_str().unwrap())
        .await;
    let version = &run["version"];
    assert_eq!(version["status"], "finished");
    assert_eq!(version["data"]["mode"], "automated");
    assert_eq!(version["data"]["result"], "failed");
    assert_eq!(
        version["data"]["counts"],
        json!({"passed": 3, "failed": 1, "skipped": 1})
    );
    assert_eq!(version["data"]["command"], "cargo nextest run");
    assert_eq!(version["data"]["environment"], "laptop");
    assert_eq!(
        version["data"]["cases"][0]["name"],
        "orchard-core::harvest::weighs_baskets"
    );
    assert_eq!(run["links_in"][0]["kind"], "attached_to");
    assert_eq!(run["links_in"][0]["record"], sent["id"]);
}

#[tokio::test]
async fn junit_on_other_kind_is_refused() {
    let Some(harness) = harness().await else {
        return;
    };
    let (requested, _) = harness.uploaded(NEXTEST).await;

    let refused = harness
        .post(
            "/api/v1/add",
            json!({"kind": "note", "project": "none", "body": "x", "junit": requested["upload"]}),
        )
        .await;

    assert_eq!(refused.status, 400, "{}", refused.body);
    assert!(refused.body.contains("test_run"), "{}", refused.body);
}

#[tokio::test]
async fn unfinished_upload_is_refused() {
    let Some(harness) = harness().await else {
        return;
    };
    let requested = harness.requested().await;

    let refused = harness
        .post("/api/v1/add", run_request(&requested["upload"], json!({})))
        .await;

    assert_eq!(refused.status, 409, "{}", refused.body);
    assert_eq!(json_of(&refused)["error"], "upload_not_finished");
}

#[tokio::test]
async fn explicit_command_wins_over_import() {
    let Some(harness) = harness().await else {
        return;
    };
    let (requested, _) = harness.uploaded(NEXTEST).await;

    let added = harness
        .post(
            "/api/v1/add",
            run_request(
                &requested["upload"],
                json!({"command": "make test", "result": "partial"}),
            ),
        )
        .await;

    assert_eq!(added.status, 200, "{}", added.body);
    let run = harness
        .record(json_of(&added)["id"].as_str().unwrap())
        .await;
    assert_eq!(run["version"]["data"]["command"], "make test");
    assert_eq!(run["version"]["data"]["result"], "partial");
    assert_eq!(run["version"]["data"]["counts"]["failed"], 1);
}

#[tokio::test]
async fn imported_xml_attachment_is_redacted() {
    let Some(harness) = harness().await else {
        return;
    };
    let xml = format!(
        r#"<testsuite name="s" timestamp="2026-12-14T09:30:00Z" time="1"><testcase classname="a" name="leaks"><failure message="token {PAT} rejected"/></testcase></testsuite>"#
    );
    let (requested, sent) = harness.uploaded(&xml).await;
    assert_eq!(sent["redacted"], json!(["github-pat"]));

    let added = harness
        .post("/api/v1/add", run_request(&requested["upload"], json!({})))
        .await;

    assert_eq!(added.status, 200, "{}", added.body);
    let run = harness
        .record(json_of(&added)["id"].as_str().unwrap())
        .await;
    let message = run["version"]["data"]["cases"][0]["message"]
        .as_str()
        .unwrap();
    assert!(message.contains("[REDACTED:github-pat]"), "{message}");
    let download = harness
        .server
        .get(
            &format!(
                "/files/{}/{}",
                sent["id"].as_str().unwrap(),
                sent["version"].as_str().unwrap()
            ),
            Some(&harness.bearer),
        )
        .await;
    assert_eq!(download.status, 200, "{}", download.body);
    assert!(download.body.contains("[REDACTED:github-pat]"));
    assert!(!download.body.contains(PAT));
}

const INLINE_FAILURE: &str = r#"<testsuite name="s" timestamp="2026-12-14T09:30:00Z" time="1"><testcase classname="a" name="leaks"><failure message="token @PAT@ rejected"/></testcase></testsuite>"#;

async fn plain_harness() -> Option<Harness> {
    let server = server().await?;
    let token = server.token("laptop").await;
    Some(Harness {
        server,
        bearer: format!("Bearer {}", token.expose()),
    })
}

fn inline_request(xml: &str) -> Value {
    json!({"kind": "test_run", "project": "none", "title": "nextest on local", "junit_xml": xml, "data": {"command": "cargo nextest run"}})
}

impl Harness {
    async fn added(&self, request: Value) -> Value {
        let answer = self.post("/api/v1/add", request).await;
        assert_eq!(answer.status, 200, "{}", answer.body);
        self.record(json_of(&answer)["id"].as_str().unwrap()).await
    }
}

#[tokio::test]
async fn add_reads_an_inline_junit_report() {
    let Some(harness) = plain_harness().await else {
        return;
    };

    let run = harness.added(inline_request(NEXTEST)).await;

    let version = &run["version"];
    assert_eq!(version["status"], "finished");
    assert_eq!(version["data"]["mode"], "automated");
    assert_eq!(version["data"]["result"], "failed");
    assert_eq!(
        version["data"]["counts"],
        json!({"passed": 3, "failed": 1, "skipped": 1})
    );
    assert_eq!(version["data"]["command"], "cargo nextest run");
    assert_eq!(
        version["data"]["cases"][0]["name"],
        "orchard-core::harvest::weighs_baskets"
    );
    assert_eq!(run["links_in"], json!([]));
    let files = harness
        .post("/api/v1/list", json!({"project": "none", "kind": "file"}))
        .await;
    assert_eq!(json_of(&files)["items"], json!([]), "{}", files.body);
}

#[tokio::test]
async fn inline_junit_is_only_for_test_runs() {
    let Some(harness) = plain_harness().await else {
        return;
    };

    let refused = harness
        .post(
            "/api/v1/add",
            json!({"kind": "note", "project": "none", "body": "x", "junit_xml": NEXTEST}),
        )
        .await;

    assert_eq!(refused.status, 400, "{}", refused.body);
    assert!(
        refused.body.contains("junit_xml is only for kind test_run"),
        "{}",
        refused.body
    );
}

#[tokio::test]
async fn inline_junit_and_upload_together_are_refused() {
    let Some(harness) = harness().await else {
        return;
    };
    let (requested, _) = harness.uploaded(NEXTEST).await;
    let mut request = run_request(&requested["upload"], json!({}));
    request["junit_xml"] = json!(NEXTEST);

    let refused = harness.post("/api/v1/add", request).await;

    assert_eq!(refused.status, 400, "{}", refused.body);
    assert!(
        refused.body.contains("send junit or junit_xml, not both"),
        "{}",
        refused.body
    );
}

#[tokio::test]
async fn inline_junit_of_three_mebibytes_is_accepted() {
    let Some(harness) = plain_harness().await else {
        return;
    };
    let filler = "x".repeat(3 * 1024 * 1024);
    let xml = format!(
        r#"<testsuite name="s"><testcase classname="a" name="loud"><system-out>{filler}</system-out></testcase></testsuite>"#
    );

    let run = harness.added(inline_request(&xml)).await;

    assert_eq!(run["version"]["data"]["counts"]["passed"], 1);
}

#[tokio::test]
async fn secret_in_an_inline_junit_message_is_redacted() {
    let Some(harness) = plain_harness().await else {
        return;
    };

    let run = harness
        .added(inline_request(&INLINE_FAILURE.replace("@PAT@", PAT)))
        .await;

    let message = run["version"]["data"]["cases"][0]["message"]
        .as_str()
        .unwrap();
    assert!(message.contains("[REDACTED:github-pat]"), "{message}");
    assert!(!run.to_string().contains(PAT), "{run}");
}
