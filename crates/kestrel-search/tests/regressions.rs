//! Regression tests for the proxy path, the page reader and engine parsing.
//! Offline: the only network peer is a fake proxy on 127.0.0.1.

use kestrel_search::{Config, Search};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// A fake HTTP proxy that records the first request line and answers 200 with a tiny page.
async fn fake_proxy() -> (u16, tokio::sync::oneshot::Receiver<String>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        let mut buf = vec![0u8; 4096];
        let n = s.read(&mut buf).await.unwrap();
        let line = String::from_utf8_lossy(&buf[..n]).lines().next().unwrap_or("").to_string();
        let _ = tx.send(line);
        let body = "<html><title>t</title><body><p>hello from proxy</p></body></html>";
        let _ = s
            .write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes())
            .await;
    });
    (port, rx)
}

/// A proxy given by name ("localhost") must still be usable for web_fetch.
#[tokio::test]
async fn proxy_named_localhost_works_for_fetch() {
    let (port, rx) = fake_proxy().await;
    let s = Search::new(Config { proxy: format!("http://localhost:{port}"), ..Config::default() }).unwrap();
    let r = tokio::time::timeout(std::time::Duration::from_secs(5), s.fetch("http://example.com/", 0, None, false, None)).await.expect("fetch hung");
    let line = tokio::time::timeout(std::time::Duration::from_millis(500), rx).await.ok().and_then(|r| r.ok()).unwrap_or_default();
    assert!(r.is_ok(), "fetch through a localhost proxy failed: {:#}", r.unwrap_err());
    assert!(line.contains("example.com"), "{line}");
}

/// Non-ASCII engine bodies longer than 4000 bytes must not panic the captcha check.
#[test]
fn captcha_check_on_non_ascii_body_does_not_panic() {
    // 3999 ASCII bytes then a 3-byte char straddling byte 4000.
    let body = format!("<html>{}€€€ more text</html>", "a".repeat(3999 - 6));
    let _ = kestrel_search::engines::parse_mojeek(&body);
    let _ = kestrel_search::engines::parse_ddg(&body);
    let _ = kestrel_search::engines::parse_bing(&body);
}

/// A hostile page with very deep nesting must not overflow a tokio worker's stack (2 MiB).
#[test]
fn deeply_nested_page_does_not_overflow_stack() {
    let depth = 10_000;
    let html = format!("<html><body>{}deep{}</body></html>", "<div>".repeat(depth), "</div>".repeat(depth));
    let h = std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || kestrel_search::extract::extract(&html, None, false).text.len())
        .unwrap();
    assert!(h.join().is_ok(), "extract overflowed the stack");
}

/// A fake SOCKS5 server (user/password auth) that records the user names it sees
/// and answers every CONNECT with a tiny HTTP page.
async fn fake_socks() -> (u16, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let users = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = users.clone();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let seen = seen.clone();
            tokio::spawn(async move {
                let mut b = [0u8; 512];
                let mut hdr = [0u8; 2];
                s.read_exact(&mut hdr).await?; // ver, nmethods
                s.read_exact(&mut b[..hdr[1] as usize]).await?;
                s.write_all(&[5, 2]).await?; // user/password
                s.read_exact(&mut hdr).await?; // ver 1, ulen
                let mut user = vec![0u8; hdr[1] as usize];
                s.read_exact(&mut user).await?;
                let plen = s.read_u8().await?;
                s.read_exact(&mut b[..plen as usize]).await?;
                seen.lock().unwrap().push(String::from_utf8_lossy(&user).into_owned());
                s.write_all(&[1, 0]).await?;
                let mut req = [0u8; 4]; // ver, cmd, rsv, atyp
                s.read_exact(&mut req).await?;
                match req[3] {
                    1 => { s.read_exact(&mut b[..6]).await?; }
                    3 => { let n = s.read_u8().await? as usize; s.read_exact(&mut b[..n + 2]).await?; }
                    _ => { s.read_exact(&mut b[..18]).await?; }
                }
                s.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 80]).await?;
                let _ = s.read(&mut b).await?;
                let body = "<html><body><p>via socks</p></body></html>";
                s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await?;
                Ok::<_, std::io::Error>(())
            });
        }
    });
    (port, users)
}

/// With "this proxy is Tor", every circuit is a different SOCKS user name, and
/// a new circuit is used from the next request on.
#[tokio::test]
async fn tor_new_circuit_changes_socks_user() {
    let (port, users) = fake_socks().await;
    let cfg = Config { proxy: format!("socks5h://127.0.0.1:{port}"), tor: true, ..Config::default() };
    let s = Search::new(cfg).unwrap();
    let p = s.fetch("http://example.com/one", 0, None, false, None).await.unwrap();
    assert!(p.text.contains("via socks"), "{}", p.text);
    assert_eq!(s.circuit(), 0);
    s.new_circuit(0);
    s.new_circuit(0); // a second search racing on the same captcha must not rotate again
    assert_eq!(s.circuit(), 1);
    s.fetch("http://example.com/two", 0, None, false, None).await.unwrap();
    let u = users.lock().unwrap().clone();
    assert_eq!(u.len(), 2, "{u:?}");
    assert!(u[0].starts_with("kestrel-") && u[0].ends_with("-0"), "{u:?}");
    assert!(u[1].ends_with("-1"), "{u:?}");
}

/// Without the Tor box ticked, the proxy URL is used as given (no user name).
#[test]
fn tor_circuits_needs_tor_and_socks5() {
    let c = |proxy: &str, tor: bool| kestrel_search::net::tor_circuits(&Config { proxy: proxy.into(), tor, ..Config::default() });
    assert!(c("socks5h://127.0.0.1:9050", true));
    assert!(!c("socks5h://127.0.0.1:9050", false));
    assert!(!c("http://127.0.0.1:4444", true));
    assert!(!c("socks5h://me:pw@127.0.0.1:9050", true));
}

/// Live, through the local Tor daemon (port 9050): an engine that shows a bot
/// check to the exit must rotate the circuit once and be retried there.
#[tokio::test]
#[ignore = "network: one search over Tor"]
async fn live_tor_captcha_rotates() {
    let cfg = Config { proxy: "socks5h://127.0.0.1:9050".into(), tor: true, engines: vec!["ddg".into(), "bing".into()], timeout_ms: 15_000, ..Config::default() };
    let s = Search::new(cfg).unwrap();
    let r = s.search(&kestrel_search::Query::new("rust programming language")).await.unwrap();
    println!("circuit {} reports {:?} results {}", s.circuit(), r.engines, r.results.len());
    for e in &r.engines {
        let rotated = s.circuit() == 1 && e.error.as_deref().unwrap_or("").contains("new Tor circuit");
        assert!(e.ok || rotated || e.error.as_deref() == Some("timed out"), "{e:?}");
    }
    assert!(!r.results.is_empty());
}

/// A fake HTTP proxy that answers every request with a redirect to `location`
/// and counts the requests it sees.
async fn redirecting_proxy(location: &'static str) -> (u16, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let h = hits.clone();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let h = h.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let _ = s.read(&mut buf).await;
                h.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let _ = s.write_all(format!("HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await;
            });
        }
    });
    (port, hits)
}

/// Through a non-Tor proxy, a name Kestrel can't resolve itself is refused before
/// the proxy sees it (the proxy could resolve it to anything, LAN included).
#[tokio::test]
async fn non_tor_proxy_refuses_unresolvable_names() {
    let (port, hits) = redirecting_proxy("http://example.com/").await;
    let s = Search::new(Config { proxy: format!("http://127.0.0.1:{port}"), ..Config::default() }).unwrap();
    let e = s.fetch("http://kestrel-test.invalid/", 0, None, false, None).await.unwrap_err();
    assert!(format!("{e:#}").contains("does not resolve"), "{e:#}");
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);
}

/// Redirects through a non-Tor proxy are re-checked: one pointing into the LAN is refused.
#[tokio::test]
async fn non_tor_proxy_refuses_redirect_to_private() {
    let (port, hits) = redirecting_proxy("http://192.168.1.1/admin").await;
    let s = Search::new(Config { proxy: format!("http://127.0.0.1:{port}"), ..Config::default() }).unwrap();
    // A literal public IP: no DNS needed, so the test stays offline.
    let e = s.fetch("http://1.1.1.1/", 0, None, false, None).await.unwrap_err();
    assert!(format!("{e:#}").contains("192.168.1.1"), "{e:#}");
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1, "the private target must not be requested");
}

/// Tor: no local lookup (it would leak the name to the local DNS); Tor resolves it.
#[tokio::test]
async fn tor_proxy_does_not_resolve_names_locally() {
    let (port, _users) = fake_socks().await;
    let s = Search::new(Config { proxy: format!("socks5h://127.0.0.1:{port}"), tor: true, ..Config::default() }).unwrap();
    let p = s.fetch("http://kestrel-test.invalid/", 0, None, false, None).await.unwrap();
    assert!(p.text.contains("via socks"), "{}", p.text);
}

/// "Allow private addresses" turns the name check off too.
#[tokio::test]
async fn allow_private_skips_the_name_check() {
    let (port, rx) = fake_proxy().await;
    let s = Search::new(Config { proxy: format!("http://127.0.0.1:{port}"), allow_private_fetch: true, ..Config::default() }).unwrap();
    let r = s.fetch("http://kestrel-test.invalid/", 0, None, false, None).await;
    assert!(r.is_ok(), "{:#}", r.unwrap_err());
    assert!(rx.await.unwrap().contains("kestrel-test.invalid"));
}
