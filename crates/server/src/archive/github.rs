use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use dedoduro_core::secret::Secret;
use reqwest::header::{ACCEPT, HeaderMap, HeaderValue, RETRY_AFTER};
use reqwest::{Method, RequestBuilder, Response, StatusCode, redirect};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use thiserror::Error;
use time::format_description::well_known::Rfc2822;
use time::{OffsetDateTime, UtcOffset};
use url::Url;

pub const MUTATION_PAUSE: Duration = Duration::from_secs(1);
const HTTP_TIMEOUT: Duration = Duration::from_secs(60);
const BLOB_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const LEAST_WAIT: Duration = Duration::from_secs(60);
const SHORTEST_WAIT: Duration = Duration::from_secs(1);
const LONGEST_WAIT: Duration = Duration::from_secs(60 * 60);
const API_VERSION: &str = "2026-03-10";
const USER_AGENT: &str = "dedodurod";
const JSON_MEDIA: &str = "application/vnd.github+json";
const RAW_MEDIA: &str = "application/vnd.github.raw+json";
const MAX_JSON_BYTES: usize = 64 * 1024 * 1024;
const MAX_BLOB_BYTES: usize = 100 * 1024 * 1024;
const MAX_ERROR_BYTES: usize = 64 * 1024;
const COMMIT_MESSAGE: &str = "sync";
const AUTHOR: Person = Person {
    name: "dedoduro",
    email: "dedoduro@localhost",
};

#[derive(Debug, Error)]
pub enum GitHubError {
    #[error("the repository is not private")]
    NotPrivate,
    #[error("the repository has no commit yet; create it with a README")]
    Empty,
    #[error("GitHub refused the token or the repository ({status})")]
    Refused { status: u16 },
    #[error("GitHub asked to wait {} seconds", wait.as_secs())]
    RateLimited { wait: Duration },
    #[error("the branch moved while the archive was being written")]
    Moved,
    #[error("the repository has too many files to list")]
    TooManyFiles,
    #[error("the repository has no commit with that id")]
    UnknownCommit,
    #[error("GitHub answered with status {0}")]
    Status(u16),
    #[error("GitHub refused the file ({status})")]
    FileRefused { status: u16 },
    #[error("cannot talk to GitHub")]
    Http(#[source] reqwest::Error),
    #[error("cannot read GitHub's answer")]
    Answer,
}

impl From<reqwest::Error> for GitHubError {
    fn from(error: reqwest::Error) -> Self {
        Self::Http(error.without_url())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    pub branch: String,
    pub commit: String,
    pub tree: String,
}

#[derive(Debug, Clone)]
pub struct Change {
    pub path: String,
    pub blob: Option<String>,
}

pub struct GitHub {
    http: reqwest::Client,
    api: Url,
    repository: String,
    token: Secret,
    pause: Duration,
    written: AtomicBool,
}

impl GitHub {
    pub fn new(
        api: Url,
        repository: String,
        token: Secret,
        pause: Duration,
    ) -> Result<GitHub, reqwest::Error> {
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static(JSON_MEDIA));
        headers.insert(
            "x-github-api-version",
            HeaderValue::from_static(API_VERSION),
        );
        let http = reqwest::Client::builder()
            .timeout(HTTP_TIMEOUT)
            .redirect(redirect::Policy::none())
            .no_proxy()
            .user_agent(USER_AGENT)
            .default_headers(headers)
            .build()?;
        Ok(GitHub {
            http,
            api,
            repository,
            token,
            pause,
            written: AtomicBool::new(false),
        })
    }

    pub async fn head(&self) -> Result<Head, GitHubError> {
        let branch = self.default_branch().await?;
        let mut segments = vec!["git", "ref", "heads"];
        segments.extend(branch_segments(&branch)?);
        let reference: Reference = self.get(&segments).await.map_err(empty_repository)?;
        self.commit_on(branch, &reference.object.sha.0).await
    }

    pub async fn at(&self, commit: &str) -> Result<Head, GitHubError> {
        let branch = self.default_branch().await?;
        self.commit_on(branch, commit).await.map_err(unknown_commit)
    }

    pub async fn files(&self, head: &Head) -> Result<BTreeMap<String, String>, GitHubError> {
        let mut files = BTreeMap::new();
        for folder in self.listing(&head.tree).await? {
            if folder.kind != "tree" || !matches!(folder.path.as_str(), "records" | "files") {
                continue;
            }
            let blobs = self.listing(&folder.sha.0).await?;
            files.extend(
                blobs
                    .into_iter()
                    .filter(|entry| entry.kind == "blob")
                    .map(|entry| (format!("{}/{}", folder.path, entry.path), entry.sha.0)),
            );
        }
        Ok(files)
    }

    pub async fn put(&self, content: &[u8]) -> Result<String, GitHubError> {
        let blob = NewBlob {
            content: STANDARD.encode(content),
            encoding: "base64",
        };
        let created: Object = self
            .write(Method::POST, &["git", "blobs"], &blob)
            .await
            .map_err(refused_file)?;
        Ok(created.sha.0)
    }

    pub async fn read(&self, sha: &str) -> Result<Vec<u8>, GitHubError> {
        let request = self
            .request(Method::GET, &["git", "blobs", sha])
            .header(ACCEPT, RAW_MEDIA);
        let response = self.send(request).await?;
        limited_body(response, MAX_BLOB_BYTES).await
    }

    pub async fn commit(
        &self,
        head: &Head,
        changes: &[Change],
        at: OffsetDateTime,
    ) -> Result<Head, GitHubError> {
        let tree = NewTree {
            base_tree: &head.tree,
            tree: changes.iter().map(TreeChange::from).collect(),
        };
        let tree: Object = self.write(Method::POST, &["git", "trees"], &tree).await?;
        let signature = Signature {
            person: AUTHOR,
            date: at.to_offset(UtcOffset::UTC).truncate_to_second(),
        };
        let commit = NewCommit {
            message: COMMIT_MESSAGE,
            tree: &tree.sha.0,
            parents: [&head.commit],
            author: &signature,
            committer: &signature,
        };
        let commit: Object = self
            .write(Method::POST, &["git", "commits"], &commit)
            .await?;
        let mut segments = vec!["git", "refs", "heads"];
        segments.extend(branch_segments(&head.branch)?);
        let update = NewRef {
            sha: &commit.sha.0,
            force: false,
        };
        let _: Reference = self.write(Method::PATCH, &segments, &update).await?;
        Ok(Head {
            branch: head.branch.clone(),
            commit: commit.sha.0,
            tree: tree.sha.0,
        })
    }

    async fn default_branch(&self) -> Result<String, GitHubError> {
        let repository: Repository = self.get(&[]).await?;
        if !repository.private {
            return Err(GitHubError::NotPrivate);
        }
        Ok(repository.default_branch)
    }

    async fn commit_on(&self, branch: String, commit: &str) -> Result<Head, GitHubError> {
        let found: Commit = self
            .get(&["git", "commits", commit])
            .await
            .map_err(empty_repository)?;
        Ok(Head {
            branch,
            commit: found.sha.0,
            tree: found.tree.sha.0,
        })
    }

    async fn listing(&self, tree: &str) -> Result<Vec<Entry>, GitHubError> {
        let listing: Listing = self.get(&["git", "trees", tree]).await?;
        if listing.truncated {
            return Err(GitHubError::TooManyFiles);
        }
        Ok(listing.tree)
    }

    async fn get<T: DeserializeOwned>(&self, segments: &[&str]) -> Result<T, GitHubError> {
        let response = self.send(self.request(Method::GET, segments)).await?;
        json(response).await
    }

    async fn write<T: DeserializeOwned>(
        &self,
        method: Method,
        segments: &[&str],
        body: &impl Serialize,
    ) -> Result<T, GitHubError> {
        self.pace().await;
        let request = self.request(method, segments).json(body);
        json(self.send(request).await?).await
    }

    async fn pace(&self) {
        if self.written.swap(true, Ordering::SeqCst) {
            tokio::time::sleep(self.pause).await;
        }
    }

    fn request(&self, method: Method, segments: &[&str]) -> RequestBuilder {
        let timeout = match segments {
            ["git", "blobs", ..] => BLOB_TIMEOUT,
            _ => HTTP_TIMEOUT,
        };
        self.http
            .request(method, self.address(segments))
            .timeout(timeout)
            .bearer_auth(self.token.expose())
    }

    fn address(&self, segments: &[&str]) -> Url {
        let mut address = self.api.clone();
        if let Ok(mut path) = address.path_segments_mut() {
            path.pop_if_empty()
                .push("repos")
                .extend(self.repository.split('/'))
                .extend(segments);
        }
        address
    }

    async fn send(&self, request: RequestBuilder) -> Result<Response, GitHubError> {
        let response = request.send().await?;
        if response.status().is_success() {
            return Ok(response);
        }
        Err(refusal(response).await)
    }
}

async fn json<T: DeserializeOwned>(response: Response) -> Result<T, GitHubError> {
    let body = limited_body(response, MAX_JSON_BYTES).await?;
    serde_json::from_slice(&body).map_err(|_| GitHubError::Answer)
}

async fn limited_body(mut response: Response, limit: usize) -> Result<Vec<u8>, GitHubError> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > limit - body.len() {
            return Err(GitHubError::Answer);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

async fn refusal(response: Response) -> GitHubError {
    let status = response.status();
    let headers = response.headers().clone();
    let message = error_message(response).await;
    let may_be_a_limit = matches!(
        status,
        StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS
    );
    if may_be_a_limit && let Some(wait) = rate_limit_wait(status, &headers, &message) {
        let wait = wait.clamp(SHORTEST_WAIT, LONGEST_WAIT);
        return GitHubError::RateLimited { wait };
    }
    let status = status.as_u16();
    match status {
        401 | 403 | 404 => GitHubError::Refused { status },
        422 if message.contains("not a fast forward") => GitHubError::Moved,
        _ => GitHubError::Status(status),
    }
}

async fn error_message(response: Response) -> String {
    let Ok(body) = limited_body(response, MAX_ERROR_BYTES).await else {
        return String::new();
    };
    serde_json::from_slice::<Failure>(&body)
        .map(|failure| failure.message.to_ascii_lowercase())
        .unwrap_or_default()
}

fn rate_limit_wait(status: StatusCode, headers: &HeaderMap, message: &str) -> Option<Duration> {
    if let Some(seconds) = number(headers, RETRY_AFTER.as_str()) {
        return Some(Duration::from_secs(seconds));
    }
    if number(headers, "x-ratelimit-remaining") == Some(0) {
        return Some(until_reset(headers).unwrap_or(LEAST_WAIT));
    }
    let limited =
        status == StatusCode::TOO_MANY_REQUESTS || message.contains("secondary rate limit");
    limited.then_some(LEAST_WAIT)
}

fn until_reset(headers: &HeaderMap) -> Option<Duration> {
    let reset = number(headers, "x-ratelimit-reset")?;
    let date = headers.get(reqwest::header::DATE)?.to_str().ok()?;
    let answered = OffsetDateTime::parse(date, &Rfc2822).ok()?;
    let answered = u64::try_from(answered.unix_timestamp()).ok()?;
    Some(Duration::from_secs(reset.saturating_sub(answered)))
}

fn number(headers: &HeaderMap, name: &str) -> Option<u64> {
    headers.get(name)?.to_str().ok()?.parse().ok()
}

fn empty_repository(error: GitHubError) -> GitHubError {
    match error {
        GitHubError::Status(409) => GitHubError::Empty,
        other => other,
    }
}

fn refused_file(error: GitHubError) -> GitHubError {
    match error {
        GitHubError::Status(status @ (413 | 422)) => GitHubError::FileRefused { status },
        other => other,
    }
}

fn unknown_commit(error: GitHubError) -> GitHubError {
    match error {
        GitHubError::Refused { status: 404 } => GitHubError::UnknownCommit,
        other => other,
    }
}

pub(super) fn is_object_id(id: &str) -> bool {
    matches!(id.len(), 40 | 64) && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn branch_segments(branch: &str) -> Result<Vec<&str>, GitHubError> {
    let segments: Vec<&str> = branch.split('/').collect();
    if segments
        .iter()
        .any(|segment| matches!(*segment, "" | "." | ".."))
    {
        return Err(GitHubError::Answer);
    }
    Ok(segments)
}

#[derive(Deserialize)]
#[serde(try_from = "String")]
struct Sha(String);

impl TryFrom<String> for Sha {
    type Error = &'static str;

    fn try_from(sha: String) -> Result<Self, Self::Error> {
        if !is_object_id(&sha) {
            return Err("not an object id");
        }
        Ok(Self(sha))
    }
}

#[derive(Deserialize)]
struct Failure {
    message: String,
}

#[derive(Deserialize)]
struct Repository {
    private: bool,
    default_branch: String,
}

#[derive(Deserialize)]
struct Reference {
    object: Object,
}

#[derive(Deserialize)]
struct Object {
    sha: Sha,
}

#[derive(Deserialize)]
struct Commit {
    sha: Sha,
    tree: Object,
}

#[derive(Deserialize)]
struct Listing {
    tree: Vec<Entry>,
    truncated: bool,
}

#[derive(Deserialize)]
struct Entry {
    path: String,
    #[serde(rename = "type")]
    kind: String,
    sha: Sha,
}

#[derive(Serialize)]
struct NewBlob {
    content: String,
    encoding: &'static str,
}

#[derive(Serialize)]
struct NewTree<'a> {
    base_tree: &'a str,
    tree: Vec<TreeChange<'a>>,
}

#[derive(Serialize)]
struct TreeChange<'a> {
    path: &'a str,
    mode: &'static str,
    #[serde(rename = "type")]
    kind: &'static str,
    sha: Option<&'a str>,
}

impl<'a> From<&'a Change> for TreeChange<'a> {
    fn from(change: &'a Change) -> Self {
        Self {
            path: &change.path,
            mode: "100644",
            kind: "blob",
            sha: change.blob.as_deref(),
        }
    }
}

#[derive(Serialize)]
struct NewCommit<'a> {
    message: &'static str,
    tree: &'a str,
    parents: [&'a str; 1],
    author: &'a Signature,
    committer: &'a Signature,
}

#[derive(Serialize)]
struct Signature {
    #[serde(flatten)]
    person: Person,
    #[serde(with = "time::serde::rfc3339")]
    date: OffsetDateTime,
}

#[derive(Clone, Copy, Serialize)]
struct Person {
    name: &'static str,
    email: &'static str,
}

#[derive(Serialize)]
struct NewRef<'a> {
    sha: &'a str,
    force: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http;
    use tokio::time::Instant;

    fn github(api: &str, pause: Duration) -> GitHub {
        GitHub::new(
            api.parse().unwrap(),
            "owner/diary".to_owned(),
            Secret::new("github_pat_fake".to_owned()),
            pause,
        )
        .unwrap()
    }

    #[test]
    fn addresses_keep_the_base_path_and_encode_each_segment() {
        for (api, expected) in [
            (
                "https://api.github.test",
                "https://api.github.test/repos/owner/diary",
            ),
            (
                "https://github.test/api/v3",
                "https://github.test/api/v3/repos/owner/diary",
            ),
            (
                "https://github.test/api/v3/",
                "https://github.test/api/v3/repos/owner/diary",
            ),
        ] {
            let github = github(api, Duration::ZERO);

            assert_eq!(github.address(&[]).as_str(), expected);
            assert_eq!(
                github.address(&["git", "a/b?c#d%e"]).as_str(),
                format!("{expected}/git/a%2Fb%3Fc%23d%25e")
            );
        }
    }

    #[test]
    fn branch_names_are_several_segments_that_cannot_climb() {
        assert_eq!(branch_segments("diary/main").unwrap(), ["diary", "main"]);
        for odd in ["", "..", "a/../b", "a/./b", "a//b", "/a", "a/"] {
            assert!(
                matches!(branch_segments(odd), Err(GitHubError::Answer)),
                "{odd}"
            );
        }
    }

    #[test]
    fn object_ids_are_full_hexadecimal() {
        for odd in ["", "..", "abc", &"g".repeat(40), &"a".repeat(41)] {
            assert!(Sha::try_from(odd.to_owned()).is_err(), "{odd}");
        }
        assert!(Sha::try_from("0a".repeat(20)).is_ok());
    }

    #[test]
    fn too_many_requests_without_headers_asks_for_a_minute() {
        let wait = rate_limit_wait(StatusCode::TOO_MANY_REQUESTS, &HeaderMap::new(), "");

        assert_eq!(wait, Some(Duration::from_secs(60)));
    }

    #[test]
    fn requests_that_carry_a_file_have_ten_minutes() {
        let github = github("https://api.github.test", Duration::ZERO);
        let timeout = |method, segments: &[&str]| {
            github
                .request(method, segments)
                .build()
                .unwrap()
                .timeout()
                .copied()
        };
        let long = Some(Duration::from_secs(10 * 60));
        let short = Some(Duration::from_secs(60));

        assert_eq!(timeout(Method::POST, &["git", "blobs"]), long);
        assert_eq!(timeout(Method::GET, &["git", "blobs", "0a"]), long);
        assert_eq!(timeout(Method::POST, &["git", "trees"]), short);
        assert_eq!(timeout(Method::GET, &[]), short);
    }

    #[tokio::test]
    async fn answers_larger_than_the_limit_are_not_read() {
        let answer = || Response::from(http::Response::new("12345"));

        assert_eq!(limited_body(answer(), 5).await.unwrap(), b"12345");
        assert!(matches!(
            limited_body(answer(), 4).await,
            Err(GitHubError::Answer)
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn writes_after_the_first_wait_for_the_pause() {
        let github = github("https://api.github.test", MUTATION_PAUSE);
        let start = Instant::now();

        github.pace().await;
        assert_eq!(start.elapsed(), Duration::ZERO);
        github.pace().await;
        assert_eq!(start.elapsed(), MUTATION_PAUSE);
    }
}
