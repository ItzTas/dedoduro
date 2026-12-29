use dedoduro_core::files::MAX_FILE_BYTES;
use dedoduro_core::ids::PendingId;
use dedodurod::admin::confirm;
use dedodurod::storage::{Storage, expire_once, sweep_once};
use dedodurod_test_support::{
    Answer, TestServer, server, server_with_storage, storage_failing_first_delete,
};
use sea_orm::{ConnectionTrait, DbBackend, Statement};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const SAMPLE_PAT: &str = concat!("ghp_", "aB3aB3aB3aB3aB3aB3aB3aB3aB3aB3aB3aB3aB3aB3");

struct Harness {
    server: TestServer,
    storage: Storage,
    bearer: String,
}

async fn harness_with(storage: Storage) -> Option<Harness> {
    let server = server_with_storage(storage.clone()).await?;
    let token = server.token("laptop").await;
    Some(Harness {
        server,
        storage,
        bearer: format!("Bearer {}", token.expose()),
    })
}

async fn harness() -> Option<Harness> {
    harness_with(Storage::memory()).await
}

async fn exchange(server: &TestServer, head: String, body: Vec<u8>) -> Answer {
    let mut stream = TcpStream::connect(server.address).await.unwrap();
    stream.write_all(head.as_bytes()).await.unwrap();
    for chunk in body.chunks(1 << 20) {
        if stream.write_all(chunk).await.is_err() {
            break;
        }
    }
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap_or_default();
    let text = String::from_utf8_lossy(&raw).into_owned();
    Answer::parse(&text)
}

fn chunked(body: &[u8]) -> Vec<u8> {
    let mut framed = Vec::with_capacity(body.len() + 64);
    for chunk in body.chunks(1 << 20) {
        framed.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
        framed.extend_from_slice(chunk);
        framed.extend_from_slice(b"\r\n");
    }
    framed.extend_from_slice(b"0\r\n\r\n");
    framed
}

async fn put(server: &TestServer, target: &str, body: &[u8]) -> Answer {
    let head = format!(
        "PUT {target} HTTP/1.1\r\nHost: dedoduro\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    exchange(server, head, body.to_vec()).await
}

async fn put_chunked(server: &TestServer, target: &str, body: &[u8]) -> Answer {
    let head = format!(
        "PUT {target} HTTP/1.1\r\nHost: dedoduro\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n"
    );
    exchange(server, head, chunked(body)).await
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

    async fn request(&self, body: Value) -> Answer {
        let answer = self.post("/api/v1/request_upload", body).await;
        assert_eq!(answer.status, 200, "{}", answer.body);
        answer
    }

    async fn target(&self, body: Value) -> String {
        target_of(&self.request(body).await.body)
    }

    async fn send(&self, name: &str, mime: &str, bytes: &[u8]) -> Value {
        let target = self.target(file(name, mime)).await;
        let answer = put(&self.server, &target, bytes).await;
        assert_eq!(answer.status, 200, "{}", answer.body);
        serde_json::from_str(&answer.body).unwrap()
    }

    async fn record(&self, id: &str, version: Option<&str>) -> Value {
        let answer = self
            .post("/api/v1/get", json!({"id": id, "version": version}))
            .await;
        assert_eq!(answer.status, 200, "{}", answer.body);
        serde_json::from_str(&answer.body).unwrap()
    }

    async fn count(&self, query: &str) -> i64 {
        let row = self
            .server
            .db
            .connection()
            .query_one_raw(Statement::from_string(DbBackend::Postgres, query))
            .await
            .unwrap()
            .unwrap();
        row.try_get_by_index(0).unwrap()
    }

    async fn files(&self) -> i64 {
        self.count("SELECT count(*) FROM records WHERE kind = 'file'")
            .await
    }
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn file(name: &str, mime: &str) -> Value {
    json!({"project": "none", "name": name, "mime": mime})
}

fn target_of(answer: &str) -> String {
    let offer: Value = serde_json::from_str(answer).unwrap();
    offer["url"]
        .as_str()
        .unwrap()
        .strip_prefix("https://dedoduro.test")
        .unwrap()
        .to_owned()
}

fn bytes_of(size: usize) -> Vec<u8> {
    vec![b'x'; size]
}

#[tokio::test]
async fn request_then_put_creates_file_record() {
    let Some(harness) = harness().await else {
        return;
    };

    let sent = harness
        .send("report.bin", "application/octet-stream", &bytes_of(2048))
        .await;

    let id = sent["id"].as_str().unwrap();
    let version = sent["version"].as_str().unwrap();
    assert_eq!(sent["size"], 2048);
    assert_eq!(sent["redacted"], json!([]));
    let record = harness.record(id, None).await;
    assert_eq!(record["kind"], "file");
    assert_eq!(
        record["version"]["data"],
        json!({
            "key": format!("{id}/{version}"),
            "mime": "application/octet-stream",
            "size": 2048,
            "sha256": sha256(&bytes_of(2048)),
        })
    );
    assert_eq!(
        harness.storage.keys().await.unwrap(),
        [format!("{id}/{version}")]
    );
}

#[tokio::test]
async fn request_answer_shows_the_curl_line() {
    let Some(harness) = harness().await else {
        return;
    };

    let answer = harness
        .request(file("a.bin", "application/octet-stream"))
        .await;

    let offer: Value = serde_json::from_str(&answer.body).unwrap();
    let text = offer["text"].as_str().unwrap();
    assert!(
        text.starts_with("upload with: curl -T <file> 'https://dedoduro.test/upload/"),
        "{}",
        text
    );
    assert!(text.contains("(expires 10:15 UTC, works once)"), "{}", text);
    assert!(!text.contains("storage:"), "{}", text);
}

#[tokio::test]
async fn upload_url_works_once() {
    let Some(harness) = harness().await else {
        return;
    };
    let target = harness
        .target(file("a.bin", "application/octet-stream"))
        .await;
    let first = put(&harness.server, &target, b"one").await;

    let second = put(&harness.server, &target, b"two").await;

    assert_eq!(first.status, 200);
    assert_eq!(second.status, 403);
    assert_eq!(harness.files().await, 1);
    assert_eq!(harness.storage.keys().await.unwrap().len(), 1);
}

#[tokio::test]
async fn expired_upload_url_is_refused() {
    let Some(harness) = harness().await else {
        return;
    };
    let target = harness
        .target(file("a.bin", "application/octet-stream"))
        .await;
    harness.server.advance(16 * 60);

    let answer = put(&harness.server, &target, b"late").await;

    assert_eq!(answer.status, 403);
    assert_eq!(harness.files().await, 0);
    assert!(harness.storage.keys().await.unwrap().is_empty());
}

#[tokio::test]
async fn wrong_token_is_refused_like_used_one() {
    let Some(harness) = harness().await else {
        return;
    };
    let target = harness
        .target(file("a.bin", "application/octet-stream"))
        .await;
    let (path, _) = target.split_once('?').unwrap();
    put(&harness.server, &target, b"one").await;

    let used = put(&harness.server, &target, b"two").await;
    let wrong = put(&harness.server, &format!("{path}?token=nope"), b"two").await;

    assert_eq!(wrong.status, used.status);
    assert_eq!(wrong.body, used.body);
    assert_eq!(harness.files().await, 1);
}

#[tokio::test]
async fn oversized_body_leaves_no_object_or_record() {
    let Some(harness) = harness().await else {
        return;
    };
    let target = harness
        .target(file("big.bin", "application/octet-stream"))
        .await;
    let body = bytes_of(usize::try_from(MAX_FILE_BYTES).unwrap() + 1);

    let answer = put_chunked(&harness.server, &target, &body).await;

    assert_eq!(answer.status, 413);
    assert!(harness.storage.keys().await.unwrap().is_empty());
    assert_eq!(harness.files().await, 0);
}

#[tokio::test]
async fn content_length_over_limit_is_refused_before_reading() {
    let Some(harness) = harness().await else {
        return;
    };
    let target = harness
        .target(file("big.bin", "application/octet-stream"))
        .await;
    let head = format!(
        "PUT {target} HTTP/1.1\r\nHost: dedoduro\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        MAX_FILE_BYTES + 1
    );

    let answer = exchange(&harness.server, head, Vec::new()).await;

    assert_eq!(answer.status, 413);
    assert_eq!(harness.files().await, 0);
}

#[tokio::test]
async fn empty_body_is_a_valid_file() {
    let Some(harness) = harness().await else {
        return;
    };

    let sent = harness
        .send("empty.bin", "application/octet-stream", b"")
        .await;

    assert_eq!(sent["size"], 0);
    assert_eq!(harness.storage.keys().await.unwrap().len(), 1);
    let record = harness.record(sent["id"].as_str().unwrap(), None).await;
    assert_eq!(
        record["version"]["data"]["sha256"],
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
}

#[tokio::test]
async fn binary_sent_in_chunks_keeps_the_digest_of_every_byte() {
    let Some(harness) = harness().await else {
        return;
    };
    let target = harness
        .target(file("big.bin", "application/octet-stream"))
        .await;
    let body: Vec<u8> = (0..3_000_000_u32)
        .flat_map(|index| index.to_le_bytes())
        .collect();

    let answer = put_chunked(&harness.server, &target, &body).await;

    assert_eq!(answer.status, 200, "{}", answer.body);
    let sent: Value = serde_json::from_str(&answer.body).unwrap();
    let record = harness.record(sent["id"].as_str().unwrap(), None).await;
    assert_eq!(record["version"]["data"]["sha256"], sha256(&body));
}

#[tokio::test]
async fn upload_over_quota_is_refused() {
    let Some(harness) = harness_with(Storage::memory().with_quota(10)).await else {
        return;
    };
    let target = harness
        .target(file("a.bin", "application/octet-stream"))
        .await;

    let refused = put(&harness.server, &target, &bytes_of(11)).await;

    assert_eq!(refused.status, 507);
    assert!(harness.storage.keys().await.unwrap().is_empty());
    assert_eq!(harness.files().await, 0);
    harness
        .send("b.bin", "application/octet-stream", &bytes_of(10))
        .await;
    let full = harness
        .post(
            "/api/v1/request_upload",
            file("c.bin", "application/octet-stream"),
        )
        .await;
    assert_eq!(full.status, 507, "{}", full.body);
    assert!(full.body.contains("storage"), "{}", full.body);
}

#[tokio::test]
async fn quota_warning_shows_from_80_percent() {
    let Some(harness) = harness_with(Storage::memory().with_quota(100)).await else {
        return;
    };
    harness
        .send("a.bin", "application/octet-stream", &bytes_of(79))
        .await;
    let below = harness
        .request(file("b.bin", "application/octet-stream"))
        .await;
    harness
        .send("c.bin", "application/octet-stream", &bytes_of(1))
        .await;

    let at = harness
        .request(file("d.bin", "application/octet-stream"))
        .await;

    let below: Value = serde_json::from_str(&below.body).unwrap();
    let at: Value = serde_json::from_str(&at.body).unwrap();
    assert!(!below["text"].as_str().unwrap().contains("storage:"));
    assert!(
        at["text"]
            .as_str()
            .unwrap()
            .ends_with("\nstorage: 80 B of 100 B used (80%)"),
        "{at}"
    );
    assert_eq!(at["quota"], json!({"used": 80, "quota": 100}));
}

#[tokio::test]
async fn request_upload_answers_json_with_the_url() {
    let Some(harness) = harness().await else {
        return;
    };

    let answer = harness
        .request(file("a.bin", "application/octet-stream"))
        .await;

    let offer: Value = serde_json::from_str(&answer.body).unwrap();
    let url = offer["url"].as_str().unwrap();
    let upload = offer["upload"].as_str().unwrap();
    assert!(
        url.starts_with(&format!("https://dedoduro.test/upload/{upload}?token=")),
        "{url}"
    );
    assert!(offer["expires_at"].as_str().unwrap().ends_with('Z'));
    assert_eq!(offer["quota"]["used"], 0);
    assert!(offer["text"].as_str().unwrap().contains(url));
}

#[tokio::test]
async fn text_attachment_is_redacted_before_storing() {
    let Some(harness) = harness().await else {
        return;
    };
    let body = format!("build failed\ntoken={SAMPLE_PAT}\n");

    let sent = harness
        .send("build.log", "application/octet-stream", body.as_bytes())
        .await;

    assert_eq!(sent["redacted"], json!(["github-pat"]));
    let key = harness.storage.keys().await.unwrap().remove(0);
    let stored = harness
        .storage
        .get(&key)
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let stored = String::from_utf8(stored.to_vec()).unwrap();
    assert!(stored.contains("[REDACTED:github-pat]"), "{stored}");
    assert!(!stored.contains(SAMPLE_PAT));
    assert_eq!(sent["size"], stored.len());
    let record = harness.record(sent["id"].as_str().unwrap(), None).await;
    assert_eq!(
        record["version"]["data"]["sha256"],
        sha256(stored.as_bytes())
    );
}

#[tokio::test]
async fn invalid_utf8_text_is_stored_as_is_and_says_so() {
    let Some(harness) = harness().await else {
        return;
    };
    let bytes = [b'o', b'k', 0xff, 0xfe];

    let sent = harness.send("odd.txt", "text/plain", &bytes).await;

    assert_eq!(sent["redacted"], json!([]));
    assert_eq!(sent["note"], "not redacted: not utf-8");
    let key = harness.storage.keys().await.unwrap().remove(0);
    let stored = harness
        .storage
        .get(&key)
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(stored.to_vec(), bytes);
}

#[tokio::test]
async fn new_version_keeps_old_bytes() {
    let Some(harness) = harness().await else {
        return;
    };
    let first = harness
        .send("a.bin", "application/octet-stream", b"one")
        .await;
    let id = first["id"].as_str().unwrap();
    let target = harness.target(json!({"record": id})).await;

    let second = put(&harness.server, &target, b"three").await;

    assert_eq!(second.status, 200, "{}", second.body);
    let second: Value = serde_json::from_str(&second.body).unwrap();
    assert_eq!(second["id"], first["id"]);
    assert_ne!(second["version"], first["version"]);
    let old_key = format!("{id}/{}", first["version"].as_str().unwrap());
    let new_key = format!("{id}/{}", second["version"].as_str().unwrap());
    let mut expected = vec![old_key.clone(), new_key.clone()];
    expected.sort();
    assert_eq!(harness.storage.keys().await.unwrap(), expected);
    let old = harness.record(id, first["version"].as_str()).await;
    assert_eq!(old["version"]["data"]["key"], old_key);
    assert_eq!(old["version"]["data"]["mime"], "application/octet-stream");
    let current = harness.record(id, None).await;
    assert_eq!(current["version"]["data"]["key"], new_key);
    assert_eq!(current["version"]["data"]["size"], 5);
    assert_eq!(current["version"]["name"], "a.bin");
}

#[tokio::test]
async fn new_version_of_a_text_file_is_redacted() {
    let Some(harness) = harness().await else {
        return;
    };
    let first = harness.send("a.log", "text/plain", b"fine").await;
    let target = harness
        .target(json!({"record": first["id"], "mime": "text/plain"}))
        .await;

    let second = put(&harness.server, &target, SAMPLE_PAT.as_bytes()).await;

    let second: Value = serde_json::from_str(&second.body).unwrap();
    assert_eq!(second["redacted"], json!(["github-pat"]));
}

#[tokio::test]
async fn version_request_refuses_a_record_that_is_not_a_file() {
    let Some(harness) = harness().await else {
        return;
    };
    let note = harness
        .post(
            "/api/v1/add",
            json!({"kind": "note", "project": "none", "body": "x"}),
        )
        .await;
    let note: Value = serde_json::from_str(&note.body).unwrap();

    let refused = harness
        .post("/api/v1/request_upload", json!({"record": note["id"]}))
        .await;

    assert_eq!(refused.status, 400, "{}", refused.body);
}

#[tokio::test]
async fn version_request_refuses_new_file_fields() {
    let Some(harness) = harness().await else {
        return;
    };
    let sent = harness
        .send("a.bin", "application/octet-stream", b"one")
        .await;
    let fields = [
        ("name", json!("b.bin")),
        ("path", json!("docs")),
        ("project", json!("none")),
        ("attach_to", sent["id"].clone()),
    ];

    for (field, value) in fields {
        let mut request = json!({"record": sent["id"]});
        request[field] = value;

        let refused = harness.post("/api/v1/request_upload", request).await;

        assert_eq!(refused.status, 400, "{field}: {}", refused.body);
        assert!(
            refused.body.contains(
                "record asks for a new version; leave out name, path, project and attach_to"
            ),
            "{field}: {}",
            refused.body
        );
    }
    assert_eq!(harness.count("SELECT count(*) FROM uploads").await, 1);
}

#[tokio::test]
async fn attach_to_links_the_file() {
    let Some(harness) = harness().await else {
        return;
    };
    let note = harness
        .post(
            "/api/v1/add",
            json!({"kind": "note", "project": "none", "body": "x"}),
        )
        .await;
    let note: Value = serde_json::from_str(&note.body).unwrap();
    let mut request = file("shot.bin", "application/octet-stream");
    request["attach_to"] = note["id"].clone();
    let target = harness.target(request).await;

    let sent = put(&harness.server, &target, b"png").await;

    let sent: Value = serde_json::from_str(&sent.body).unwrap();
    let record = harness.record(sent["id"].as_str().unwrap(), None).await;
    assert_eq!(record["links_out"][0]["kind"], "attached_to");
    assert_eq!(record["links_out"][0]["record"], note["id"]);
}

#[tokio::test]
async fn name_taken_is_refused_at_request_time() {
    let Some(harness) = harness().await else {
        return;
    };
    harness
        .send("a.bin", "application/octet-stream", b"one")
        .await;

    let refused = harness
        .post(
            "/api/v1/request_upload",
            file("a.bin", "application/octet-stream"),
        )
        .await;

    assert_eq!(refused.status, 409, "{}", refused.body);
    assert_eq!(harness.count("SELECT count(*) FROM uploads").await, 1);
}

#[tokio::test]
async fn delete_queues_and_sweeps_objects() {
    let Some(harness) = harness().await else {
        return;
    };
    let sent = harness
        .send("a.bin", "application/octet-stream", b"one")
        .await;
    let id = sent["id"].as_str().unwrap();
    let requested = harness.post("/api/v1/delete", json!({"id": id})).await;
    assert_eq!(requested.status, 202, "{}", requested.body);
    let requested: Value = serde_json::from_str(&requested.body).unwrap();
    let pending: PendingId = requested["id"].as_str().unwrap().parse().unwrap();

    confirm(
        harness.server.db.connection(),
        &harness.server.clock(),
        pending,
    )
    .await
    .unwrap();

    assert_eq!(harness.files().await, 0);
    assert_eq!(harness.count("SELECT count(*) FROM uploads").await, 0);
    assert_eq!(harness.storage.keys().await.unwrap().len(), 1);
    assert_eq!(
        harness.count("SELECT count(*) FROM blob_deletions").await,
        1
    );
    sweep_once(harness.server.db.connection(), &harness.storage)
        .await
        .unwrap();
    assert!(harness.storage.keys().await.unwrap().is_empty());
    assert_eq!(
        harness.count("SELECT count(*) FROM blob_deletions").await,
        0
    );
}

#[tokio::test]
async fn sweep_retries_after_storage_error() {
    let Some(harness) = harness_with(storage_failing_first_delete()).await else {
        return;
    };
    let sent = harness
        .send("a.bin", "application/octet-stream", b"one")
        .await;
    let requested = harness
        .post("/api/v1/delete", json!({"id": sent["id"]}))
        .await;
    let requested: Value = serde_json::from_str(&requested.body).unwrap();
    let pending: PendingId = requested["id"].as_str().unwrap().parse().unwrap();
    confirm(
        harness.server.db.connection(),
        &harness.server.clock(),
        pending,
    )
    .await
    .unwrap();

    sweep_once(harness.server.db.connection(), &harness.storage)
        .await
        .unwrap();

    assert_eq!(harness.storage.keys().await.unwrap().len(), 1);
    assert_eq!(
        harness
            .count("SELECT attempts::bigint FROM blob_deletions")
            .await,
        1
    );
    sweep_once(harness.server.db.connection(), &harness.storage)
        .await
        .unwrap();
    assert!(harness.storage.keys().await.unwrap().is_empty());
    assert_eq!(
        harness.count("SELECT count(*) FROM blob_deletions").await,
        0
    );
}

#[tokio::test]
async fn stale_upload_is_expired_after_a_day() {
    let Some(harness) = harness().await else {
        return;
    };
    harness
        .target(file("a.bin", "application/octet-stream"))
        .await;
    let sent = harness
        .send("b.bin", "application/octet-stream", b"kept")
        .await;
    harness.server.advance(23 * 3600);
    expire_once(harness.server.db.connection(), &harness.server.clock())
        .await
        .unwrap();
    assert_eq!(harness.count("SELECT count(*) FROM uploads").await, 2);

    harness.server.advance(2 * 3600);
    expire_once(harness.server.db.connection(), &harness.server.clock())
        .await
        .unwrap();

    assert_eq!(harness.count("SELECT count(*) FROM uploads").await, 1);
    assert_eq!(
        harness
            .count("SELECT count(*) FROM uploads WHERE completed_at IS NOT NULL")
            .await,
        1
    );
    assert_eq!(
        harness.record(sent["id"].as_str().unwrap(), None).await["kind"],
        "file"
    );
}

#[tokio::test]
async fn storage_off_answers_with_config_hint() {
    let Some(server) = server().await else {
        return;
    };
    let token = server.token("laptop").await;
    let body = file("a.bin", "application/octet-stream").to_string();
    let head = format!(
        "POST /api/v1/request_upload HTTP/1.1\r\nHost: dedoduro\r\nConnection: close\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        token.expose(),
        body.len()
    );

    let answer = exchange(&server, head, body.into_bytes()).await;

    assert_eq!(answer.status, 503);
    assert!(answer.body.contains("[storage]"), "{}", answer.body);
}

#[tokio::test]
async fn upload_without_storage_is_refused() {
    let Some(server) = server().await else {
        return;
    };

    let answer = put(
        &server,
        "/upload/019b0000-0000-7000-8000-000000000000?token=x",
        b"x",
    )
    .await;

    assert_eq!(answer.status, 503);
}
