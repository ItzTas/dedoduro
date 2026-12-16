#![allow(dead_code)]

use dedoduro_core::clock::Clock;
use dedoduro_core::migration::migrate;
use dedoduro_core::secret::Secret;
use dedoduro_test_support::TestDb;
use dedodurod::admin;
use dedodurod::app::{AppState, router};
use dedodurod::serve::serve;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;
use time::OffsetDateTime;
use time::macros::datetime;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

const START: OffsetDateTime = datetime!(2026-12-15 10:00 UTC);

pub struct TestServer {
    pub db: TestDb,
    pub address: SocketAddr,
    elapsed: Arc<AtomicI64>,
}

pub struct Answer {
    pub status: u16,
    pub headers: String,
    pub body: String,
}

pub type Advancer = Arc<dyn Fn(i64) + Send + Sync>;

pub const PUBLIC_URL: &str = "https://dedoduro.test";

pub async fn server() -> Option<TestServer> {
    server_at(PUBLIC_URL).await
}

pub async fn server_at(public_url: &str) -> Option<TestServer> {
    let db = dedoduro_test_support::database().await?;
    migrate(db.connection()).await.unwrap();
    let elapsed = Arc::new(AtomicI64::new(0));
    let clock = fixed_clock(elapsed.clone());
    let app = router(AppState::new(
        clock,
        db.connection().clone(),
        public_url.parse().unwrap(),
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    Some(TestServer {
        db,
        address,
        elapsed,
    })
}

/// A server run through `dedodurod::serve::serve`: send on the channel to stop it.
pub struct StoppableServer {
    pub server: TestServer,
    pub stop: oneshot::Sender<()>,
    pub finished: JoinHandle<std::io::Result<()>>,
}

pub async fn stoppable_server(drain: Duration) -> Option<StoppableServer> {
    let db = dedoduro_test_support::database().await?;
    migrate(db.connection()).await.unwrap();
    let elapsed = Arc::new(AtomicI64::new(0));
    let state = AppState::new(
        fixed_clock(elapsed.clone()),
        db.connection().clone(),
        PUBLIC_URL.parse().unwrap(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let finished = tokio::spawn(serve(
        listener,
        state,
        async move {
            stopped.await.ok();
        },
        drain,
    ));
    Some(StoppableServer {
        server: TestServer {
            db,
            address,
            elapsed,
        },
        stop,
        finished,
    })
}

fn fixed_clock(elapsed: Arc<AtomicI64>) -> Clock {
    Arc::new(move || START + time::Duration::seconds(elapsed.load(Ordering::SeqCst)))
}

impl TestServer {
    pub fn now(&self) -> OffsetDateTime {
        fixed_clock(self.elapsed.clone())()
    }

    pub fn advance(&self, seconds: i64) {
        self.elapsed.fetch_add(seconds, Ordering::SeqCst);
    }

    pub fn advancer(&self) -> Advancer {
        let elapsed = self.elapsed.clone();
        Arc::new(move |seconds| {
            elapsed.fetch_add(seconds, Ordering::SeqCst);
        })
    }

    pub async fn token(&self, label: &str) -> Secret {
        admin::create_token(self.db.connection(), &self.clock(), label)
            .await
            .unwrap()
    }

    pub async fn revoke(&self, label: &str) {
        admin::revoke_token(self.db.connection(), &self.clock(), label)
            .await
            .unwrap();
    }

    pub async fn get(&self, path: &str, authorization: Option<&str>) -> Answer {
        let values: Vec<&str> = authorization.into_iter().collect();
        self.get_with(path, &values).await
    }

    pub async fn get_with(&self, path: &str, authorizations: &[&str]) -> Answer {
        let mut request = format!("GET {path} HTTP/1.1\r\nHost: dedoduro\r\nConnection: close\r\n");
        for value in authorizations {
            request.push_str(&format!("Authorization: {value}\r\n"));
        }
        request.push_str("\r\n");
        self.send(&request).await
    }

    async fn send(&self, request: &str) -> Answer {
        let mut stream = TcpStream::connect(self.address).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut text = String::new();
        stream.read_to_string(&mut text).await.unwrap();
        parse(&text)
    }

    pub fn clock(&self) -> Clock {
        fixed_clock(self.elapsed.clone())
    }
}

fn parse(text: &str) -> Answer {
    let (headers, body) = text.split_once("\r\n\r\n").unwrap();
    let status = headers.split(' ').nth(1).unwrap().parse().unwrap();
    Answer {
        status,
        headers: headers.to_ascii_lowercase(),
        body: body.to_owned(),
    }
}
