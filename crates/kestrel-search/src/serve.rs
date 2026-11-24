//! Minimal localhost HTTP service: a plain results page for browsers and a
//! SearXNG-compatible `/search?q=…&format=json`, so tools written for SearXNG
//! (Open WebUI, existing SearXNG MCP servers, scripts) can point at it unchanged.
//! GET only, one request per connection, no keep-alive.

use crate::{Query, Search, format_page};
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub async fn serve(search: Arc<Search>, listen: &str) -> anyhow::Result<()> {
    let l = TcpListener::bind(listen).await?;
    eprintln!("kestrel-search listening on http://{}", l.local_addr()?);
    let warm = search.clone();
    tokio::spawn(async move { warm.warm_up().await });
    loop {
        let (sock, _) = l.accept().await?;
        let s = search.clone();
        tokio::spawn(async move {
            let _ = handle(s, sock).await;
        });
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

async fn respond(sock: &mut TcpStream, status: &str, ctype: &str, body: &str) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n\r\n",
        body.len()
    );
    sock.write_all(head.as_bytes()).await?;
    sock.write_all(body.as_bytes()).await?;
    sock.shutdown().await
}

const PAGE_HEAD: &str = r#"<!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="referrer" content="no-referrer"><style>body{font:16px/1.45 system-ui,sans-serif;max-width:46rem;margin:1.5rem auto;padding:0 1rem;background:#fff;color:#222}@media(prefers-color-scheme:dark){body{background:#16161c;color:#ddd}a{color:#8ab4f8}}input{font:inherit;width:70%;padding:.4rem}.r{margin:1.1rem 0}.u{color:#3a7;font-size:.85em;word-break:break-all}.s{margin:.2rem 0}.e{font-size:.8em;opacity:.7}</style>"#;

async fn handle(search: Arc<Search>, mut sock: TcpStream) -> anyhow::Result<()> {
    let mut buf = vec![0u8; 8192];
    let mut n = 0;
    loop {
        let r = tokio::time::timeout(std::time::Duration::from_secs(5), sock.read(&mut buf[n..])).await??;
        if r == 0 {
            return Ok(());
        }
        n += r;
        if buf[..n].windows(4).any(|w| w == b"\r\n\r\n") || n == buf.len() {
            break;
        }
    }
    let head = String::from_utf8_lossy(&buf[..n]);
    let line = head.lines().next().unwrap_or("");
    let mut parts = line.split(' ');
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or("/"));
    if method != "GET" && method != "HEAD" {
        return Ok(respond(&mut sock, "405 Method Not Allowed", "text/plain", "GET only\n").await?);
    }
    let u = url::Url::parse(&format!("http://localhost{target}"))?;
    let q: HashMap<String, String> = u.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
    match u.path() {
        "/healthz" => respond(&mut sock, "200 OK", "text/plain", "ok\n").await?,
        "/" => {
            let body = format!(r#"{PAGE_HEAD}<title>kestrel-search</title><form action="/search"><input name="q" autofocus placeholder="Search"> <button>Search</button></form>"#);
            respond(&mut sock, "200 OK", "text/html; charset=utf-8", &body).await?
        }
        "/search" => {
            let text = q.get("q").cloned().unwrap_or_default();
            let mut query = Query::new(text.clone());
            query.page = q.get("pageno").and_then(|p| p.parse().ok()).unwrap_or(1);
            query.engines = q.get("engines").map(|e| e.split(',').map(str::to_string).collect());
            let r = search.search(&query).await;
            if q.get("format").map(String::as_str) == Some("json") {
                let body = match r {
                    Ok(r) => json!({
                        "query": r.query,
                        "number_of_results": r.results.len(),
                        "results": r.results.iter().map(|h| json!({
                            "url": h.url, "title": h.title, "content": h.snippet,
                            "engine": h.engines.first(), "engines": h.engines, "score": h.score, "category": "general"
                        })).collect::<Vec<_>>(),
                        "answers": [], "corrections": [], "infoboxes": [], "suggestions": [],
                        "unresponsive_engines": r.engines.iter().filter(|e| !e.ok).map(|e| json!([e.engine, e.error])).collect::<Vec<_>>(),
                        "cached": r.cached, "ms": r.ms,
                    }),
                    Err(e) => json!({"query": text, "results": [], "error": format!("{e:#}")}),
                };
                respond(&mut sock, "200 OK", "application/json", &body.to_string()).await?
            } else {
                let mut body = format!(
                    r#"{PAGE_HEAD}<title>{} - kestrel-search</title><form action="/search"><input name="q" value="{}"> <button>Search</button></form>"#,
                    esc(&text),
                    esc(&text)
                );
                match r {
                    Ok(r) => {
                        for h in &r.results {
                            body.push_str(&format!(
                                r#"<div class="r"><a href="{}" rel="noreferrer">{}</a><div class="u">{}</div><div class="s">{}</div><div class="e">{}</div></div>"#,
                                esc(&h.url),
                                esc(&h.title),
                                esc(&h.url),
                                esc(&h.snippet),
                                esc(&h.engines.join(", "))
                            ));
                        }
                        body.push_str(&format!(
                            r#"<p class="e">{} ms{} · {}</p>"#,
                            r.ms,
                            if r.cached { " (cached)" } else { "" },
                            r.engines.iter().map(|e| format!("{} {}", e.engine, if e.ok { format!("{} in {} ms", e.results, e.ms) } else { esc(e.error.as_deref().unwrap_or("failed")) })).collect::<Vec<_>>().join(" · ")
                        ));
                        if r.page < 20 && !r.results.is_empty() {
                            let next: String = url::form_urlencoded::Serializer::new(String::new()).append_pair("q", &text).append_pair("pageno", &(r.page + 1).to_string()).finish();
                            body.push_str(&format!(r#"<p><a href="/search?{next}">Next page</a></p>"#));
                        }
                    }
                    Err(e) => body.push_str(&format!("<p>{}</p>", esc(&format!("{e:#}")))),
                }
                respond(&mut sock, "200 OK", "text/html; charset=utf-8", &body).await?
            }
        }
        "/fetch" => {
            let Some(url) = q.get("url") else { return Ok(respond(&mut sock, "400 Bad Request", "text/plain", "missing url\n").await?) };
            let off = q.get("offset").and_then(|o| o.parse().ok()).unwrap_or(0);
            match search.fetch(url, off, q.get("max_chars").and_then(|m| m.parse().ok()), q.contains_key("links"), q.get("query").map(String::as_str)).await {
                Ok(p) if q.get("format").map(String::as_str) == Some("json") => respond(&mut sock, "200 OK", "application/json", &serde_json::to_string(&p)?).await?,
                Ok(p) => respond(&mut sock, "200 OK", "text/plain; charset=utf-8", &format_page(&p)).await?,
                Err(e) => respond(&mut sock, "502 Bad Gateway", "text/plain", &format!("{e:#}\n")).await?,
            }
        }
        _ => respond(&mut sock, "404 Not Found", "text/plain", "not found\n").await?,
    }
    Ok(())
}
