//! HTTP clients, and the address guard that keeps `web_fetch` on the public internet.

use anyhow::Result;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use crate::Config;

fn base(cfg: &Config) -> Result<reqwest::ClientBuilder> {
    let ua = if cfg.user_agent.is_empty() { crate::DEFAULT_UA } else { cfg.user_agent.as_str() };
    let mut b = reqwest::Client::builder()
        .user_agent(ua)
        .connect_timeout(Duration::from_secs(4))
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_nodelay(true)
        .no_proxy();
    if !cfg.proxy.is_empty() {
        b = b.proxy(reqwest::Proxy::all(&cfg.proxy)?);
    }
    Ok(b)
}

/// Client for the search engines (fixed public hosts).
pub fn search_client(cfg: &Config) -> Result<reqwest::Client> {
    Ok(base(cfg)?.redirect(reqwest::redirect::Policy::limited(3)).build()?)
}

/// Client for arbitrary pages: public addresses only (unless allowed), every
/// redirect re-checked, at most 6 redirects, http(s) only.
pub fn fetch_client(cfg: &Config) -> Result<reqwest::Client> {
    let allow_private = cfg.allow_private_fetch;
    let policy = reqwest::redirect::Policy::custom(move |a| {
        if a.previous().len() >= 6 {
            return a.error("too many redirects");
        }
        match check_url(a.url(), allow_private) {
            Ok(()) => a.follow(),
            Err(e) => a.error(e),
        }
    });
    let mut b = base(cfg)?.redirect(policy).timeout(Duration::from_millis(cfg.fetch_timeout_ms));
    if !allow_private {
        b = b.dns_resolver(Arc::new(PublicOnly));
    }
    Ok(b.build()?)
}

/// Try a proxy: one small request through it. Returns (HTTP status, ms).
pub async fn test_proxy(proxy: &str) -> Result<(u16, u64)> {
    let cfg = Config { proxy: proxy.to_string(), ..Config::default() };
    let c = base(&cfg)?.timeout(Duration::from_secs(20)).build()?;
    let t = std::time::Instant::now();
    let r = c.head("https://www.wikipedia.org/").send().await.map_err(|e| {
        let mut m = format!("{e}");
        let mut src = std::error::Error::source(&e);
        while let Some(s) = src {
            m = s.to_string();
            src = s.source();
        }
        anyhow::anyhow!("{m}")
    })?;
    Ok((r.status().as_u16(), t.elapsed().as_millis() as u64))
}

/// Scheme and literal-address checks (names are checked by the resolver).
pub fn check_url(u: &url::Url, allow_private: bool) -> std::result::Result<(), String> {
    if !matches!(u.scheme(), "http" | "https") {
        return Err(format!("only http and https URLs can be fetched, not {}:", u.scheme()));
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err("URLs with credentials are not fetched".into());
    }
    if allow_private {
        return Ok(());
    }
    let ip = match u.host() {
        Some(url::Host::Ipv4(a)) => IpAddr::V4(a),
        Some(url::Host::Ipv6(a)) => IpAddr::V6(a),
        Some(url::Host::Domain(d)) => {
            let d = d.trim_end_matches('.').to_ascii_lowercase();
            if d == "localhost" || d.ends_with(".localhost") || d.ends_with(".local") || d.ends_with(".internal") || d.ends_with(".lan") || d.ends_with(".home.arpa") {
                return Err(format!("{d} is a local name; fetching local addresses is turned off"));
            }
            return Ok(());
        }
        None => return Err("URL has no host".into()),
    };
    if is_public(ip) { Ok(()) } else { Err(format!("{ip} is not a public address; fetching local addresses is turned off")) }
}

struct PublicOnly;

impl reqwest::dns::Resolve for PublicOnly {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let all: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            let ok: Vec<SocketAddr> = all.iter().copied().filter(|a| is_public(a.ip())).collect();
            if ok.is_empty() {
                let msg = if all.is_empty() {
                    format!("{host} did not resolve")
                } else {
                    format!("{host} resolves only to local or private addresses; fetching those is turned off")
                };
                return Err(msg.into());
            }
            Ok(Box::new(ok.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// Globally routable unicast address? Rejects loopback, private, link-local,
/// CGNAT (Tailscale), Yggdrasil (200::/7), ULA, documentation, multicast and the
/// tunnelling prefixes that can wrap a private IPv4 address.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => v4_public(a),
        IpAddr::V6(a) => v6_public(a),
    }
}

fn v4_public(a: Ipv4Addr) -> bool {
    let o = a.octets();
    !(a.is_unspecified()
        || a.is_loopback()
        || a.is_private()
        || a.is_link_local()
        || a.is_broadcast()
        || a.is_multicast()
        || o[0] == 0
        || o[0] >= 240
        || (o[0] == 100 && (o[1] & 0xc0) == 64) // 100.64/10 CGNAT, Tailscale
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // 192.0.0/24
        || (o[0] == 192 && o[1] == 0 && o[2] == 2)
        || (o[0] == 198 && (o[1] & 0xfe) == 18) // 198.18/15 benchmarking
        || (o[0] == 198 && o[1] == 51 && o[2] == 100)
        || (o[0] == 203 && o[1] == 0 && o[2] == 113))
}

fn v6_public(a: Ipv6Addr) -> bool {
    let s = a.segments();
    if let Some(v4) = a.to_ipv4_mapped() {
        return v4_public(v4);
    }
    if s[0] == 0x64 && s[1] == 0xff9b {
        // NAT64: judge the embedded IPv4 address
        return v4_public(Ipv4Addr::new((s[6] >> 8) as u8, s[6] as u8, (s[7] >> 8) as u8, s[7] as u8));
    }
    if s[0] == 0x2002 {
        return v4_public(Ipv4Addr::new((s[1] >> 8) as u8, s[1] as u8, (s[2] >> 8) as u8, s[2] as u8));
    }
    !(a.is_unspecified()
        || a.is_loopback()
        || a.is_multicast()
        || s[0] & 0xfe00 == 0xfc00 // ULA
        || s[0] & 0xffc0 == 0xfe80 // link-local
        || s[0] & 0xffc0 == 0xfec0 // site-local (deprecated)
        || s[0] & 0xfe00 == 0x0200 // 200::/7 Yggdrasil
        || (s[0] == 0x2001 && s[1] == 0x0db8) // documentation
        || (s[0] == 0x2001 && s[1] == 0) // Teredo
        || (s[0] == 0x0100 && s[1] == 0 && s[2] == 0 && s[3] == 0) // discard
        || s[0] == 0) // other ::/16 forms (IPv4-compatible etc.)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> bool {
        is_public(s.parse().unwrap())
    }

    #[test]
    fn address_classes() {
        for s in ["1.1.1.1", "9.9.9.9", "2620:fe::fe", "2a00:1450:4001::200e"] {
            assert!(p(s), "{s} should be public");
        }
        for s in [
            "127.0.0.1", "10.1.2.3", "192.168.1.1", "172.20.0.1", "169.254.1.1", "100.100.1.1", "0.0.0.0",
            "255.255.255.255", "::1", "fe80::1", "fd7a:115c:a1e0::1", "200:abcd::1", "3ff:1::1", "::ffff:192.168.1.1",
            "64:ff9b::c0a8:0101", "2002:c0a8:0101::1", "2001:db8::1",
        ] {
            assert!(!p(s), "{s} should be blocked");
        }
    }

    #[test]
    fn url_checks() {
        let c = |s: &str| check_url(&url::Url::parse(s).unwrap(), false);
        assert!(c("https://example.com/x").is_ok());
        assert!(c("http://192.168.1.1/").is_err());
        assert!(c("http://[::1]:8080/").is_err());
        assert!(c("http://localhost:8080/").is_err());
        assert!(c("http://router.lan/").is_err());
        assert!(c("file:///etc/passwd").is_err());
        assert!(c("https://user:pw@example.com/").is_err());
        assert!(check_url(&url::Url::parse("http://192.168.1.1/").unwrap(), true).is_ok());
    }
}
