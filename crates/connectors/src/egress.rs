//! Where connections set up from the admin pages may go. Their addresses
//! come from the web, so unlike ones from the server's own environment they
//! can't be used to reach into the network ServCat runs in: only public
//! addresses over https, unless the operator has listed the host.
//!
//! Addresses are checked as they're connected to, not just when saved, so a
//! name can't be pointed somewhere else afterwards. Redirects aren't
//! followed.

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
};

use reqwest::{
    Url,
    dns::{Addrs, Name, Resolve, Resolving},
    redirect,
};

use crate::limits;

#[derive(Debug, Clone, Default)]
pub struct Egress {
    /// `None`: any public host.
    allowed: Option<Arc<Vec<String>>>,
}

impl Egress {
    /// `hosts` are names or addresses; `*.example.gov` covers everything
    /// beneath `example.gov`. Empty means any public host.
    pub fn new(hosts: Vec<String>) -> Self {
        let hosts: Vec<String> = hosts
            .into_iter()
            .map(|h| h.trim().trim_end_matches('.').to_ascii_lowercase())
            .filter(|h| !h.is_empty())
            .collect();
        Egress {
            allowed: (!hosts.is_empty()).then(|| Arc::new(hosts)),
        }
    }

    fn lists(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.allowed.as_ref().is_some_and(|hosts| {
            hosts.iter().any(|h| match h.strip_prefix("*.") {
                Some(parent) => host
                    .strip_suffix(parent)
                    .is_some_and(|rest| rest.len() > 1 && rest.ends_with('.')),
                None => *h == host,
            })
        })
    }

    /// Whether `url` may be used at all, going by its text alone.
    fn check_url(&self, url: &str) -> Result<Url, String> {
        let url = Url::parse(url.trim())
            .map_err(|_| "the address must be a full one, like https://example.com".to_string())?;
        let Some(host) = url.host_str() else {
            return Err("the address has no host".into());
        };
        if !matches!(url.scheme(), "https" | "http") {
            return Err("the address must start with https://".into());
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err("put credentials in their own fields, not in the address".into());
        }
        let host = host.trim_matches(['[', ']']);
        if self.lists(host) {
            return Ok(url);
        }
        if self.allowed.is_some() {
            return Err(format!(
                "{host} isn't in CONNECTOR_ALLOWED_HOSTS on this server"
            ));
        }
        if url.scheme() != "https" {
            return Err("the address must start with https://".into());
        }
        if host.parse::<IpAddr>().is_ok_and(|ip| !is_public(ip)) {
            return Err(private(host));
        }
        Ok(url)
    }

    /// As `check_url`, and that its host exists and is somewhere allowed.
    pub async fn check(&self, url: &str) -> Result<(), String> {
        let url = self.check_url(url)?;
        let host = url.host_str().unwrap_or_default().trim_matches(['[', ']']);
        let port = url.port_or_known_default().unwrap_or(443);
        let found: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
            .await
            .map_err(|_| format!("{host} can't be found"))?
            .collect();
        if !self.lists(host) && found.iter().any(|a| !is_public(a.ip())) {
            return Err(private(host));
        }
        Ok(())
    }

    /// A client that can only reach `url`'s host, where it's allowed to be.
    pub fn client(&self, url: &str) -> Result<reqwest::Client, String> {
        let url = self.check_url(url)?;
        let any_address = self.lists(url.host_str().unwrap_or_default().trim_matches(['[', ']']));
        Ok(reqwest::Client::builder()
            .connect_timeout(limits::CONNECT)
            .timeout(limits::REQUEST)
            .redirect(redirect::Policy::none())
            // A proxy would do the looking up, out of our sight.
            .no_proxy()
            .dns_resolver(Arc::new(GuardedDns { any_address }))
            .build()
            .expect("HTTP client with static settings always builds"))
    }
}

fn private(host: &str) -> String {
    format!(
        "{host} is on a private network. To allow it, list it in CONNECTOR_ALLOWED_HOSTS on this \
         server"
    )
}

struct GuardedDns {
    any_address: bool,
}

impl Resolve for GuardedDns {
    fn resolve(&self, name: Name) -> Resolving {
        let any_address = self.any_address;
        Box::pin(async move {
            let found: Vec<SocketAddr> = tokio::net::lookup_host((name.as_str(), 0))
                .await?
                .filter(|a| any_address || is_public(a.ip()))
                .collect();
            if found.is_empty() {
                return Err("no address this server may connect to".into());
            }
            Ok(Box::new(found.into_iter()) as Addrs)
        })
    }
}

fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => {
            let s = ip.segments();
            let embedded = |hi: u16, lo: u16| {
                let ([a, b], [c, d]) = (hi.to_be_bytes(), lo.to_be_bytes());
                is_public_v4(Ipv4Addr::new(a, b, c, d))
            };
            match s {
                // Ways of writing an IPv4 address as an IPv6 one.
                [0, 0, 0, 0, 0, 0xffff, hi, lo] | [0x64, 0xff9b, 0, 0, 0, 0, hi, lo] => {
                    embedded(hi, lo)
                }
                [0x2002, hi, lo, ..] => embedded(hi, lo),
                [0x2001, 0, ..] | [0x2001, 0xdb8, ..] => false,
                // Everything else in use on the internet is in 2000::/3.
                _ => ip != Ipv6Addr::UNSPECIFIED && s[0] & 0xe000 == 0x2000,
            }
        }
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_documentation()
        || a == 0
        || a >= 224
        || (a == 100 && (64..128).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        || (a == 198 && (b == 18 || b == 19)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_addresses_count_as_public() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "0.0.0.0",
            "100.64.0.1",
            "255.255.255.255",
            "224.0.0.1",
            "198.18.0.1",
            "::1",
            "::",
            "fe80::1",
            "fd00::1",
            "::ffff:10.0.0.1",
            "64:ff9b::a00:1",
            "2002:7f00:1::",
            "ff02::1",
            "::7f00:1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["8.8.8.8", "172.32.0.1", "2606:4700::1111", "::ffff:8.8.8.8"] {
            assert!(is_public(ip.parse().unwrap()), "{ip}");
        }
    }

    #[tokio::test]
    async fn without_a_list_only_public_https_is_allowed() {
        let open = Egress::default();
        for url in [
            "http://example.com",
            "https://127.0.0.1/",
            "https://[::1]/",
            "https://2130706433/",
            "https://0x7f.1/",
            "https://user:pw@example.com",
            "ftp://example.com",
            "example.com",
        ] {
            assert!(open.client(url).is_err(), "{url}");
        }
        assert!(open.client("https://example.atlassian.net").is_ok());
        assert!(
            open.check("https://localhost")
                .await
                .unwrap_err()
                .contains("private")
        );
        // The name passes on its text, but can't be connected to.
        let sent = open.client("https://localhost").unwrap();
        assert!(
            sent.get("https://localhost")
                .send()
                .await
                .unwrap_err()
                .is_connect()
        );
    }

    #[test]
    fn a_list_allows_those_hosts_and_no_others() {
        let some = Egress::new(vec![
            "glpi.county.lan".into(),
            "*.example.gov".into(),
            " ".into(),
        ]);
        for url in ["http://GLPI.county.lan:8080/x", "https://a.b.example.gov"] {
            assert!(some.client(url).is_ok(), "{url}");
        }
        for url in [
            "https://example.com",
            "https://example.gov",
            "https://notexample.gov",
            "https://glpi.county.lan.evil.com",
        ] {
            assert!(
                some.client(url)
                    .unwrap_err()
                    .contains("CONNECTOR_ALLOWED_HOSTS"),
                "{url}"
            );
        }
    }
}
