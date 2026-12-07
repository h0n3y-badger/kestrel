//! Reading one web page as text for a model, with a size cap, a public-address
//! guard and a short cache so reading a long page in parts downloads it once.

use crate::{Config, cache::Ttl, extract, net};
use anyhow::{Result, bail};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::sync::RwLock;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Page {
    /// Final URL after redirects.
    pub url: String,
    pub title: String,
    pub content_type: String,
    /// The requested slice of the text.
    pub text: String,
    /// Character offset of `text` in the whole page.
    pub offset: usize,
    pub total_chars: usize,
    pub links: Vec<(String, String)>,
    /// Text holds only the passages matching a query, not a contiguous slice.
    #[serde(default)]
    pub focused: bool,
}

#[derive(Clone)]
struct Full {
    url: String,
    title: String,
    content_type: String,
    text: String,
    links: Vec<(String, String)>,
}

pub struct Fetcher {
    client: RwLock<reqwest::Client>,
    allow_private: bool,
    /// Check host names before each request and redirect (non-Tor proxy).
    guard_names: bool,
    max_bytes: usize,
    cache: Ttl<Full>,
    /// Pages whose HTML could not be parsed in time, so asking again doesn't
    /// start another (unstoppable) parse.
    failed: Ttl<String>,
}

impl Fetcher {
    pub fn new(cfg: &Config, circuit: u64) -> Result<Self> {
        Ok(Self {
            client: RwLock::new(net::fetch_client(cfg, circuit)?),
            allow_private: cfg.allow_private_fetch,
            guard_names: net::proxy_name_guard(cfg),
            max_bytes: cfg.fetch_max_bytes,
            cache: Ttl::new(32, Duration::from_secs(600)),
            failed: Ttl::new(64, Duration::from_secs(600)),
        })
    }

    /// Use another client from now on (a new Tor circuit). Cached pages stay.
    pub fn set_client(&self, c: reqwest::Client) {
        *self.client.write().unwrap() = c;
    }

    pub async fn fetch(&self, raw: &str, offset: usize, max_chars: usize, links: bool, query: Option<&str>) -> Result<Page> {
        let raw = raw.trim();
        let raw = if raw.contains("://") { raw.to_string() } else { format!("https://{raw}") };
        let u = url::Url::parse(&raw).map_err(|e| anyhow::anyhow!("bad URL {raw}: {e}"))?;
        net::check_url(&u, self.allow_private).map_err(anyhow::Error::msg)?;
        let key = format!("{u}\u{1}{links}");
        let full = match self.cache.get(&key) {
            Some(f) => f,
            None => {
                if let Some(msg) = self.failed.get(&key) {
                    bail!("{msg}");
                }
                let f = self.download(u, links, &key).await?;
                self.cache.put(key, f.clone());
                f
            }
        };
        let total = full.text.chars().count();
        if let Some(q) = query.map(str::trim).filter(|q| !q.is_empty())
            && total > max_chars
        {
            return Ok(Page {
                url: full.url,
                title: full.title,
                content_type: full.content_type,
                text: focus(&full.text, q, max_chars),
                offset: 0,
                total_chars: total,
                links: full.links,
                focused: true,
            });
        }
        let text: String = full.text.chars().skip(offset).take(max_chars).collect();
        // End on a line or sentence boundary when one is near, so parts join cleanly.
        let text = if offset + text.chars().count() < total {
            let cut = text.rfind("\n\n").filter(|i| *i > text.len() * 3 / 4).or_else(|| text.rfind(". ").filter(|i| *i > text.len() * 3 / 4).map(|i| i + 1));
            match cut {
                Some(i) => text[..i].to_string(),
                None => text,
            }
        } else {
            text
        };
        Ok(Page {
            url: full.url,
            title: full.title,
            content_type: full.content_type,
            text,
            offset: offset.min(total),
            total_chars: total,
            links: if offset == 0 { full.links } else { Vec::new() },
            focused: false,
        })
    }

    async fn download(&self, u: url::Url, links: bool, key: &str) -> Result<Full> {
        let client = self.client.read().unwrap().clone();
        let mut u = u;
        let mut redirects = 0;
        let resp = loop {
            if self.guard_names {
                net::check_name(&u).await.map_err(anyhow::Error::msg)?;
            }
            let resp = client
                .get(u.clone())
                .header("Accept", "text/html,application/xhtml+xml,text/plain;q=0.9,application/json;q=0.8,*/*;q=0.5")
                .header("Accept-Language", "en-US,en;q=0.7")
                .send()
                .await
                .map_err(|e| anyhow::anyhow!("could not fetch {u}: {}", root_cause(&e)))?;
            // With guard_names the client doesn't follow redirects (see net::fetch_client):
            // follow them here, checking each target like the first URL.
            if !(self.guard_names && resp.status().is_redirection()) {
                break resp;
            }
            let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok()) else { break resp };
            redirects += 1;
            if redirects > 6 {
                bail!("{u}: too many redirects");
            }
            let next = u.join(loc).map_err(|e| anyhow::anyhow!("{u} redirected to a bad URL {loc}: {e}"))?;
            net::check_url(&next, self.allow_private).map_err(anyhow::Error::msg)?;
            u = next;
        };
        let status = resp.status();
        let final_url = resp.url().clone();
        let ct = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_ascii_lowercase();
        if !status.is_success() {
            bail!("{final_url} answered HTTP {}", status.as_u16());
        }
        let kind = ct.split(';').next().unwrap_or("").trim().to_string();
        let texty = kind.is_empty()
            || kind.starts_with("text/")
            || kind.contains("html")
            || kind.contains("xml")
            || kind.contains("json")
            || kind.contains("javascript")
            || kind == "application/x-sh";
        if !texty {
            bail!("{final_url} is {kind}, not a text page; only HTML and text can be read");
        }
        if let Some(n) = resp.content_length()
            && n as usize > self.max_bytes
        {
            bail!("{final_url} is {} KB, over the {} KB limit", n / 1024, self.max_bytes / 1024);
        }
        let mut body = Vec::new();
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| anyhow::anyhow!("download of {final_url} failed: {}", root_cause(&e)))?;
            if body.len() + chunk.len() > self.max_bytes {
                let room = self.max_bytes - body.len();
                body.extend_from_slice(&chunk[..room]);
                break;
            }
            body.extend_from_slice(&chunk);
        }
        let text = decode(&body, &ct);
        let is_html = kind.contains("html") || (kind.is_empty() && text.trim_start().starts_with('<'));
        if is_html {
            // Parsing a few MB of HTML takes tens of ms, so keep it off the async
            // workers. extract() cuts hostile deep nesting (html5ever is quadratic
            // in it) before parsing; the timeout is a backstop, and since it can't
            // stop the blocking parse, a failure is remembered for the cache TTL.
            let base = final_url.clone();
            let job = tokio::task::spawn_blocking(move || extract::extract(&text, Some(&base), links));
            let fail = |msg: String| {
                self.failed.put(key.to_string(), msg.clone());
                anyhow::anyhow!(msg)
            };
            let e = match tokio::time::timeout(Duration::from_secs(5), job).await {
                Ok(r) => r.map_err(|e| fail(format!("reading {final_url} failed: {e}")))?,
                Err(_) => return Err(fail(format!("{final_url} is too complex to read (HTML parsing took over 5 s)"))),
            };
            Ok(Full { url: final_url.to_string(), title: e.title, content_type: kind, text: e.text, links: e.links })
        } else {
            Ok(Full { url: final_url.to_string(), title: String::new(), content_type: kind, text, links: Vec::new() })
        }
    }
}

fn terms(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric()).filter(|w| w.chars().count() > 2).map(str::to_lowercase).collect()
}

/// The passages of `text` most relevant to `query` (BM25-style over blocks), in
/// page order, within `max_chars`. Headings stay attached to the block after them.
pub fn focus(text: &str, query: &str, max_chars: usize) -> String {
    let q: Vec<String> = {
        let mut t = terms(query);
        t.sort();
        t.dedup();
        t
    };
    // Blocks: paragraphs, with a heading merged into the paragraph that follows it.
    let mut blocks: Vec<String> = Vec::new();
    let mut pending_heading = String::new();
    for b in text.split("\n\n").map(str::trim).filter(|b| !b.is_empty()) {
        if b.starts_with('#') && b.lines().count() == 1 {
            pending_heading = b.to_string();
            continue;
        }
        let mut block = std::mem::take(&mut pending_heading);
        if !block.is_empty() {
            block.push_str("\n\n");
        }
        block.push_str(b);
        blocks.push(block);
    }
    if q.is_empty() || blocks.is_empty() {
        return text.chars().take(max_chars).collect();
    }
    let toks: Vec<Vec<String>> = blocks.iter().map(|b| terms(b)).collect();
    let n = blocks.len() as f64;
    let avg = toks.iter().map(|t| t.len()).sum::<usize>() as f64 / n;
    let idf: Vec<f64> = q
        .iter()
        .map(|t| {
            let df = toks.iter().filter(|bt| bt.iter().any(|w| w.starts_with(t.as_str()))).count() as f64;
            ((n - df + 0.5) / (df + 0.5) + 1.0).ln()
        })
        .collect();
    let mut scored: Vec<(usize, f64)> = toks
        .iter()
        .enumerate()
        .map(|(i, bt)| {
            let len = bt.len() as f64;
            let s: f64 = q
                .iter()
                .zip(&idf)
                .map(|(t, idf)| {
                    let tf = bt.iter().filter(|w| w.starts_with(t.as_str())).count() as f64;
                    idf * tf * 2.2 / (tf + 1.2 * (0.25 + 0.75 * len / avg.max(1.0)))
                })
                .sum();
            (i, s)
        })
        .filter(|(_, s)| *s > 0.0)
        .collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut keep = Vec::new();
    let mut used = 0;
    for (i, _) in scored {
        let len = blocks[i].chars().count();
        if used + len > max_chars {
            if keep.is_empty() {
                keep.push(i); // one oversized block: truncated below
            }
            continue;
        }
        used += len + 6;
        keep.push(i);
    }
    if keep.is_empty() {
        return format!("(no passage mentions: {query})\n\n{}", text.chars().take(max_chars / 2).collect::<String>());
    }
    keep.sort();
    let mut out = String::new();
    let mut last: Option<usize> = None;
    for i in keep {
        if !out.is_empty() {
            out.push_str(if last == Some(i.wrapping_sub(1)) { "\n\n" } else { "\n\n[…]\n\n" });
        }
        out.push_str(&blocks[i]);
        last = Some(i);
    }
    out.chars().take(max_chars).collect()
}

/// UTF-8 (lossy); Latin-1 when the server says so.
fn decode(body: &[u8], ct: &str) -> String {
    if ct.contains("iso-8859-1") || ct.contains("latin1") || ct.contains("windows-1252") {
        body.iter().map(|&b| b as char).collect()
    } else {
        String::from_utf8_lossy(body).into_owned()
    }
}

fn root_cause(e: &(dyn std::error::Error + 'static)) -> String {
    let mut cur: &dyn std::error::Error = e;
    let mut msg = cur.to_string();
    while let Some(next) = cur.source() {
        msg = next.to_string();
        cur = next;
    }
    if e.to_string().contains("timed out") || msg.contains("timed out") {
        return "timed out".into();
    }
    msg
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One-shot HTTP server on 127.0.0.1 answering every request with `body`.
    pub(crate) async fn serve_once(body: String) -> std::net::SocketAddr {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let body = body.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = s.read(&mut buf).await;
                    let head = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                    let _ = s.write_all(head.as_bytes()).await;
                    let _ = s.write_all(body.as_bytes()).await;
                });
            }
        });
        addr
    }

    #[tokio::test]
    async fn deeply_nested_page_is_cut_quickly() {
        let page = format!("<html><body><p>Start of the page.</p>{}deep{}</body></html>", "<div>".repeat(200_000), "</div>".repeat(200_000));
        let addr = serve_once(page).await;
        let cfg = Config { allow_private_fetch: true, ..Config::default() };
        let f = Fetcher::new(&cfg, 0).unwrap();
        let t = std::time::Instant::now();
        let p = f.fetch(&format!("http://{addr}/"), 0, 2000, false, None).await.unwrap();
        assert!(t.elapsed() < Duration::from_secs(5), "took {:?}", t.elapsed());
        assert!(p.text.starts_with("Start of the page."), "{}", p.text);
        assert!(p.text.contains("nested too deeply"), "{}", p.text);
    }

    #[test]
    fn focus_picks_relevant_passages() {
        let text = "# Intro\n\nWelcome to the docs.\n\n# Install\n\nRun cargo add tokio to install it.\n\nUnrelated filler paragraph about weather.\n\n# Spawning\n\nUse tokio::spawn to start a task on the runtime.";
        let f = focus(text, "how to spawn a task", 200);
        assert!(f.contains("# Spawning\n\nUse tokio::spawn"), "{f}");
        assert!(!f.contains("weather"), "{f}");
    }
}
