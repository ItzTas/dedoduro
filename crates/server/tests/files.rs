use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use dedodurod::storage::Storage;
use dedodurod_test_support::{Answer, TestServer, server_with_storage};
use image::{ImageFormat, Rgb, RgbImage};
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock, ProtocolVersion};
use rmcp::service::{ClientLifecycleMode, ClientServiceExt, RunningService};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::{ClientHandler, RoleClient};
use serde_json::{Value, json};
use std::io::Cursor;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const PUBLIC: &str = "https://dedoduro.test";

#[derive(Clone, Default)]
struct Quiet;

impl ClientHandler for Quiet {}

type Client = RunningService<RoleClient, Quiet>;

struct Harness {
    server: TestServer,
    bearer: String,
    token: String,
}

async fn harness() -> Option<Harness> {
    let server = server_with_storage(Storage::memory()).await?;
    let secret = server.token("laptop").await;
    let token = secret.expose().to_string();
    Some(Harness {
        server,
        bearer: format!("Bearer {token}"),
        token,
    })
}

struct Sent {
    id: String,
    version: String,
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

    async fn upload(&self, request: Value, bytes: &[u8]) -> Sent {
        let answer = self.post("/api/v1/request_upload", request).await;
        assert_eq!(answer.status, 200, "{}", answer.body);
        let offer: Value = serde_json::from_str(&answer.body).unwrap();
        let target = offer["url"].as_str().unwrap().strip_prefix(PUBLIC).unwrap();
        let head = format!(
            "PUT {target} HTTP/1.1\r\nHost: dedoduro\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
            bytes.len()
        );
        let sent = exchange(&self.server, head, bytes.to_vec()).await;
        assert_eq!(sent.status, 200, "{}", sent.body);
        let done: Value = serde_json::from_str(&sent.body).unwrap();
        Sent {
            id: done["id"].as_str().unwrap().to_string(),
            version: done["version"].as_str().unwrap().to_string(),
        }
    }

    async fn new_file(&self, name: &str, mime: &str, bytes: &[u8]) -> Sent {
        self.upload(
            json!({"project": "none", "name": name, "mime": mime}),
            bytes,
        )
        .await
    }

    async fn client(&self) -> Client {
        let config = StreamableHttpClientTransportConfig::with_uri(format!(
            "http://{}/mcp",
            self.server.address
        ))
        .auth_header(&self.token);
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

    async fn get(&self, client: &Client, id: &str, version: Option<&str>) -> CallToolResult {
        let Value::Object(arguments) = json!({"id": id, "version": version}) else {
            unreachable!()
        };
        let result = client
            .call_tool(CallToolRequestParams::new("get").with_arguments(arguments))
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(false));
        result
    }
}

async fn exchange(server: &TestServer, head: String, body: Vec<u8>) -> Answer {
    let mut stream = TcpStream::connect(server.address).await.unwrap();
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(&body).await.unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap_or_default();
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (headers, body) = text.split_once("\r\n\r\n").unwrap();
    Answer {
        status: headers.split(' ').nth(1).unwrap().parse().unwrap(),
        headers: headers.to_ascii_lowercase(),
        body: body.to_owned(),
    }
}

fn texts(result: &CallToolResult) -> Vec<String> {
    result
        .content
        .iter()
        .filter_map(|content| content.as_text())
        .map(|content| content.text.clone())
        .collect()
}

fn images(result: &CallToolResult) -> Vec<(String, String)> {
    result
        .content
        .iter()
        .filter_map(|content| match content {
            ContentBlock::Image(image) => Some((image.data.clone(), image.mime_type.clone())),
            _ => None,
        })
        .collect()
}

fn red_png(width: u32, height: u32) -> Vec<u8> {
    let image = RgbImage::from_pixel(width, height, Rgb([220, 20, 20]));
    let mut bytes = Cursor::new(Vec::new());
    image.write_to(&mut bytes, ImageFormat::Png).unwrap();
    bytes.into_inner()
}

#[tokio::test]
async fn get_image_returns_image_content() {
    let Some(harness) = harness().await else {
        return;
    };
    let sent = harness
        .new_file("shot.png", "image/png", &red_png(3000, 2000))
        .await;
    let client = harness.client().await;

    let result = harness.get(&client, &sent.id, None).await;

    let shown = images(&result);
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].1, "image/png");
    let bytes = STANDARD.decode(&shown[0].0).unwrap();
    let decoded = image::load_from_memory(&bytes).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (2576, 1717));
    assert!(texts(&result)[0].contains("\"kind\":\"file\""));
}

#[tokio::test]
async fn get_text_returns_preview_with_link_when_cut() {
    let Some(harness) = harness().await else {
        return;
    };
    let long = "a".repeat(30 * 1024);
    let sent = harness
        .new_file("notes.txt", "text/plain", long.as_bytes())
        .await;
    let short = harness.new_file("short.txt", "text/plain", b"hello").await;
    let client = harness.client().await;

    let cut = texts(&harness.get(&client, &sent.id, None).await);
    let whole = texts(&harness.get(&client, &short.id, None).await);

    assert_eq!(cut.len(), 2);
    assert!(cut[1].starts_with(&"a".repeat(20 * 1024)));
    assert!(!cut[1].starts_with(&"a".repeat(20 * 1024 + 1)));
    assert!(cut[1].ends_with(&format!(
        "... cut at 20 KB, the rest: {PUBLIC}/files/{}/{}",
        sent.id, sent.version
    )));
    assert_eq!(whole.len(), 2);
    assert!(whole[1].starts_with("hello\n"));
    assert!(whole[1].contains(&format!(
        "short.txt, 5 B, download: {PUBLIC}/files/{}/{} (send the header from dedo auth header)",
        short.id, short.version
    )));
}

#[tokio::test]
async fn get_binary_returns_download_link() {
    let Some(harness) = harness().await else {
        return;
    };
    let sent = harness
        .new_file("report.bin", "application/octet-stream", &[7; 2048])
        .await;
    let client = harness.client().await;

    let result = harness.get(&client, &sent.id, None).await;

    assert!(images(&result).is_empty());
    let shown = texts(&result);
    assert_eq!(shown.len(), 2);
    assert_eq!(
        shown[1],
        format!(
            "report.bin, 2.0 KB, download: {PUBLIC}/files/{}/{} (send the header from dedo auth header)",
            sent.id, sent.version
        )
    );
}

#[tokio::test]
async fn undecodable_image_falls_back_to_the_link() {
    let Some(harness) = harness().await else {
        return;
    };
    let sent = harness
        .new_file("broken.png", "image/png", b"not an image")
        .await;
    let client = harness.client().await;

    let result = harness.get(&client, &sent.id, None).await;

    assert!(images(&result).is_empty());
    assert!(texts(&result)[1].starts_with("broken.png, 12 B, download: "));
}

#[tokio::test]
async fn download_needs_token() {
    let Some(harness) = harness().await else {
        return;
    };
    let sent = harness.new_file("a.txt", "text/plain", b"hello").await;
    let path = format!("/files/{}/{}", sent.id, sent.version);

    let anonymous = harness.server.get(&path, None).await;
    let allowed = harness.server.get(&path, Some(&harness.bearer)).await;

    assert_eq!(anonymous.status, 401);
    assert_eq!(allowed.status, 200);
    assert_eq!(allowed.body, "hello");
    assert!(allowed.headers.contains("content-type: text/plain"));
    assert!(
        allowed
            .headers
            .contains("content-disposition: attachment; filename=\"a.txt\"")
    );
}

#[tokio::test]
async fn download_serves_old_version() {
    let Some(harness) = harness().await else {
        return;
    };
    let first = harness
        .new_file("a.bin", "application/octet-stream", b"one")
        .await;
    let second = harness.upload(json!({"record": first.id}), b"second").await;

    let old = harness
        .server
        .get(
            &format!("/files/{}/{}", first.id, first.version),
            Some(&harness.bearer),
        )
        .await;
    let current = harness
        .server
        .get(&format!("/files/{}", first.id), Some(&harness.bearer))
        .await;
    let missing = harness
        .server
        .get(
            &format!("/files/{}/{}", first.id, first.id),
            Some(&harness.bearer),
        )
        .await;

    assert_ne!(first.version, second.version);
    assert_eq!(old.body, "one");
    assert_eq!(current.body, "second");
    assert_eq!(missing.status, 404);
}

#[tokio::test]
async fn download_strips_quotes_from_the_name() {
    let Some(harness) = harness().await else {
        return;
    };
    let sent = harness.new_file("we\"ird.txt", "text/plain", b"x").await;

    let answer = harness
        .server
        .get(&format!("/files/{}", sent.id), Some(&harness.bearer))
        .await;

    assert!(
        answer
            .headers
            .contains("content-disposition: attachment; filename=\"weird.txt\""),
        "{}",
        answer.headers
    );
}

#[tokio::test]
async fn api_get_has_download_url() {
    let Some(harness) = harness().await else {
        return;
    };
    let sent = harness
        .new_file("report.bin", "application/octet-stream", &[1; 10])
        .await;
    let note = harness
        .post(
            "/api/v1/add",
            json!({"kind": "note", "project": "none", "title": "n", "body": "b"}),
        )
        .await;
    assert_eq!(note.status, 200, "{}", note.body);
    let note: Value = serde_json::from_str(&note.body).unwrap();

    let file = harness.post("/api/v1/get", json!({"id": sent.id})).await;
    let plain = harness.post("/api/v1/get", json!({"id": note["id"]})).await;

    let file: Value = serde_json::from_str(&file.body).unwrap();
    let plain: Value = serde_json::from_str(&plain.body).unwrap();
    assert_eq!(
        file["download"],
        format!("{PUBLIC}/files/{}/{}", sent.id, sent.version)
    );
    assert!(plain.get("download").is_none());
}
