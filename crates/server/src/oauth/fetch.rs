use futures_util::{Stream, StreamExt};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;
use thiserror::Error;
use url::{Host, Url};

const FETCH_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_DOCUMENT_BYTES: usize = 64 * 1024;

#[derive(Debug, Error)]
pub enum FetchError {
    #[error("the client id must be an https URL")]
    NotHttps,
    #[error("the client id must not use an IP address")]
    IpLiteral,
    #[error("the client id host has no public address")]
    Resolve(#[source] std::io::Error),
    #[error("the client id host has no public address")]
    PrivateAddress(IpAddr),
    #[error("the client document did not arrive within 5 seconds")]
    Timeout,
    #[error("the client document answered with status {0}")]
    Status(u16),
    #[error("the client document redirects")]
    Redirect,
    #[error("the client document is larger than 64 KiB")]
    TooLarge,
    #[error("cannot fetch the client document")]
    Http(#[from] reqwest::Error),
}

#[async_trait::async_trait]
pub trait ClientDocuments: Send + Sync {
    async fn fetch(&self, url: &Url) -> Result<Vec<u8>, FetchError>;
}

pub(crate) struct HttpDocuments;

#[async_trait::async_trait]
impl ClientDocuments for HttpDocuments {
    async fn fetch(&self, url: &Url) -> Result<Vec<u8>, FetchError> {
        tokio::time::timeout(FETCH_TIMEOUT, download(url))
            .await
            .map_err(|_| FetchError::Timeout)?
    }
}

async fn download(url: &Url) -> Result<Vec<u8>, FetchError> {
    if url.scheme() != "https" {
        return Err(FetchError::NotHttps);
    }
    let host = match url.host() {
        Some(Host::Domain(host)) => host,
        _ => return Err(FetchError::IpLiteral),
    };
    let port = url.port_or_known_default().unwrap_or(443);
    let addresses: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|error| {
            tracing::warn!(%host, %error, "cannot resolve a client document host");
            FetchError::Resolve(error)
        })?
        .collect();
    if let Some(private) = addresses
        .iter()
        .find(|address| !public_address(address.ip()))
    {
        tracing::warn!(%host, address = %private.ip(), "a client document host resolves to a non-public address");
        return Err(FetchError::PrivateAddress(private.ip()));
    }
    let Some(pinned) = addresses.first() else {
        return Err(FetchError::Resolve(std::io::Error::other(
            "no address found",
        )));
    };
    let client = reqwest::Client::builder()
        .resolve(host, *pinned)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let response = client
        .get(url.clone())
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await?;
    let status = response.status();
    if status.is_redirection() {
        return Err(FetchError::Redirect);
    }
    if !status.is_success() {
        return Err(FetchError::Status(status.as_u16()));
    }
    read_body(response).await
}

pub(super) async fn read_body(response: reqwest::Response) -> Result<Vec<u8>, FetchError> {
    let chunks = futures_util::stream::unfold(response, |mut response| async move {
        match response.chunk().await {
            Ok(Some(chunk)) => Some((Ok(chunk), response)),
            Ok(None) => None,
            Err(error) => Some((Err(error), response)),
        }
    });
    read_limited(Box::pin(chunks)).await
}

async fn read_limited<B, E>(
    mut chunks: impl Stream<Item = Result<B, E>> + Unpin,
) -> Result<Vec<u8>, FetchError>
where
    B: AsRef<[u8]>,
    FetchError: From<E>,
{
    let mut body = Vec::new();
    while let Some(chunk) = chunks.next().await {
        body.extend_from_slice(chunk?.as_ref());
        if body.len() > MAX_DOCUMENT_BYTES {
            return Err(FetchError::TooLarge);
        }
    }
    Ok(body)
}

fn public_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => public_v4(ip),
        IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
            Some(mapped) => public_v4(mapped),
            None => public_v6(ip),
        },
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    let private = a == 0
        || a == 10
        || (a == 100 && b & 0xc0 == 64)
        || a == 127
        || (a == 169 && b == 254)
        || (a == 172 && b & 0xf0 == 16)
        || (a == 192 && b == 0 && (c == 0 || c == 2))
        || (a == 192 && b == 168)
        || (a == 198 && b & 0xfe == 18)
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
        || a >= 224;
    !private
}

fn public_v6(ip: Ipv6Addr) -> bool {
    let [first, second, ..] = ip.segments();
    let global_unicast = first & 0xe000 == 0x2000;
    let protocol_assignment = first == 0x2001 && second < 0x0200;
    let six_to_four = first == 0x2002;
    let documentation =
        (first == 0x2001 && second == 0x0db8) || (first == 0x3fff && second < 0x1000);
    global_unicast && !(protocol_assignment || six_to_four || documentation)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_addresses_are_accepted() {
        for refused in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "100.127.255.254",
            "0.0.0.0",
            "::1",
            "fc00::1",
            "fd12::1",
            "fe80::1",
            "::ffff:10.0.0.1",
            "224.0.0.1",
            "198.18.0.1",
            "192.0.2.1",
            "2001:db8::1",
            "64:ff9b::1",
            "ff02::1",
            "::",
            "::10.0.0.1",
            "64:ff9b::a00:1",
            "64:ff9b:1::a00:1",
            "100::1",
            "2001::1",
            "2001:2::1",
            "2001:20::1",
            "2002:a00:1::1",
            "3fff::1",
            "3fff:fff::1",
            "5f00::1",
            "fec0::1",
            "febf::1",
        ] {
            assert!(!public_address(refused.parse().unwrap()), "{refused}");
        }
        for accepted in [
            "1.1.1.1",
            "100.128.0.1",
            "172.32.0.1",
            "::ffff:1.1.1.1",
            "2001:200::1",
            "2001:4860:4860::8888",
            "2606:4700::1111",
            "2a00:1450::1",
            "3fff:1000::1",
        ] {
            assert!(public_address(accepted.parse().unwrap()), "{accepted}");
        }
    }

    #[tokio::test]
    async fn http_documents_refuse_ip_literal_and_http_scheme() {
        let documents = HttpDocuments;
        let http = documents
            .fetch(&"http://app.example/c".parse().unwrap())
            .await;
        assert!(matches!(http, Err(FetchError::NotHttps)));
        for literal in [
            "https://127.0.0.1/c",
            "https://[::1]/c",
            "https://8.8.8.8/c",
        ] {
            let result = documents.fetch(&literal.parse().unwrap()).await;
            assert!(matches!(result, Err(FetchError::IpLiteral)), "{literal}");
        }
    }

    #[tokio::test]
    async fn body_over_limit_is_refused() {
        let chunk = || Ok::<_, FetchError>(vec![0u8; 20 * 1024]);
        let within = read_limited(futures_util::stream::iter([chunk(), chunk(), chunk()])).await;
        assert_eq!(within.unwrap().len(), 60 * 1024);
        let over = read_limited(futures_util::stream::iter([
            chunk(),
            chunk(),
            chunk(),
            chunk(),
        ]))
        .await;
        assert!(matches!(over, Err(FetchError::TooLarge)));
    }
}
