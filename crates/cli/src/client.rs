use crate::config::{Config, ConfigError, Dirs};
use crate::keyring::{SharedStore, StoreError, Token};
use reqwest::blocking::{Client as Http, RequestBuilder};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use url::Url;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("{0} is not a valid server URL")]
    BadServer(String),
    #[error("cannot reach the server: {0}")]
    Unreachable(#[source] reqwest::Error),
    #[error("{message}")]
    Refused {
        status: u16,
        code: String,
        message: String,
    },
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
    #[error("the stored token was not read within the time limit")]
    Timeout,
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
        store: &SharedStore,
        timeout: Duration,
    ) -> Result<Option<Self>, ConnectError> {
        let Some(config) = Config::load(dirs)? else {
            return Ok(None);
        };
        Self::with_config(config, store, timeout)
    }

    pub fn with_config(
        config: Config,
        store: &SharedStore,
        timeout: Duration,
    ) -> Result<Option<Self>, ConnectError> {
        let started = Instant::now();
        let Some(token) = read_token(store, &config.server, timeout)? else {
            return Ok(None);
        };
        let client = Client::new(
            &config.server,
            token,
            timeout.saturating_sub(started.elapsed()),
        )?;
        Ok(Some(Self { config, client }))
    }
}

fn read_token(
    store: &SharedStore,
    server: &str,
    timeout: Duration,
) -> Result<Option<Token>, ConnectError> {
    let (sender, receiver) = mpsc::channel();
    let store = SharedStore::clone(store);
    let server = server.to_owned();
    thread::spawn(move || {
        let _ = sender.send(store.get(&server));
    });
    receiver
        .recv_timeout(timeout)
        .map_err(|_| ConnectError::Timeout)?
        .map_err(ConnectError::from)
}

impl Client {
    pub fn new(server: &str, token: Token, timeout: Duration) -> Result<Self, ClientError> {
        let base = Url::parse(server).map_err(|_| ClientError::BadServer(server.to_owned()))?;
        let http = Http::builder()
            .connect_timeout(timeout)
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

    pub fn post_within(
        &self,
        segments: &[&str],
        body: &Value,
        timeout: Duration,
    ) -> Result<Reply, ClientError> {
        let url = endpoint(&self.base, segments, &[])?;
        self.send(self.http.post(url).json(body).timeout(timeout))
    }

    pub fn put_to(&self, url: &str, body: Vec<u8>) -> Result<Reply, ClientError> {
        let url = Url::parse(url).map_err(|_| {
            ClientError::Unreadable("the upload address is not a valid URL".to_owned())
        })?;
        read(self.http.put(url).body(body)).map_err(|error| match error {
            ClientError::Unreachable(error) => ClientError::Unreachable(error.without_url()),
            other => other,
        })
    }

    fn send(&self, request: RequestBuilder) -> Result<Reply, ClientError> {
        read(request.bearer_auth(self.token.expose()))
    }
}

fn read(request: RequestBuilder) -> Result<Reply, ClientError> {
    let response = request.send().map_err(ClientError::Unreachable)?;
    let status = response.status();
    let body = response.text().map_err(ClientError::Unreachable)?;
    if status.is_success() {
        return Ok(Reply { body });
    }
    let envelope: Value = serde_json::from_str(&body).unwrap_or_default();
    let field = |name: &str| envelope.get(name).and_then(Value::as_str);
    Err(ClientError::Refused {
        status: status.as_u16(),
        code: field("error").unwrap_or_default().to_owned(),
        message: field("message").map_or_else(|| status.to_string(), str::to_owned),
    })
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn failed_upload_does_not_show_its_address() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let token = Token::new("ddr_token".to_owned());
        let client = Client::new("http://127.0.0.1:1", token, Duration::from_secs(5)).unwrap();

        let refused = client.put_to(
            &format!("http://{address}/upload/u1?token=once"),
            Vec::new(),
        );

        let error = refused.err().unwrap();
        assert!(matches!(error, ClientError::Unreachable(_)), "{error}");
        let shown = format!("{:#}", anyhow::Error::from(error));
        assert!(!shown.contains("once"), "{shown}");
        assert!(!shown.contains("/upload/"), "{shown}");
    }
}
