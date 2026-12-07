//! HTTP clients, and the address guard that keeps `web_fetch` on the public internet.

use anyhow::Result;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use crate::Config;

fn base(cfg: &Config, circuit: u64) -> Result<reqwest::ClientBuilder> {
    let ua = if cfg.user_agent.is_empty() { crate::DEFAULT_UA } else { cfg.user_agent.as_str() };
    let mut b = reqwest::Client::builder()
        .user_agent(ua)
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_nodelay(true)
        .no_proxy();
    if !cfg.proxy.is_empty() {
        // Through a proxy the "connect" includes the proxy handshake (for Tor: picking
        // a circuit and the exit opening the connection), often over 4 s. The
        // per-request timeouts still bound it.
        b = b.connect_timeout(Duration::from_secs(30));
        b = b.proxy(reqwest::Proxy::all(proxy_url(cfg, circuit))?);
    } else {
        b = b.connect_timeout(Duration::from_secs(4));
    }
    Ok(b)
}

/// Can Kestrel pick Tor circuits through this proxy? Needs a SOCKS5 Tor port
/// without its own credentials (Tor isolates circuits by SOCKS user name).
pub fn tor_circuits(cfg: &Config) -> bool {
    cfg.tor && reqwest::Url::parse(&cfg.proxy).is_ok_and(|u| matches!(u.scheme(), "socks5" | "socks5h") && u.username().is_empty())
}

/// The proxy URL, with the SOCKS user name that selects circuit `circuit` when
/// it is a Tor port.
fn proxy_url(cfg: &Config, circuit: u64) -> String {
    if !tor_circuits(cfg) {
        return cfg.proxy.clone();
    }
    let mut u = reqwest::Url::parse(&cfg.proxy).expect("checked by tor_circuits");
    let _ = u.set_username(&format!("kestrel-{}-{circuit}", std::process::id()));
    let _ = u.set_password(Some("x"));
    u.to_string()
}

/// Client for the search engines (fixed public hosts).
pub fn search_client(cfg: &Config, circuit: u64) -> Result<reqwest::Client> {
    Ok(base(cfg, circuit)?.redirect(reqwest::redirect::Policy::limited(3)).build()?)
}

/// Client for arbitrary pages: public addresses only (unless allowed), every
/// redirect re-checked, at most 6 redirects, http(s) only.
pub fn fetch_client(cfg: &Config, circuit: u64) -> Result<reqwest::Client> {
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
    // Through a non-Tor proxy, redirects are followed by the Fetcher, which checks
    // each target's name (async DNS) before following it.
    let policy = if proxy_name_guard(cfg) { reqwest::redirect::Policy::none() } else { policy };
    let mut b = base(cfg, circuit)?.redirect(policy).timeout(Duration::from_millis(cfg.fetch_timeout_ms));
    if !allow_private {
        // The proxy itself is usually local (Tor, i2pd, ssh -D); its host name must
        // still resolve even though it is not a public address.
        let proxy_host = reqwest::Url::parse(&cfg.proxy).ok().and_then(|u| u.host_str().map(|h| h.trim_matches(['[', ']']).to_ascii_lowercase()));
        b = b.dns_resolver(Arc::new(PublicOnly { proxy_host }));
    }
    Ok(b.build()?)
}

/// Try a proxy: one small request through it. Returns (HTTP status, ms).
pub async fn test_proxy(proxy: &str) -> Result<(u16, u64)> {
    let cfg = Config { proxy: proxy.to_string(), ..Config::default() };
    let c = base(&cfg, 0)?.timeout(Duration::from_secs(20)).build()?;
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

/// Must host names be checked before fetching? Through a proxy the proxy resolves
/// names, so the resolver guard below never sees them. For proxies other than Tor
/// (HTTP proxies, `ssh -D`, i2pd) Kestrel resolves each name itself first. Tor is
/// left alone on purpose: a local lookup would leak every fetched host name to
/// the local DNS, and Tor exits refuse private addresses by default (anything
/// they could reach is on the exit's network, not this one).
///
/// "Tor" means a `socks5h://` proxy with the Tor box ticked: the box alone
/// (on an HTTP proxy, or plain `socks5://`) doesn't skip the check, since
/// such a proxy may well reach this network. (With `socks5://` reqwest
/// resolves names through the public-only resolver and connects to the
/// checked address; with an HTTP proxy the proxy resolves the name again, so
/// a rebinding name can still differ between the check and the request.)
pub fn proxy_name_guard(cfg: &Config) -> bool {
    !cfg.allow_private_fetch && !cfg.proxy.is_empty() && !remote_dns_tor(cfg)
}

/// A Tor SOCKS port that resolves names itself (`socks5h://`, Tor box ticked).
fn remote_dns_tor(cfg: &Config) -> bool {
    cfg.tor && reqwest::Url::parse(&cfg.proxy).is_ok_and(|u| u.scheme() == "socks5h")
}

/// The name check for `proxy_name_guard`: the host must resolve here, and only
/// to public addresses. `.i2p` names are let through (I2P destinations, not
/// network addresses). Literal IPs are already handled by `check_url`.
pub async fn check_name(u: &url::Url) -> std::result::Result<(), String> {
    let Some(url::Host::Domain(d)) = u.host() else { return Ok(()) };
    let d = d.trim_end_matches('.').to_ascii_lowercase();
    if d.ends_with(".i2p") {
        return Ok(());
    }
    let port = u.port_or_known_default().unwrap_or(443);
    let all: Vec<SocketAddr> = match tokio::net::lookup_host((d.as_str(), port)).await {
        Ok(a) => a.collect(),
        Err(_) => Vec::new(),
    };
    names_ok(&d, &all)
}

fn names_ok(host: &str, addrs: &[SocketAddr]) -> std::result::Result<(), String> {
    if addrs.is_empty() {
        return Err(format!(
            "{host} does not resolve on this computer, so Kestrel can't check that it is a public address (needed when fetching through a proxy that isn't Tor)"
        ));
    }
    if let Some(a) = addrs.iter().find(|a| !is_public(a.ip())) {
        return Err(format!("{host} points to {}, a local or private address; fetching those is turned off", a.ip()));
    }
    Ok(())
}

struct PublicOnly {
    proxy_host: Option<String>,
}

impl reqwest::dns::Resolve for PublicOnly {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        let is_proxy = self.proxy_host.as_deref().is_some_and(|p| p.eq_ignore_ascii_case(host.trim_end_matches('.')));
        Box::pin(async move {
            let all: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            if is_proxy {
                return Ok(Box::new(all.into_iter()) as reqwest::dns::Addrs);
            }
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
    fn proxied_name_check() {
        let a = |s: &str| -> SocketAddr { s.parse().unwrap() };
        assert!(names_ok("x.com", &[a("1.1.1.1:443")]).is_ok());
        // Any private address fails: the proxy may pick that one.
        let e = names_ok("rebind.example", &[a("1.1.1.1:443"), a("192.168.1.1:443")]).unwrap_err();
        assert!(e.contains("192.168.1.1"), "{e}");
        assert!(names_ok("v6.example", &[a("[fd00::1]:443")]).is_err());
        assert!(names_ok("gone.example", &[]).unwrap_err().contains("does not resolve"));
        let cfg = |proxy: &str, tor, allow| Config { proxy: proxy.into(), tor, allow_private_fetch: allow, ..Config::default() };
        assert!(proxy_name_guard(&cfg("http://127.0.0.1:8080", false, false)));
        assert!(!proxy_name_guard(&cfg("socks5h://127.0.0.1:9050", true, false)));
        assert!(!proxy_name_guard(&cfg("", false, false)));
        assert!(!proxy_name_guard(&cfg("http://127.0.0.1:8080", false, true)));
        // The Tor box only skips the check for a remote-DNS SOCKS proxy.
        assert!(proxy_name_guard(&cfg("http://127.0.0.1:9050", true, false)));
        assert!(proxy_name_guard(&cfg("https://proxy.example:9150", true, false)));
        assert!(proxy_name_guard(&cfg("socks5://127.0.0.1:9050", true, false)));
        assert!(!proxy_name_guard(&cfg("socks5h://127.0.0.1:9150", true, false)));
        assert!(proxy_name_guard(&cfg("socks5h://127.0.0.1:1080", false, false)));
    }

    #[tokio::test]
    async fn i2p_names_pass_without_lookup() {
        assert!(check_name(&"http://stats.i2p/".parse().unwrap()).await.is_ok());
        assert!(check_name(&"http://1.2.3.4/".parse().unwrap()).await.is_ok());
        assert!(check_name(&"http://kestrel-test.invalid/".parse().unwrap()).await.is_err());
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
