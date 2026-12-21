use dedoduro_core::clock::Clock;
use dedoduro_core::migration::migrate;
use dedoduro_core::schedule::TimeZone;
use dedoduro_core::secret::Secret;
use dedoduro_test_support::TestDb;
use dedodurod::admin;
use dedodurod::app::{AppState, router};
use dedodurod::serve::serve_then_drain;
use dedodurod::storage::Storage;
use futures_util::StreamExt;
use futures_util::stream::{self, BoxStream};
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    PutMultipartOptions, PutOptions, PutPayload, PutResult,
};
use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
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
    start(public_url, None, TimeZone::default()).await
}

pub async fn server_with_storage(storage: Storage) -> Option<TestServer> {
    start(PUBLIC_URL, Some(storage), TimeZone::default()).await
}

pub async fn server_in_zone(zone: &str) -> Option<TestServer> {
    start(PUBLIC_URL, None, TimeZone::get(zone).unwrap()).await
}

pub fn storage_failing_first_delete() -> Storage {
    Storage::over(Arc::new(FailsFirstDelete {
        inner: InMemory::new(),
        failed: AtomicBool::new(false),
    }))
}

async fn start(
    public_url: &str,
    storage: Option<Storage>,
    time_zone: TimeZone,
) -> Option<TestServer> {
    let db = dedoduro_test_support::database().await?;
    migrate(db.connection()).await.unwrap();
    let elapsed = Arc::new(AtomicI64::new(0));
    let clock = fixed_clock(elapsed.clone());
    let app = router(
        AppState::new(clock, db.connection().clone(), public_url.parse().unwrap())
            .with_time_zone(time_zone)
            .with_storage(storage),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    Some(TestServer {
        db,
        address,
        elapsed,
    })
}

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
    let finished = tokio::spawn(serve_then_drain(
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

#[derive(Debug)]
struct FailsFirstDelete {
    inner: InMemory,
    failed: AtomicBool,
}

impl fmt::Display for FailsFirstDelete {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "FailsFirstDelete({})", self.inner)
    }
}

#[async_trait::async_trait]
impl ObjectStore for FailsFirstDelete {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        options: PutOptions,
    ) -> object_store::Result<PutResult> {
        self.inner.put_opts(location, payload, options).await
    }

    async fn put_multipart_opts(
        &self,
        location: &Path,
        options: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(location, options).await
    }

    async fn get_opts(
        &self,
        location: &Path,
        options: GetOptions,
    ) -> object_store::Result<GetResult> {
        self.inner.get_opts(location, options).await
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, object_store::Result<Path>>,
    ) -> BoxStream<'static, object_store::Result<Path>> {
        if self.failed.swap(true, Ordering::SeqCst) {
            return self.inner.delete_stream(locations);
        }
        stream::once(async {
            Err(object_store::Error::Generic {
                store: "FailsFirstDelete",
                source: "the bucket is unreachable".into(),
            })
        })
        .boxed()
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> object_store::Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &Path,
        to: &Path,
        options: CopyOptions,
    ) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}
