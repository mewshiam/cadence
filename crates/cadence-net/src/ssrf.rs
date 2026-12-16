//! Server-side request forgery protection for URLs entered in the dashboard or chat.
//!
//! Media requests always travel through the configured proxy, but a proxy can itself reach
//! private networks, so every URL is checked before it is requested: the scheme must be
//! http(s), the host must not be a loopback, private, link-local or multicast address, and
//! a host name must not resolve to one. The DNS lookup for the check runs locally and is the
//! only part of a media request that does not use the proxy; the request itself never goes
//! direct.

use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use cadence_core::{Error, Result};
use tokio::net::lookup_host;
use url::Url;

/// Hosts that never name a public server.
const BLOCKED_HOSTNAMES: [&str; 3] = ["localhost", "ip6-localhost", "ip6-loopback"];
const BLOCKED_SUFFIXES: [&str; 5] = [
    ".localhost",
    ".local",
    ".internal",
    ".home.arpa",
    ".localdomain",
];

/// `true` when the address can only belong to a local or otherwise non-public network.
pub fn is_private_ip(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_v4(*v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_private_v4(mapped);
            }
            // 2002::/16 (6to4) and 2001::/32 (Teredo) embed IPv4 addresses
            if let Some(embedded) = v6.to_ipv4() {
                if v6.segments()[0..2] == [0x2002, v6.segments()[1]] || v6.segments()[0] == 0x2001 {
                    return is_private_v4(embedded) || v6.is_loopback() || v6.is_unspecified();
                }
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || v6.segments()[0] & 0xfe00 == 0xfc00
                || v6.segments()[0] & 0xffc0 == 0xfe80
        }
    }
}

fn is_private_v4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    v4.is_private()
        || v4.is_loopback()
        || v4.is_link_local()
        || v4.is_multicast()
        || v4.is_broadcast()
        || v4.is_documentation()
        || v4.is_unspecified()
        || o[0] == 0 // "this" network
        || o[0] >= 240 // reserved
        || (o[0] == 100 && o[1] & 0xc0 == 64) // carrier-grade NAT 100.64.0.0/10
        || (o[0] == 169 && o[1] == 254) // link-local, covered by is_link_local; kept explicit
}

/// Check a URL without DNS resolution (used for redirects, which are checked synchronously).
pub fn check_url_literal(url: &Url) -> Result<()> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(Error::InvalidInput(format!(
            "only http and https URLs are allowed, not {}",
            url.scheme()
        )));
    }
    let host = url
        .host_str()
        .ok_or_else(|| Error::InvalidInput("URL has no host".into()))?;
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        if is_private_ip(&ip) {
            return Err(Error::InvalidInput(format!(
                "{ip} is a private address and cannot be requested"
            )));
        }
        return Ok(());
    }
    let host = host.to_ascii_lowercase();
    if BLOCKED_HOSTNAMES.contains(&host.as_str())
        || BLOCKED_SUFFIXES.iter().any(|s| host.ends_with(s))
    {
        return Err(Error::InvalidInput(format!(
            "`{host}` is a local host name and cannot be requested"
        )));
    }
    Ok(())
}

/// Check a URL including DNS resolution of its host name.
///
/// With `remote_dns` (SOCKS5h through the proxy) a name that cannot be resolved locally is
/// allowed: the proxy resolves it, and a local failure says nothing about the proxy's view.
/// Names that do resolve locally must still point at public addresses.
pub async fn check_url(url: &Url, remote_dns: bool) -> Result<()> {
    check_url_literal(url)?;
    let host = url
        .host_str()
        .ok_or_else(|| Error::InvalidInput("URL has no host".into()))?;
    if host.trim_matches(['[', ']']).parse::<IpAddr>().is_ok() {
        return Ok(());
    }
    let port = url.port_or_known_default().unwrap_or(80);
    let resolved = tokio::time::timeout(Duration::from_secs(5), lookup_host((host, port))).await;
    let addresses = match resolved {
        Ok(Ok(addresses)) => addresses,
        Ok(Err(e)) if remote_dns => {
            tracing::debug!(target: "cadence::proxy", "allowing `{host}` for remote resolution by the proxy ({e})");
            return Ok(());
        }
        Ok(Err(e)) => return Err(Error::Network(format!("cannot resolve `{host}`: {e}"))),
        Err(_) if remote_dns => return Ok(()),
        Err(_) => return Err(Error::Network(format!("resolving `{host}` timed out"))),
    };
    for address in addresses {
        if is_private_ip(&address.ip()) {
            return Err(Error::InvalidInput(format!(
                "`{host}` resolves to the private address {} and cannot be requested",
                address.ip()
            )));
        }
    }
    Ok(())
}

/// Convenience wrapper that parses and checks a URL string.
pub async fn parse_and_check(url: &str, remote_dns: bool) -> Result<Url> {
    let parsed = Url::parse(url.trim())
        .map_err(|e| Error::InvalidInput(format!("invalid URL `{url}`: {e}")))?;
    check_url(&parsed, remote_dns).await?;
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_rules() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "192.168.1.5",
            "172.16.0.1",
            "169.254.169.254",
            "0.0.0.0",
            "100.64.0.1",
            "::1",
            "fe80::1",
            "fc00::1",
            "::ffff:127.0.0.1",
        ] {
            let addr: IpAddr = ip.parse().unwrap();
            assert!(is_private_ip(&addr), "{ip} should be private");
        }
        for ip in ["8.8.8.8", "1.1.1.1", "2606:4700::1111", "93.184.216.34"] {
            let addr: IpAddr = ip.parse().unwrap();
            assert!(!is_private_ip(&addr), "{ip} should be public");
        }
        assert!(check_url_literal(&Url::parse("http://127.0.0.1/x").unwrap()).is_err());
        assert!(check_url_literal(&Url::parse("http://[::1]/x").unwrap()).is_err());
        assert!(check_url_literal(&Url::parse("http://localhost/x").unwrap()).is_err());
        assert!(check_url_literal(&Url::parse("http://printer.local/x").unwrap()).is_err());
        assert!(check_url_literal(&Url::parse("ftp://example.com/x").unwrap()).is_err());
        assert!(check_url_literal(&Url::parse("https://example.com/x").unwrap()).is_ok());
    }

    #[tokio::test]
    async fn resolves_host_names() {
        assert!(
            check_url(&Url::parse("http://localhost:8080/").unwrap(), false)
                .await
                .is_err()
        );
        assert!(
            check_url(&Url::parse("http://ip6-localhost/").unwrap(), true)
                .await
                .is_err()
        );
        assert!(
            check_url(&Url::parse("http://localhost:8080/").unwrap(), true)
                .await
                .is_err()
        );
        let unresolvable = Url::parse("http://does-not-exist.example.invalid/").unwrap();
        assert!(check_url(&unresolvable, false).await.is_err());
        assert!(check_url(&unresolvable, true).await.is_ok());
    }
}
