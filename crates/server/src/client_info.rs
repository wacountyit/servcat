//! Where a request came from, for the audit log and the sign-in limits.

use std::{
    convert::Infallible,
    net::{IpAddr, SocketAddr},
};

use axum::{
    extract::{ConnectInfo, FromRequestParts},
    http::{HeaderName, header, request::Parts},
};
use serde::Serialize;

const FORWARDED_FOR: HeaderName = HeaderName::from_static("x-forwarded-for");
const MAX_HEADER_CHARS: usize = 300;

#[derive(Debug, Clone, Default, Serialize)]
pub struct ClientInfo {
    /// The address that connected: the reverse proxy's, if there is one.
    pub ip: Option<IpAddr>,
    /// What the reverse proxy said the visitor's address was. Kept apart
    /// from `ip` because a client that reaches ServCat directly can send
    /// anything here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forwarded_for: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
    /// The last address in `X-Forwarded-For`: the one our own proxy added.
    /// Any before it came from the visitor.
    #[serde(skip)]
    proxied: Option<IpAddr>,
}

impl ClientInfo {
    /// What to count sign-in attempts against: the visitor's own address if
    /// a proxy on this machine or network passed it on, otherwise whoever
    /// connected. An IPv6 visitor has a whole /64 to pick addresses from,
    /// so that counts as one.
    pub fn limit_address(&self) -> Option<String> {
        let peer = self.ip?;
        let ip = match self.proxied {
            Some(visitor) if is_local(peer) => visitor,
            _ => peer,
        };
        Some(match ip {
            IpAddr::V4(ip) => ip.to_string(),
            IpAddr::V6(ip) => {
                let s = ip.segments();
                format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
            }
        })
    }
}

fn is_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_private(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local(),
    }
}

/// Some proxies add the port: `1.2.3.4:5678`, `[::1]:5678`.
fn parse_address(text: &str) -> Option<IpAddr> {
    let text = text.trim();
    text.parse::<IpAddr>()
        .ok()
        .or_else(|| text.parse::<SocketAddr>().ok().map(|a| a.ip()))
        .map(|ip| ip.to_canonical())
}

impl<S: Send + Sync> FromRequestParts<S> for ClientInfo {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let text = |name: HeaderName| {
            parts
                .headers
                .get(name)
                .map(|v| String::from_utf8_lossy(v.as_bytes()))
                .map(|v| v.chars().take(MAX_HEADER_CHARS).collect())
        };
        Ok(ClientInfo {
            ip: parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|ConnectInfo(addr)| addr.ip().to_canonical()),
            forwarded_for: text(FORWARDED_FOR),
            user_agent: text(header::USER_AGENT),
            proxied: parts
                .headers
                .get_all(FORWARDED_FOR)
                .iter()
                .next_back()
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.rsplit(',').next())
                .and_then(parse_address),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn address(peer: &str, forwarded: &[&str]) -> Option<String> {
        let mut request = axum::http::Request::builder();
        for value in forwarded {
            request = request.header(FORWARDED_FOR, *value);
        }
        let (mut parts, ()) = request.body(()).unwrap().into_parts();
        let peer: SocketAddr = peer.parse().unwrap();
        parts.extensions.insert(ConnectInfo(peer));
        let Ok(client) = ClientInfo::from_request_parts(&mut parts, &()).await;
        client.limit_address()
    }

    #[tokio::test]
    async fn the_visitor_is_whoever_our_own_proxy_says() {
        for (peer, forwarded, expected) in [
            ("203.0.113.9:1", vec![], "203.0.113.9"),
            ("172.18.0.3:1", vec!["203.0.113.9"], "203.0.113.9"),
            // The visitor sent a header of their own; the proxy added to it.
            ("172.18.0.3:1", vec!["1.1.1.1, 203.0.113.9"], "203.0.113.9"),
            (
                "172.18.0.3:1",
                vec!["1.1.1.1", "203.0.113.9"],
                "203.0.113.9",
            ),
            (
                "[::ffff:172.18.0.3]:1",
                vec!["203.0.113.9:44"],
                "203.0.113.9",
            ),
            // From the internet, with no proxy of ours in between.
            ("203.0.113.9:1", vec!["1.1.1.1"], "203.0.113.9"),
            ("172.18.0.3:1", vec!["nonsense"], "172.18.0.3"),
            (
                "127.0.0.1:1",
                vec!["2001:db8:1:2:3:4:5:6"],
                "2001:db8:1:2::/64",
            ),
        ] {
            assert_eq!(
                address(peer, &forwarded).await.as_deref(),
                Some(expected),
                "{peer} {forwarded:?}"
            );
        }
    }
}
