use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::Arc,
    time::Duration,
};

use reqwest::{
    Client, Method, StatusCode,
    dns::{Addrs, Name, Resolve, Resolving},
    header::{HeaderMap, HeaderValue, RETRY_AFTER},
    redirect,
};
use url::{Host, Url};

#[derive(Debug, thiserror::Error)]
pub enum NetworkError {
    #[error("The request destination is outside its approved HTTPS origin")]
    Destination,
    #[error("The provider request failed")]
    Unavailable,
    #[error("The provider response exceeds its byte limit")]
    TooLarge,
}

#[derive(Clone)]
pub struct PublicHttp(Client);

pub struct Reply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl PublicHttp {
    pub fn new() -> Result<Self, NetworkError> {
        Self::builder()
            .build()
            .map(Self)
            .map_err(|_| NetworkError::Unavailable)
    }

    fn builder() -> reqwest::ClientBuilder {
        Client::builder()
            .no_proxy()
            .https_only(true)
            .redirect(redirect::Policy::none())
            .retry(reqwest::retry::never())
            .dns_resolver(Arc::new(PublicDns))
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(10))
            .user_agent("Runtap/0.1")
    }

    #[cfg(test)]
    pub(crate) fn client(&self) -> Client {
        self.0.clone()
    }

    #[cfg(test)]
    pub(crate) fn fixture(address: std::net::SocketAddr, ca: reqwest::Certificate) -> Self {
        Self::fixture_with_hosts(address, ca, &["remote.runtap.test"])
    }

    #[cfg(test)]
    pub(crate) fn fixture_with_hosts(
        address: std::net::SocketAddr,
        ca: reqwest::Certificate,
        hosts: &[&str],
    ) -> Self {
        let mut builder = Self::builder().tls_certs_merge([ca]);
        for host in hosts {
            builder = builder.resolve(host, address);
        }
        Self(builder.build().unwrap())
    }

    pub(crate) async fn get(
        &self,
        origin: &Url,
        url: Url,
        headers: HeaderMap,
        limit: usize,
    ) -> Result<Reply, NetworkError> {
        self.request(origin, url, Method::GET, headers, Vec::new(), limit)
            .await
    }

    pub async fn request(
        &self,
        origin: &Url,
        url: Url,
        method: Method,
        headers: HeaderMap,
        body: Vec<u8>,
        limit: usize,
    ) -> Result<Reply, NetworkError> {
        let mut response = self.send(origin, url, method, headers, body).await?;
        if response
            .content_length()
            .is_some_and(|length| length > limit as u64)
        {
            return Err(NetworkError::TooLarge);
        }
        let status = response.status();
        let mut headers = HeaderMap::new();
        for header in [
            reqwest::header::CONTENT_TYPE,
            RETRY_AFTER,
            reqwest::header::ETAG,
            reqwest::header::LINK,
            reqwest::header::CONTENT_RANGE,
            reqwest::header::HeaderName::from_static("x-next-page"),
            reqwest::header::HeaderName::from_static("x-ratelimit-remaining"),
            reqwest::header::HeaderName::from_static("mcp-session-id"),
        ] {
            if let Some(value) = response.headers().get(&header).and_then(|value| {
                value
                    .to_str()
                    .ok()
                    .and_then(|value| HeaderValue::from_str(value).ok())
            }) {
                headers.insert(header, value);
            }
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| NetworkError::Unavailable)?
        {
            if chunk.len() > limit.saturating_sub(body.len()) {
                return Err(NetworkError::TooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Reply {
            status,
            headers,
            body,
        })
    }
    pub(crate) async fn post_status(
        &self,
        url: Url,
        headers: HeaderMap,
        body: Vec<u8>,
    ) -> Result<StatusCode, NetworkError> {
        self.send(&url, url.clone(), Method::POST, headers, body)
            .await
            .map(|response| response.status())
    }

    async fn send(
        &self,
        origin: &Url,
        url: Url,
        method: Method,
        headers: HeaderMap,
        body: Vec<u8>,
    ) -> Result<reqwest::Response, NetworkError> {
        check_destination(origin, &url)?;
        self.0
            .request(method, url)
            .headers(headers)
            .body(body)
            .send()
            .await
            .map_err(|_| NetworkError::Unavailable)
    }
}

pub(crate) fn check_destination(approved: &Url, url: &Url) -> Result<(), NetworkError> {
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.origin() != approved.origin()
    {
        return Err(NetworkError::Destination);
    }
    let public = match url.host() {
        Some(Host::Domain(_)) => true,
        Some(Host::Ipv4(ip)) => public_v4(ip),
        Some(Host::Ipv6(ip)) => public_ip(ip.into()),
        None => false,
    };
    public.then_some(()).ok_or(NetworkError::Destination)
}

struct PublicDns;

impl Resolve for PublicDns {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let addresses = tokio::net::lookup_host((name.as_str(), 0)).await?;
            let public = addresses
                .filter(|address| public_ip(address.ip()))
                .collect::<Vec<_>>();
            if public.is_empty() {
                return Err(Box::new(io::Error::other("No public provider address")) as _);
            }
            Ok(Box::new(public.into_iter()) as Addrs)
        })
    }
}

fn public_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => public_v4(ip),
        IpAddr::V6(ip) => public_v6(ip),
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !matches!(
        (a, b, c),
        (0 | 10 | 127 | 224..=255, _, _)
            | (100, 64..=127, _)
            | (169, 254, _)
            | (172, 16..=31, _)
            | (192, 0, 0 | 2)
            | (192, 88, 99)
            | (192, 168, _)
            | (198, 18 | 19, _)
            | (198, 51, 100)
            | (203, 0, 113)
    )
}

fn public_v6(ip: Ipv6Addr) -> bool {
    let [a, b, ..] = ip.segments();
    (0x2000..=0x3fff).contains(&a)
        && !matches!(
            (a, b),
            (0x2001, 0..=0x01ff | 0x0db8) | (0x2002, _) | (0x3fff, 0..=0x0fff)
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denies_non_public_and_mapped_addresses() {
        for address in [
            "0.1.2.3",
            "10.0.0.1",
            "100.64.5.6",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.20",
            "192.0.0.1",
            "192.168.0.2",
            "198.18.0.1",
            "198.51.100.1",
            "224.1.2.3",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "fc00::1",
            "fe80::1",
            "2001:db8::1",
            "2002:7f00:1::1",
            "64:ff9b::7f00:1",
        ] {
            assert!(!public_ip(address.parse().unwrap()), "{address}");
        }
        for address in ["8.8.8.8", "2606:4700:4700::1111"] {
            assert!(public_ip(address.parse().unwrap()));
        }
    }

    #[test]
    fn requires_exact_https_origin_and_no_userinfo() {
        let origin = Url::parse("https://api.github.com").unwrap();
        assert!(
            check_destination(
                &origin,
                &Url::parse("https://api.github.com/repos/rust-lang/rust").unwrap()
            )
            .is_ok()
        );
        for url in [
            "https://api.github.com:444",
            "http://api.github.com",
            "https://api.github.com.attacker.invalid",
            "https://fixture@api.github.com",
            "https://api.github.com/#secret",
        ] {
            assert!(check_destination(&origin, &Url::parse(url).unwrap()).is_err());
        }
        let loopback = Url::parse("https://[::ffff:7f00:1]").unwrap();
        assert!(check_destination(&loopback, &loopback).is_err());
    }
}
