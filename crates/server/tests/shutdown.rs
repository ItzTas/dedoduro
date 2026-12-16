use dedodurod_test_support::{TestServer, stoppable_server};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const DRAIN: Duration = Duration::from_secs(10);

async fn read_headers(stream: &mut TcpStream) -> String {
    let mut text = Vec::new();
    let mut byte = [0_u8; 1];
    while !text.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).await.unwrap();
        text.push(byte[0]);
    }
    String::from_utf8(text).unwrap().to_ascii_lowercase()
}

async fn post(server: &TestServer, token: &str, session: Option<&str>, body: &str) -> TcpStream {
    let session = session
        .map(|id| format!("Mcp-Session-Id: {id}\r\nMcp-Protocol-Version: 2025-11-25\r\n"))
        .unwrap_or_default();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\n{session}Content-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(server.address).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    stream
}

#[tokio::test]
async fn shutdown_ends_an_open_mcp_stream_without_waiting_for_the_drain_limit() {
    let Some(running) = stoppable_server(DRAIN).await else {
        return;
    };
    let server = &running.server;
    let token = server.token("shutdown").await;
    let token = token.expose();

    let initialize = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"shutdown","version":"1"}}}"#;
    let mut first = post(server, token, None, initialize).await;
    let headers = read_headers(&mut first).await;
    let session = headers
        .lines()
        .find_map(|line| line.strip_prefix("mcp-session-id: "))
        .unwrap()
        .to_owned();
    drop(first);
    let initialized = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
    let mut accepted = post(server, token, Some(&session), initialized).await;
    assert!(
        read_headers(&mut accepted)
            .await
            .starts_with("http/1.1 202")
    );

    let request = format!(
        "GET /mcp HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nMcp-Session-Id: {session}\r\nMcp-Protocol-Version: 2025-11-25\r\nAccept: text/event-stream\r\n\r\n"
    );
    let mut stream = TcpStream::connect(server.address).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let headers = read_headers(&mut stream).await;
    assert!(headers.starts_with("http/1.1 200"), "{headers}");
    assert!(headers.contains("text/event-stream"), "{headers}");

    let stopped_at = Instant::now();
    running.stop.send(()).unwrap();
    let result = tokio::time::timeout(DRAIN, running.finished)
        .await
        .expect("the server did not stop")
        .unwrap();

    assert!(result.is_ok());
    assert!(
        stopped_at.elapsed() < Duration::from_secs(3),
        "took {:?}",
        stopped_at.elapsed()
    );
}
