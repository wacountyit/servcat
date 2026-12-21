//! Where a request came from, for the audit log.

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
        })
    }
}
