use crate::config::{Config, ConfigError, Dirs};
use crate::keyring::{StoreError, Token, TokenStore};
use reqwest::blocking::{Client as Http, RequestBuilder};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::time::Duration;
use url::Url;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("{0} is not a valid server URL")]
    BadServer(String),
    #[error("cannot reach the server: {0}")]
    Unreachable(#[source] reqwest::Error),
    #[error("{message}")]
    Refused { message: String },
    #[error("the server sent an answer that cannot be read: {0}")]
    Unreadable(String),
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Client(#[from] ClientError),
}

pub struct Reply {
    body: String,
}

impl Reply {
    pub fn json<T: DeserializeOwned>(&self) -> Result<T, ClientError> {
        serde_json::from_str(&self.body).map_err(|error| ClientError::Unreadable(error.to_string()))
    }

    pub fn text(self) -> String {
        self.body
    }
}

pub struct Client {
    http: Http,
    base: Url,
    token: Token,
}

pub struct Connection {
    pub config: Config,
    pub client: Client,
}

impl Connection {
    pub fn open(
        dirs: &Dirs,
        store: &dyn TokenStore,
        timeout: Duration,
    ) -> Result<Option<Self>, ConnectError> {
        let Some(config) = Config::load(dirs)? else {
            return Ok(None);
        };
        let Some(token) = store.get(&config.server)? else {
            return Ok(None);
        };
        let client = Client::new(&config.server, token, timeout)?;
        Ok(Some(Self { config, client }))
    }
}

impl Client {
    pub fn new(server: &str, token: Token, timeout: Duration) -> Result<Self, ClientError> {
        let base = Url::parse(server).map_err(|_| ClientError::BadServer(server.to_owned()))?;
        let http = Http::builder()
            .timeout(timeout)
            .build()
            .map_err(ClientError::Unreachable)?;
        Ok(Self { http, base, token })
    }

    pub fn get(&self, segments: &[&str], query: &[(&str, &str)]) -> Result<Reply, ClientError> {
        let url = endpoint(&self.base, segments, query)?;
        self.send(self.http.get(url))
    }

    pub fn post(&self, segments: &[&str], body: &Value) -> Result<Reply, ClientError> {
        let url = endpoint(&self.base, segments, &[])?;
        self.send(self.http.post(url).json(body))
    }

    fn send(&self, request: RequestBuilder) -> Result<Reply, ClientError> {
        let response = request
            .bearer_auth(self.token.expose())
            .send()
            .map_err(ClientError::Unreachable)?;
        let status = response.status();
        let body = response.text().map_err(ClientError::Unreachable)?;
        if status.is_success() {
            return Ok(Reply { body });
        }
        Err(ClientError::Refused {
            message: envelope_message(&body).unwrap_or_else(|| status.to_string()),
        })
    }
}

pub fn endpoint(base: &Url, segments: &[&str], query: &[(&str, &str)]) -> Result<Url, ClientError> {
    let mut url = base.clone();
    url.path_segments_mut()
        .map_err(|()| ClientError::BadServer(base.to_string()))?
        .pop_if_empty()
        .extend(segments);
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query);
    }
    Ok(url)
}

fn envelope_message(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    value.get("message")?.as_str().map(str::to_owned)
}
