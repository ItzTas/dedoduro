pub mod github;

use dedoduro_core::clock::Clock;
use dedoduro_core::migration::migrate;
use dedoduro_core::schedule::TimeZone;
use dedoduro_core::secret::Secret;
use dedoduro_test_support::TestDb;
use dedodurod::admin;
use dedodurod::app::{AppState, router};
use dedodurod::archive::Archive;
use dedodurod::config::OidcConfig;
use dedodurod::serve::serve_then_drain;
use dedodurod::storage::Storage;
use dedodurod::{ClientDocuments, FetchError};
use futures_util::StreamExt;
use futures_util::stream::{self, BoxStream};
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    PutMultipartOptions, PutOptions, PutPayload, PutResult,
};
use sea_orm::{ConnectionTrait, DbBackend, Statement};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fmt;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use time::OffsetDateTime;
use time::macros::datetime;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use url::Url;
use webauthn_authenticator_rs::WebauthnAuthenticator;
use webauthn_authenticator_rs::softpasskey::SoftPasskey;
use webauthn_rs::prelude::{
    CreationChallengeResponse, PublicKeyCredential, RequestChallengeResponse,
};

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
    head: String,
}

impl Answer {
    pub fn parse(text: &str) -> Self {
        let (headers, body) = text.split_once("\r\n\r\n").unwrap();
        let status = headers.split(' ').nth(1).unwrap().parse().unwrap();
        Self {
            status,
            headers: headers.to_ascii_lowercase(),
            body: body.to_owned(),
            head: headers.to_owned(),
        }
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.head
            .lines()
            .filter_map(|line| line.split_once(": "))
            .find(|(found, _)| found.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
    }
}

pub type Advancer = Arc<dyn Fn(i64) + Send + Sync>;

pub const PUBLIC_URL: &str = "https://dedoduro.test";

pub async fn server() -> Option<TestServer> {
    server_at(PUBLIC_URL).await
}

pub async fn server_at(public_url: &str) -> Option<TestServer> {
    start(public_url, |state| state).await
}

pub async fn server_with_storage(storage: Storage) -> Option<TestServer> {
    start(PUBLIC_URL, |state| state.with_storage(Some(storage))).await
}

pub async fn server_in_zone(zone: &str) -> Option<TestServer> {
    let time_zone = TimeZone::get(zone).unwrap();
    start(PUBLIC_URL, |state| state.with_time_zone(time_zone)).await
}

pub async fn server_with_client_documents(
    documents: Arc<dyn ClientDocuments>,
) -> Option<TestServer> {
    start(PUBLIC_URL, |state| state.with_client_documents(documents)).await
}

pub async fn server_with_oidc(oidc: OidcConfig) -> Option<TestServer> {
    server_with_oidc_at(PUBLIC_URL, oidc).await
}

pub async fn server_with_oidc_at(public_url: &str, oidc: OidcConfig) -> Option<TestServer> {
    start(public_url, |state| state.with_oidc(Some(oidc))).await
}

pub async fn server_with_archive(archive: Arc<Archive>) -> Option<TestServer> {
    start(PUBLIC_URL, |state| state.with_archive(Some(archive))).await
}

pub fn storage_unreachable() -> Storage {
    Storage::over(Arc::new(Unreachable {
        inner: InMemory::new(),
        bucket_missing: false,
    }))
}

pub fn storage_without_bucket() -> Storage {
    Storage::over(Arc::new(Unreachable {
        inner: InMemory::new(),
        bucket_missing: true,
    }))
}

pub fn storage_failing_first_delete() -> Storage {
    Storage::over(Arc::new(FailsFirstDelete {
        inner: InMemory::new(),
        failed: AtomicBool::new(false),
    }))
}

async fn start(
    public_url: &str,
    configure: impl FnOnce(AppState) -> AppState,
) -> Option<TestServer> {
    let db = dedoduro_test_support::database().await?;
    migrate(db.connection()).await.unwrap();
    let elapsed = Arc::new(AtomicI64::new(0));
    let clock = fixed_clock(elapsed.clone());
    let state = AppState::new(clock, db.connection().clone(), public_url.parse().unwrap());
    let app = router(configure(state));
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
        let headers: Vec<String> = authorizations
            .iter()
            .map(|value| format!("Authorization: {value}"))
            .collect();
        let headers: Vec<&str> = headers.iter().map(String::as_str).collect();
        self.get_with_headers(path, &headers).await
    }

    pub async fn get_with_headers(&self, path: &str, headers: &[&str]) -> Answer {
        let mut request = format!("GET {path} HTTP/1.1\r\nHost: dedoduro\r\nConnection: close\r\n");
        for header in headers {
            request.push_str(header);
            request.push_str("\r\n");
        }
        request.push_str("\r\n");
        self.send(&request).await
    }

    pub async fn count(&self, sql: &str) -> i64 {
        self.db
            .connection()
            .query_one_raw(Statement::from_string(DbBackend::Postgres, sql))
            .await
            .unwrap()
            .unwrap()
            .try_get_by_index::<i64>(0)
            .unwrap()
    }

    pub async fn post_json(&self, path: &str, body: &Value, headers: &[&str]) -> Answer {
        post_json_at(self.address, path, Some(body), headers).await
    }

    pub async fn post_form(&self, path: &str, pairs: &[(&str, &str)]) -> Answer {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(pairs)
            .finish();
        let request = format!(
            "POST {path} HTTP/1.1\r\nHost: dedoduro\r\nConnection: close\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        send_to(self.address, &request).await
    }

    async fn send(&self, request: &str) -> Answer {
        send_to(self.address, request).await
    }

    pub fn clock(&self) -> Clock {
        fixed_clock(self.elapsed.clone())
    }
}

pub async fn post_json_at(
    address: SocketAddr,
    path: &str,
    body: Option<&Value>,
    headers: &[&str],
) -> Answer {
    let body = body.map(Value::to_string).unwrap_or_default();
    let mut request = format!(
        "POST {path} HTTP/1.1\r\nHost: dedoduro\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        body.len()
    );
    for header in headers {
        request.push_str(header);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    request.push_str(&body);
    send_to(address, &request).await
}

async fn send_to(address: SocketAddr, request: &str) -> Answer {
    let mut stream = TcpStream::connect(address).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut text = String::new();
    stream.read_to_string(&mut text).await.unwrap();
    Answer::parse(&text)
}

pub const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

pub fn json(answer: &Answer) -> Value {
    serde_json::from_str(&answer.body).unwrap_or_else(|_| panic!("not JSON: {}", answer.body))
}

pub async fn registered_client(server: &TestServer, redirect_uri: &str) -> String {
    let answer = server
        .post_json(
            "/oauth/register",
            &json!({"client_name": "Claude Code", "redirect_uris": [redirect_uri]}),
            &[],
        )
        .await;
    assert_eq!(answer.status, 201, "{}", answer.body);
    json(&answer)["client_id"].as_str().unwrap().to_owned()
}

pub fn authorize_path(client_id: &str, changes: &[(&str, Option<&str>)]) -> String {
    let mut params: Vec<(&str, &str)> = vec![
        ("response_type", "code"),
        ("client_id", client_id),
        ("redirect_uri", "http://localhost:49152/callback"),
        ("code_challenge", CHALLENGE),
        ("code_challenge_method", "S256"),
        ("state", "abc"),
        ("scope", "diary"),
    ];
    for (name, value) in changes {
        params.retain(|(existing, _)| existing != name);
        if let Some(value) = value {
            params.push((name, value));
        }
    }
    let query = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(params)
        .finish();
    format!("/oauth/authorize?{query}")
}

pub fn location(answer: &Answer) -> Url {
    answer
        .headers
        .lines()
        .find_map(|line| line.strip_prefix("location: "))
        .unwrap_or_else(|| panic!("no location in {}", answer.headers))
        .parse()
        .unwrap()
}

pub fn parameters(url: &Url) -> HashMap<String, String> {
    url.query_pairs()
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect()
}

pub fn request_id(page: &Answer) -> String {
    let marker = "data-start=\"authorize/";
    let from = page.body.find(marker).unwrap() + marker.len();
    page.body[from..from + 36].to_owned()
}

pub struct FakeDocuments {
    documents: Mutex<HashMap<String, Vec<u8>>>,
    fetches: AtomicUsize,
}

impl FakeDocuments {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            documents: Mutex::new(HashMap::new()),
            fetches: AtomicUsize::new(0),
        })
    }

    pub fn serve(&self, url: &str, body: &Value) {
        self.documents
            .lock()
            .unwrap()
            .insert(url.to_owned(), body.to_string().into_bytes());
    }

    pub fn fetches(&self) -> usize {
        self.fetches.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl ClientDocuments for FakeDocuments {
    async fn fetch(&self, url: &Url) -> Result<Vec<u8>, FetchError> {
        self.fetches.fetch_add(1, Ordering::SeqCst);
        self.documents
            .lock()
            .unwrap()
            .get(url.as_str())
            .cloned()
            .ok_or(FetchError::Status(404))
    }
}

pub type Owner = Arc<Mutex<SoftPasskey>>;

pub fn origin() -> Url {
    PUBLIC_URL.parse().unwrap()
}

pub fn owner() -> Owner {
    Arc::new(Mutex::new(SoftPasskey::new(true)))
}

pub async fn register(server: &TestServer, passkey: &Owner) -> String {
    register_as(server, passkey, "laptop").await.0
}

pub async fn register_as(server: &TestServer, passkey: &Owner, label: &str) -> (String, Answer) {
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
    let start = server
        .post_json("/passkey/register/start", &json!({"code": code}), &[])
        .await;
    assert_eq!(start.status, 200, "{}", start.body);
    let options: CreationChallengeResponse = serde_json::from_str(&start.body).unwrap();
    let credential = passkey
        .lock()
        .unwrap()
        .do_registration(origin(), options)
        .unwrap();
    let finish = server
        .post_json(
            "/passkey/register/finish",
            &json!({"code": code, "label": label, "credential": credential}),
            &[],
        )
        .await;
    assert_eq!(finish.status, 200, "{}", finish.body);
    (code, finish)
}

pub fn sign(passkey: &Owner, start: &Answer) -> PublicKeyCredential {
    assert_eq!(start.status, 200, "{}", start.body);
    let options: RequestChallengeResponse = serde_json::from_str(&start.body).unwrap();
    passkey
        .lock()
        .unwrap()
        .do_authentication(origin(), options)
        .unwrap()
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

#[derive(Debug)]
struct Unreachable {
    inner: InMemory,
    bucket_missing: bool,
}

impl fmt::Display for Unreachable {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Unreachable({})", self.inner)
    }
}

#[async_trait::async_trait]
impl ObjectStore for Unreachable {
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

    async fn get_opts(&self, location: &Path, _: GetOptions) -> object_store::Result<GetResult> {
        if self.bucket_missing {
            return Err(no_such_bucket(location));
        }
        Err(object_store::Error::Generic {
            store: "Unreachable",
            source: "the bucket is unreachable".into(),
        })
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, object_store::Result<Path>>,
    ) -> BoxStream<'static, object_store::Result<Path>> {
        self.inner.delete_stream(locations)
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        if !self.bucket_missing {
            return self.inner.list(prefix);
        }
        let location = Path::default();
        stream::once(async move { Err(no_such_bucket(&location)) }).boxed()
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

fn no_such_bucket(location: &Path) -> object_store::Error {
    object_store::Error::NotFound {
        path: location.to_string(),
        source: "NoSuchBucket".into(),
    }
}
