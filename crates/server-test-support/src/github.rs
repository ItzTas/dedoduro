use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::header::{ACCEPT, AUTHORIZATION, DATE, RETRY_AFTER, USER_AGENT};
use axum::http::{HeaderMap, HeaderName, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use time::macros::datetime;
use tokio::net::TcpListener;
use url::Url;

pub const TOKEN: &str = "github_pat_fake";
pub const REPOSITORY: &str = "owner/diary";
pub const BRANCH: &str = "diary/main";

const API_PATH: &str = "/api/v3";
const API_VERSION: &str = "2026-03-10";
const CLIENT_AGENT: &str = "dedodurod";
const JSON_MEDIA: &str = "application/vnd.github+json";
const RAW_MEDIA: &str = "application/vnd.github.raw+json";
const MAX_REQUEST_BYTES: usize = 150 * 1024 * 1024;
const LIMITED_AT: OffsetDateTime = datetime!(2031-01-01 00:00 UTC);
const LIMITED_AT_HEADER: &str = "Wed, 01 Jan 2031 00:00:00 GMT";

type Files = BTreeMap<String, String>;
type BlobHook = Box<dyn FnOnce() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send>;

#[derive(Debug, Clone)]
pub struct FakeCommit {
    pub message: String,
    pub author_name: String,
    pub author_email: String,
    pub committer_name: String,
    pub committer_email: String,
    pub date: OffsetDateTime,
    pub parent: String,
}

pub struct FakeGitHub {
    address: SocketAddr,
    repository: Arc<Mutex<Repository>>,
}

struct Commit {
    tree: String,
    parent: Option<String>,
    sent: Option<FakeCommit>,
}

#[derive(Clone, Copy)]
enum Limit {
    RetryAfter(u64),
    Exhausted(u64),
    Secondary,
    Broken,
}

#[derive(Default)]
struct Repository {
    blobs: HashMap<String, Vec<u8>>,
    trees: HashMap<String, Files>,
    commits: HashMap<String, Commit>,
    head: Option<String>,
    requests: usize,
    public: bool,
    token_refused: bool,
    forbidden: bool,
    truncated: bool,
    moves_once: bool,
    limit: Option<(usize, Limit)>,
    blob_limit: Option<(usize, Limit)>,
    read_limit: Option<(usize, Limit)>,
    refused_blobs: Option<(usize, StatusCode)>,
    on_blob: Option<BlobHook>,
}

impl FakeGitHub {
    pub async fn start() -> FakeGitHub {
        let mut repository = Repository::default();
        let tree = repository.store_tree(Files::new());
        repository.advance(tree, None);
        let repository = Arc::new(Mutex::new(repository));
        let app = Router::new()
            .fallback(answer)
            .layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES))
            .with_state(repository.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        FakeGitHub {
            address,
            repository,
        }
    }

    pub fn url(&self) -> Url {
        format!("http://{}{API_PATH}", self.address)
            .parse()
            .unwrap()
    }

    pub fn files(&self) -> BTreeMap<String, Vec<u8>> {
        let repository = self.repository();
        repository
            .head_files()
            .into_iter()
            .map(|(path, sha)| (path, repository.blobs[&sha].clone()))
            .collect()
    }

    pub fn commits(&self) -> Vec<FakeCommit> {
        let repository = self.repository();
        let mut commits: Vec<FakeCommit> = repository
            .history()
            .filter_map(|sha| repository.commits[sha].sent.clone())
            .collect();
        commits.reverse();
        commits
    }

    pub fn requests(&self) -> usize {
        self.repository().requests
    }

    pub fn make_public(&self) {
        self.repository().public = true;
    }

    pub fn make_empty(&self) {
        self.repository().head = None;
    }

    pub fn refuse_token(&self) {
        self.repository().token_refused = true;
    }

    pub fn forbid(&self) {
        self.repository().forbidden = true;
    }

    pub fn truncate_listings(&self) {
        self.repository().truncated = true;
    }

    pub fn limit_after(&self, writes: usize, retry_after: u64) {
        self.repository().limit = Some((writes, Limit::RetryAfter(retry_after)));
    }

    pub fn exhaust_after(&self, writes: usize, reset_after: u64) {
        self.repository().limit = Some((writes, Limit::Exhausted(reset_after)));
    }

    pub fn secondary_limit_after(&self, writes: usize) {
        self.repository().limit = Some((writes, Limit::Secondary));
    }

    pub fn limit_blobs_after(&self, uploads: usize, retry_after: u64) {
        self.repository().blob_limit = Some((uploads, Limit::RetryAfter(retry_after)));
    }

    pub fn fail_blobs_after(&self, uploads: usize) {
        self.repository().blob_limit = Some((uploads, Limit::Broken));
    }

    pub fn fail_blob_reads_after(&self, reads: usize) {
        self.repository().read_limit = Some((reads, Limit::Broken));
    }

    pub fn refuse_blobs_above(&self, bytes: usize, status: u16) {
        let status = StatusCode::from_u16(status).unwrap();
        self.repository().refused_blobs = Some((bytes, status));
    }

    pub fn lift_limit(&self) {
        let mut repository = self.repository();
        repository.limit = None;
        repository.blob_limit = None;
        repository.read_limit = None;
        repository.refused_blobs = None;
    }

    pub fn reset_branch(&self) {
        let mut repository = self.repository();
        let head = repository.head.clone().unwrap();
        repository.head = repository.commits[&head].parent.clone();
    }

    pub fn move_ref_once(&self) {
        self.repository().moves_once = true;
    }

    pub fn on_blob<F, Run>(&self, run: F)
    where
        F: FnOnce() -> Run + Send + 'static,
        Run: Future<Output = ()> + Send + 'static,
    {
        self.repository().on_blob = Some(Box::new(move || Box::pin(run())));
    }

    pub fn add_file(&self, path: &str, content: &[u8]) {
        let mut repository = self.repository();
        let blob = repository.store_blob(content.to_vec());
        let mut files = repository.head_files();
        files.insert(path.to_owned(), blob);
        let tree = repository.store_tree(files);
        let parent = repository.head.clone();
        repository.advance(tree, parent);
    }

    fn repository(&self) -> MutexGuard<'_, Repository> {
        self.repository.lock().unwrap()
    }
}

async fn answer(
    State(repository): State<Arc<Mutex<Repository>>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (response, hook) = {
        let mut repository = repository.lock().unwrap();
        repository.requests += 1;
        let response = repository
            .handle(&method, uri.path(), &headers, &body)
            .unwrap_or_else(|refusal| refusal);
        let blob_arrived =
            response.status() == StatusCode::CREATED && uri.path().ends_with("/git/blobs");
        let hook = blob_arrived.then(|| repository.on_blob.take()).flatten();
        (response, hook)
    };
    if let Some(hook) = hook {
        hook().await;
    }
    response
}

fn refuse(status: StatusCode, message: &str) -> Response {
    (status, json!({"message": message}).to_string()).into_response()
}

fn invalid(message: &str) -> Response {
    refuse(StatusCode::UNPROCESSABLE_ENTITY, message)
}

fn not_found() -> Response {
    refuse(StatusCode::NOT_FOUND, "Not Found")
}

fn ok(body: Value) -> Response {
    (StatusCode::OK, body.to_string()).into_response()
}

fn created(sha: &str) -> Response {
    (StatusCode::CREATED, json!({"sha": sha}).to_string()).into_response()
}

fn header(headers: &HeaderMap, name: impl AsRef<str>) -> Option<&str> {
    headers.get(name.as_ref())?.to_str().ok()
}

fn text<'a>(value: &'a Value, field: &str) -> Result<&'a str, Response> {
    value[field]
        .as_str()
        .ok_or_else(|| invalid(&format!("{field} is missing")))
}

fn hex(bytes: impl AsRef<[u8]>) -> String {
    bytes
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn object_id(kind: &str, content: &[u8]) -> String {
    let header = format!("{kind} {}\0", content.len());
    hex(Sha1::new()
        .chain_update(header)
        .chain_update(content)
        .finalize())
}

fn tree_id(files: &Files) -> String {
    object_id("tree", json!(files).to_string().as_bytes())
}

fn folders(files: &Files) -> BTreeMap<&str, Files> {
    let mut folders: BTreeMap<&str, Files> = BTreeMap::new();
    for (path, blob) in files {
        let Some((folder, rest)) = path.split_once('/') else {
            continue;
        };
        folders
            .entry(folder)
            .or_default()
            .insert(rest.to_owned(), blob.clone());
    }
    folders
}

fn limited(limit: Limit) -> Response {
    let mut response = match limit {
        Limit::Exhausted(_) => refuse(StatusCode::FORBIDDEN, "API rate limit exceeded"),
        Limit::Broken => return refuse(StatusCode::INTERNAL_SERVER_ERROR, "Server Error"),
        Limit::RetryAfter(_) | Limit::Secondary => refuse(
            StatusCode::FORBIDDEN,
            "You have exceeded a secondary rate limit.",
        ),
    };
    let headers = response.headers_mut();
    headers.insert(DATE, LIMITED_AT_HEADER.parse().unwrap());
    match limit {
        Limit::RetryAfter(seconds) => {
            headers.insert(RETRY_AFTER, seconds.into());
        }
        Limit::Exhausted(seconds) => {
            let reset = LIMITED_AT.unix_timestamp() as u64 + seconds;
            headers.insert(HeaderName::from_static("x-ratelimit-remaining"), 0.into());
            headers.insert(HeaderName::from_static("x-ratelimit-reset"), reset.into());
        }
        Limit::Secondary | Limit::Broken => {}
    }
    response
}

fn spend(limit: &mut Option<(usize, Limit)>) -> Result<(), Response> {
    let Some((left, limit)) = limit else {
        return Ok(());
    };
    if *left == 0 {
        return Err(limited(*limit));
    }
    *left -= 1;
    Ok(())
}

impl Repository {
    fn handle(
        &mut self,
        method: &Method,
        path: &str,
        headers: &HeaderMap,
        body: &[u8],
    ) -> Result<Response, Response> {
        self.check_headers(headers)?;
        let root = format!("{API_PATH}/repos/{REPOSITORY}");
        let rest = path.strip_prefix(&root).ok_or_else(not_found)?;
        if self.forbidden {
            return Err(refuse(
                StatusCode::FORBIDDEN,
                "Resource not accessible by personal access token",
            ));
        }
        if rest.is_empty() && method == Method::GET {
            return Ok(ok(
                json!({"private": !self.public, "default_branch": BRANCH}),
            ));
        }
        let rest = rest.strip_prefix("/git/").ok_or_else(not_found)?;
        if method != Method::GET {
            spend(&mut self.limit)?;
        }
        if method == Method::POST && rest == "blobs" {
            spend(&mut self.blob_limit)?;
        }
        if method == Method::GET && rest.starts_with("blobs/") {
            spend(&mut self.read_limit)?;
        }
        if self.head.is_none() {
            return Err(refuse(StatusCode::CONFLICT, "Git Repository is empty."));
        }
        let (kind, name) = rest.split_once('/').unwrap_or((rest, ""));
        let sent = || {
            serde_json::from_slice::<Value>(body)
                .map_err(|_| refuse(StatusCode::BAD_REQUEST, "Problems parsing JSON"))
        };
        match (method.as_str(), kind) {
            ("GET", "ref") => self.reference(name),
            ("GET", "commits") => self.commit(name),
            ("GET", "trees") => self.tree(name),
            ("GET", "blobs") => self.blob(name, header(headers, ACCEPT) == Some(RAW_MEDIA)),
            ("POST", "blobs") if name.is_empty() => self.new_blob(&sent()?),
            ("POST", "trees") if name.is_empty() => self.new_tree(&sent()?),
            ("POST", "commits") if name.is_empty() => self.new_commit(&sent()?),
            ("PATCH", "refs") => self.update_ref(name, &sent()?),
            _ => Err(not_found()),
        }
    }

    fn check_headers(&self, headers: &HeaderMap) -> Result<(), Response> {
        let authorized = header(headers, AUTHORIZATION) == Some(&format!("Bearer {TOKEN}"));
        if self.token_refused || !authorized {
            return Err(refuse(StatusCode::UNAUTHORIZED, "Bad credentials"));
        }
        if header(headers, USER_AGENT) != Some(CLIENT_AGENT) {
            return Err(refuse(StatusCode::FORBIDDEN, "Unexpected User-Agent"));
        }
        if header(headers, "x-github-api-version") != Some(API_VERSION) {
            return Err(refuse(StatusCode::BAD_REQUEST, "Unexpected API version"));
        }
        if !matches!(header(headers, ACCEPT), Some(JSON_MEDIA | RAW_MEDIA)) {
            return Err(refuse(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Unexpected Accept",
            ));
        }
        Ok(())
    }

    fn reference(&self, name: &str) -> Result<Response, Response> {
        if name.strip_prefix("heads/") != Some(BRANCH) {
            return Err(not_found());
        }
        Ok(ok(json!({
            "ref": format!("refs/heads/{BRANCH}"),
            "object": {"type": "commit", "sha": self.head},
        })))
    }

    fn commit(&self, sha: &str) -> Result<Response, Response> {
        let commit = self.commits.get(sha).ok_or_else(not_found)?;
        Ok(ok(json!({"sha": sha, "tree": {"sha": commit.tree}})))
    }

    fn tree(&self, sha: &str) -> Result<Response, Response> {
        let files = self.trees.get(sha).ok_or_else(not_found)?;
        let blobs = files.iter().filter(|(path, _)| !path.contains('/')).map(
            |(path, blob)| json!({"path": path, "mode": "100644", "type": "blob", "sha": blob}),
        );
        let trees = folders(files).into_iter().map(|(folder, files)| {
            json!({"path": folder, "mode": "040000", "type": "tree", "sha": tree_id(&files)})
        });
        let entries: Vec<Value> = blobs.chain(trees).collect();
        Ok(ok(
            json!({"sha": sha, "tree": entries, "truncated": self.truncated}),
        ))
    }

    fn blob(&self, sha: &str, raw: bool) -> Result<Response, Response> {
        let content = self.blobs.get(sha).ok_or_else(not_found)?;
        if raw {
            return Ok(content.clone().into_response());
        }
        Ok(ok(
            json!({"sha": sha, "content": STANDARD.encode(content), "encoding": "base64"}),
        ))
    }

    fn new_blob(&mut self, sent: &Value) -> Result<Response, Response> {
        let content = text(sent, "content")?;
        let content = match text(sent, "encoding")? {
            "base64" => STANDARD
                .decode(content)
                .map_err(|_| invalid("content is not base64"))?,
            "utf-8" => content.as_bytes().to_vec(),
            _ => return Err(invalid("unknown encoding")),
        };
        if let Some((bytes, status)) = self.refused_blobs
            && content.len() > bytes
        {
            return Err(refuse(status, "Sorry, your input was too large to process"));
        }
        Ok(created(&self.store_blob(content)))
    }

    fn new_tree(&mut self, sent: &Value) -> Result<Response, Response> {
        let base = text(sent, "base_tree")?;
        let mut files = self
            .trees
            .get(base)
            .cloned()
            .ok_or_else(|| invalid("base_tree is not a valid tree"))?;
        let changes = sent["tree"]
            .as_array()
            .ok_or_else(|| invalid("tree is missing"))?;
        for change in changes {
            self.apply(&mut files, change)?;
        }
        Ok(created(&self.store_tree(files)))
    }

    fn apply(&self, files: &mut Files, change: &Value) -> Result<(), Response> {
        let path = text(change, "path")?;
        if path.split('/').any(|part| matches!(part, "" | "." | "..")) {
            return Err(invalid("path is malformed"));
        }
        if text(change, "mode")? != "100644" || text(change, "type")? != "blob" {
            return Err(invalid("not a file"));
        }
        match change.get("sha") {
            Some(Value::Null) => {
                files
                    .remove(path)
                    .ok_or_else(|| invalid("GitRPC::BadObjectState"))?;
            }
            Some(Value::String(sha)) if self.blobs.contains_key(sha) => {
                files.insert(path.to_owned(), sha.clone());
            }
            _ => return Err(invalid("tree.sha is not a blob")),
        }
        Ok(())
    }

    fn new_commit(&mut self, sent: &Value) -> Result<Response, Response> {
        let tree = text(sent, "tree")?;
        if !self.trees.contains_key(tree) {
            return Err(invalid("Tree SHA does not exist"));
        }
        let parent = match sent["parents"].as_array().map(Vec::as_slice) {
            Some([parent]) => parent.as_str(),
            _ => None,
        };
        let parent = parent
            .filter(|parent| self.commits.contains_key(*parent))
            .ok_or_else(|| invalid("Parent SHA does not exist or is not a commit object"))?;
        let author = &sent["author"];
        let committer = &sent["committer"];
        let date = OffsetDateTime::parse(text(author, "date")?, &Rfc3339)
            .map_err(|_| invalid("author.date is not a date"))?;
        let record = FakeCommit {
            message: text(sent, "message")?.to_owned(),
            author_name: text(author, "name")?.to_owned(),
            author_email: text(author, "email")?.to_owned(),
            committer_name: text(committer, "name")?.to_owned(),
            committer_email: text(committer, "email")?.to_owned(),
            date,
            parent: parent.to_owned(),
        };
        let commit = Commit {
            tree: tree.to_owned(),
            parent: Some(parent.to_owned()),
            sent: Some(record),
        };
        Ok(created(&self.store_commit(commit, sent.to_string())))
    }

    fn update_ref(&mut self, name: &str, sent: &Value) -> Result<Response, Response> {
        if name.strip_prefix("heads/") != Some(BRANCH) {
            return Err(invalid("Reference does not exist"));
        }
        if sent["force"] != Value::Bool(false) {
            return Err(invalid("force must be false"));
        }
        let sha = text(sent, "sha")?;
        if !self.commits.contains_key(sha) {
            return Err(invalid("Object does not exist"));
        }
        if std::mem::take(&mut self.moves_once) {
            let parent = self.head.clone();
            let tree = self.store_tree(self.head_files());
            self.advance(tree, parent);
        }
        let descends = self
            .ancestors(Some(sha))
            .any(|ancestor| Some(ancestor) == self.head.as_deref());
        if !descends {
            return Err(invalid("Update is not a fast forward"));
        }
        self.head = Some(sha.to_owned());
        self.reference(name)
    }

    fn store_blob(&mut self, content: Vec<u8>) -> String {
        let sha = object_id("blob", &content);
        self.blobs.insert(sha.clone(), content);
        sha
    }

    fn store_tree(&mut self, files: Files) -> String {
        for folder in folders(&files).into_values() {
            self.store_tree(folder);
        }
        let sha = tree_id(&files);
        self.trees.insert(sha.clone(), files);
        sha
    }

    fn store_commit(&mut self, commit: Commit, content: String) -> String {
        let sha = object_id("commit", content.as_bytes());
        self.commits.insert(sha.clone(), commit);
        sha
    }

    fn advance(&mut self, tree: String, parent: Option<String>) {
        let content = format!("{tree} {parent:?} {}", self.commits.len());
        let commit = Commit {
            tree,
            parent,
            sent: None,
        };
        self.head = Some(self.store_commit(commit, content));
    }

    fn ancestors<'a>(&'a self, from: Option<&'a str>) -> impl Iterator<Item = &'a str> {
        std::iter::successors(from, |sha| self.commits[*sha].parent.as_deref())
    }

    fn history(&self) -> impl Iterator<Item = &str> {
        self.ancestors(self.head.as_deref())
    }

    fn head_files(&self) -> Files {
        self.head
            .as_ref()
            .map(|sha| self.trees[&self.commits[sha].tree].clone())
            .unwrap_or_default()
    }
}
