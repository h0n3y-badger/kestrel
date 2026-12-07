//! Search engines. Each one builds a request and parses the response into ranked
//! [`RawHit`]s; parsing is a pure function so it is tested against saved pages.
//!
//! * `ddg`: DuckDuckGo Lite (HTML, POST). Default.
//! * `bing`: Bing HTML. Result links are Bing click-tracking URLs that carry the
//!   target base64-encoded in `u=a1…`; it is decoded locally, no extra request.
//! * `wikipedia`: the MediaWiki search API, a few results.
//! * `mojeek`: Mojeek HTML. Off by default (shows a captcha to some IPs).
//! * `marginalia`: Marginalia's public API (small-web results). Off by default (slow).

use crate::Config;
use scraper::{ElementRef, Selector};
use std::sync::LazyLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Engine {
    Ddg,
    Bing,
    Wikipedia,
    Mojeek,
    Marginalia,
}

pub const ALL: &[Engine] = &[Engine::Ddg, Engine::Bing, Engine::Wikipedia, Engine::Mojeek, Engine::Marginalia];

pub fn names() -> Vec<&'static str> {
    ALL.iter().map(|e| e.name()).collect()
}

impl Engine {
    pub fn from_name(s: &str) -> Option<Self> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "ddg" | "duckduckgo" | "duckduckgo lite" => Self::Ddg,
            "bing" => Self::Bing,
            "wikipedia" | "wiki" => Self::Wikipedia,
            "mojeek" => Self::Mojeek,
            "marginalia" => Self::Marginalia,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Ddg => "ddg",
            Self::Bing => "bing",
            Self::Wikipedia => "wikipedia",
            Self::Mojeek => "mojeek",
            Self::Marginalia => "marginalia",
        }
    }

    /// Merge weight (reciprocal rank fusion).
    pub fn weight(self) -> f64 {
        match self {
            Self::Ddg | Self::Bing => 1.0,
            Self::Mojeek => 0.8,
            Self::Wikipedia => 0.6,
            Self::Marginalia => 0.5,
        }
    }

    pub fn origin(self) -> &'static str {
        match self {
            Self::Ddg => "https://lite.duckduckgo.com/",
            Self::Bing => "https://www.bing.com/",
            Self::Wikipedia => "https://en.wikipedia.org/",
            Self::Mojeek => "https://www.mojeek.com/",
            Self::Marginalia => "https://api.marginalia.nu/",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RawHit {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

#[derive(Debug, Clone)]
pub struct EngineError {
    pub message: String,
    /// Bot check / rate limit: skip this engine for a while.
    pub bench: bool,
}

impl EngineError {
    fn new(m: impl Into<String>) -> Self {
        Self { message: m.into(), bench: false }
    }
    fn blocked(m: impl Into<String>) -> Self {
        Self { message: m.into(), bench: true }
    }
}

type Parsed = Result<Vec<RawHit>, EngineError>;

/// ("en", "US") from "en-US"; ("", "") from "".
fn lang_region(cfg: &Config) -> (String, String) {
    let mut it = cfg.language.split(['-', '_']);
    let l = it.next().unwrap_or("").to_ascii_lowercase();
    let r = it.next().unwrap_or("").to_ascii_uppercase();
    (l, r)
}

fn form(pairs: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new()).extend_pairs(pairs).finish()
}

pub async fn run(client: &reqwest::Client, e: Engine, q: &str, page: u32, cfg: &Config) -> Parsed {
    let (lang, region) = lang_region(cfg);
    let req = match e {
        Engine::Ddg => {
            let kl = if lang.is_empty() { "wt-wt".to_string() } else { format!("{}-{}", region.to_ascii_lowercase(), lang) };
            let kp = match cfg.safesearch {
                0 => "-2",
                2 => "1",
                _ => "-1",
            };
            let s = ((page - 1) * 10).to_string();
            let dc = ((page - 1) * 10 + 1).to_string();
            let mut p = vec![("q", q), ("kl", kl.as_str()), ("kp", kp)];
            if page > 1 {
                p.extend([("s", s.as_str()), ("dc", dc.as_str()), ("v", "l"), ("o", "json"), ("api", "d.js")]);
            }
            client
                .post("https://lite.duckduckgo.com/lite/")
                .header("Content-Type", "application/x-www-form-urlencoded")
                .header("Referer", "https://lite.duckduckgo.com/")
                .body(form(&p))
        }
        Engine::Bing => {
            let first = ((page - 1) * 10 + 1).to_string();
            let adlt = match cfg.safesearch {
                0 => "off",
                2 => "strict",
                _ => "moderate",
            };
            let mut p = vec![("q", q), ("adlt", adlt)];
            if page > 1 {
                p.push(("first", first.as_str()));
            }
            if !lang.is_empty() {
                p.push(("setlang", lang.as_str()));
            }
            if !region.is_empty() {
                p.push(("cc", region.as_str()));
            }
            let al = if lang.is_empty() { "en".to_string() } else { cfg.language.clone() };
            client.get(format!("https://www.bing.com/search?{}", form(&p))).header("Accept-Language", al)
        }
        Engine::Wikipedia => {
            let l = if lang.is_empty() { "en" } else { lang.as_str() };
            let off = ((page - 1) * 3).to_string();
            let p = [
                ("action", "query"),
                ("list", "search"),
                ("srsearch", q),
                ("srlimit", "3"),
                ("sroffset", off.as_str()),
                ("srprop", "snippet"),
                ("format", "json"),
                ("utf8", "1"),
            ];
            // Wikimedia asks API clients for a descriptive User-Agent.
            client.get(format!("https://{l}.wikipedia.org/w/api.php?{}", form(&p))).header("User-Agent", "kestrel-search/0.1 (metasearch)")
        }
        Engine::Mojeek => {
            let s = ((page - 1) * 10 + 1).to_string();
            let safe = if cfg.safesearch > 0 { "1" } else { "0" };
            let mut p = vec![("q", q), ("safe", safe)];
            if page > 1 {
                p.push(("s", s.as_str()));
            }
            if !lang.is_empty() {
                p.push(("lb", lang.as_str()));
            }
            client.get(format!("https://www.mojeek.com/search?{}", form(&p)))
        }
        Engine::Marginalia => {
            let path: String = url::form_urlencoded::byte_serialize(q.as_bytes()).collect::<String>().replace('+', "%20");
            client.get(format!("https://api.marginalia.nu/public/search/{path}?count=10&page={page}"))
        }
    };
    let resp = req.send().await.map_err(|e| EngineError::new(short_err(&e)))?;
    let status = resp.status().as_u16();
    let lang_for_wiki = if lang.is_empty() { "en".to_string() } else { lang };
    let body = resp.text().await.map_err(|e| EngineError::new(short_err(&e)))?;
    match status {
        200 => {}
        429 => return Err(EngineError::blocked("rate limited (HTTP 429)")),
        202 | 403 if e == Engine::Ddg => return Err(EngineError::blocked(format!("bot check (HTTP {status})"))),
        403 => return Err(EngineError::blocked("refused (HTTP 403)")),
        s => return Err(EngineError::new(format!("HTTP {s}"))),
    }
    match e {
        Engine::Ddg => parse_ddg(&body),
        Engine::Bing => parse_bing(&body),
        Engine::Wikipedia => parse_wikipedia(&body, &lang_for_wiki),
        Engine::Mojeek => parse_mojeek(&body),
        Engine::Marginalia => parse_marginalia(&body),
    }
}

fn short_err(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "timed out".into()
    } else if e.is_connect() {
        "could not connect".into()
    } else {
        let mut s = e.to_string();
        s.truncate(160);
        s
    }
}

fn sel(s: &str) -> Selector {
    Selector::parse(s).unwrap()
}

/// Text of an element with whitespace collapsed.
pub(crate) fn text_of(el: ElementRef) -> String {
    collapse(&el.text().collect::<String>())
}

pub(crate) fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn looks_like_captcha(body: &str) -> bool {
    let head = &body[..body.floor_char_boundary(4000)].to_ascii_lowercase();
    head.contains("<title>captcha") || head.contains("anomaly-modal") || head.contains("challenge-form") || head.contains("unusual traffic")
}

pub fn parse_ddg(body: &str) -> Parsed {
    static LINK: LazyLock<Selector> = LazyLock::new(|| sel("a.result-link"));
    static ROW: LazyLock<Selector> = LazyLock::new(|| sel("tr"));
    static SNIP: LazyLock<Selector> = LazyLock::new(|| sel("td.result-snippet"));
    if body.contains("anomaly-modal") || body.contains("anomaly.js") {
        return Err(EngineError::blocked("bot check"));
    }
    let doc = crate::extract::parse_document(body);
    let mut out = Vec::new();
    // Each result is a run of <tr>: link row, snippet row, url row. Walk the rows in
    // order and attach a snippet to the latest link.
    for row in doc.select(&ROW) {
        if let Some(a) = row.select(&LINK).next() {
            if row.value().attr("class").is_some_and(|c| c.contains("sponsored")) {
                continue;
            }
            let Some(href) = a.value().attr("href") else { continue };
            // Ads go through duckduckgo.com/y.js
            if href.contains("duckduckgo.com/y.js") || href.starts_with('/') {
                continue;
            }
            out.push(RawHit { title: text_of(a), url: href.to_string(), snippet: String::new() });
        } else if let Some(s) = row.select(&SNIP).next()
            && let Some(last) = out.last_mut()
            && last.snippet.is_empty()
        {
            last.snippet = text_of(s);
        }
    }
    if out.is_empty() && looks_like_captcha(body) {
        return Err(EngineError::blocked("bot check"));
    }
    Ok(out)
}

/// Bing wraps result links as bing.com/ck/a?…&u=a1<base64url of target>.
pub fn bing_target(href: &str) -> Option<String> {
    if !href.contains("bing.com/ck/a") {
        return Some(href.to_string()).filter(|h| h.starts_with("http"));
    }
    let u = url::Url::parse(href).ok()?;
    let v = u.query_pairs().find(|(k, _)| k == "u")?.1.into_owned();
    let enc = v.strip_prefix("a1")?;
    let bytes = base64url_decode(enc)?;
    String::from_utf8(bytes).ok().filter(|s| s.starts_with("http"))
}

fn base64url_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' => break,
            _ => return None,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

pub fn parse_bing(body: &str) -> Parsed {
    static ITEM: LazyLock<Selector> = LazyLock::new(|| sel("li.b_algo"));
    static TITLE: LazyLock<Selector> = LazyLock::new(|| sel("h2 a"));
    static SNIP: LazyLock<Selector> = LazyLock::new(|| sel(".b_caption p, p.b_lineclamp1, p.b_lineclamp2, p.b_lineclamp3, p.b_lineclamp4, .b_algoSlug"));
    let doc = crate::extract::parse_document(body);
    let mut out = Vec::new();
    for li in doc.select(&ITEM) {
        let Some(a) = li.select(&TITLE).next() else { continue };
        let Some(url) = a.value().attr("href").and_then(bing_target) else { continue };
        let snippet = li
            .select(&SNIP)
            .next()
            .map(|p| {
                // drop the "Read more" link and the "Web" label Bing appends
                let t: String = p
                    .children()
                    .filter_map(|n| match n.value() {
                        scraper::Node::Text(t) => Some(t.to_string()),
                        scraper::Node::Element(e) if e.name() != "a" => ElementRef::wrap(n).map(|e| e.text().collect::<String>()),
                        _ => None,
                    })
                    .collect();
                collapse(&t).trim_start_matches("Web ").to_string()
            })
            .unwrap_or_default();
        out.push(RawHit { title: text_of(a), url, snippet });
    }
    if out.is_empty() && (looks_like_captcha(body) || body.contains("b_captcha") || body.contains("/challenge")) {
        return Err(EngineError::blocked("bot check"));
    }
    Ok(out)
}

pub fn parse_wikipedia(body: &str, lang: &str) -> Parsed {
    let v: serde_json::Value = serde_json::from_str(body).map_err(|e| EngineError::new(format!("bad JSON: {e}")))?;
    let items = v["query"]["search"].as_array().cloned().unwrap_or_default();
    Ok(items
        .iter()
        .filter_map(|it| {
            let title = it["title"].as_str()?.to_string();
            let path: String = url::form_urlencoded::byte_serialize(title.replace(' ', "_").as_bytes()).collect();
            let path = path.replace("%2F", "/").replace("%3A", ":").replace("%28", "(").replace("%29", ")");
            let snippet = strip_tags(it["snippet"].as_str().unwrap_or(""));
            Some(RawHit { url: format!("https://{lang}.wikipedia.org/wiki/{path}"), title: format!("{title} - Wikipedia"), snippet })
        })
        .collect())
}

pub fn parse_mojeek(body: &str) -> Parsed {
    static ITEM: LazyLock<Selector> = LazyLock::new(|| sel("ul.results-standard > li"));
    static TITLE: LazyLock<Selector> = LazyLock::new(|| sel("h2 a, a.title"));
    static SNIP: LazyLock<Selector> = LazyLock::new(|| sel("p.s"));
    if looks_like_captcha(body) {
        return Err(EngineError::blocked("captcha"));
    }
    let doc = crate::extract::parse_document(body);
    Ok(doc
        .select(&ITEM)
        .filter_map(|li| {
            let a = li.select(&TITLE).next()?;
            let url = a.value().attr("href")?.to_string();
            url.starts_with("http").then(|| RawHit {
                title: text_of(a),
                url,
                snippet: li.select(&SNIP).next().map(text_of).unwrap_or_default(),
            })
        })
        .collect())
}

pub fn parse_marginalia(body: &str) -> Parsed {
    let v: serde_json::Value = serde_json::from_str(body).map_err(|e| EngineError::new(format!("bad JSON: {e}")))?;
    let items = v["results"].as_array().cloned().unwrap_or_default();
    Ok(items
        .iter()
        .filter_map(|it| {
            Some(RawHit {
                url: it["url"].as_str()?.to_string(),
                title: collapse(it["title"].as_str().unwrap_or("")),
                snippet: collapse(it["description"].as_str().unwrap_or("")),
            })
        })
        .collect())
}

/// Remove tags and decode the few entities the MediaWiki API emits in snippets.
fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    collapse(&out.replace("&quot;", "\"").replace("&#039;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    #[test]
    fn ddg_lite() {
        let r = parse_ddg(&fixture("ddg.html")).unwrap();
        assert_eq!(r.len(), 10);
        assert_eq!(r[0].url, "https://rust-lang.github.io/async-book/08_ecosystem/00_chapter.html");
        assert_eq!(r[0].title, "The Async Ecosystem - Asynchronous Programming in Rust");
        assert!(r[0].snippet.starts_with("Learn about async runtimes"), "{}", r[0].snippet);
        assert!(r.iter().all(|h| !h.snippet.is_empty() && h.url.starts_with("https://")));
    }

    #[test]
    fn bing_html() {
        let r = parse_bing(&fixture("bing.html")).unwrap();
        assert!(r.len() >= 8, "{}", r.len());
        assert_eq!(r[0].url, "https://rust-lang.github.io/async-book/08_ecosystem/00_chapter.html");
        assert_eq!(r[0].title, "The Async Ecosystem - Asynchronous Programming in Rust");
        assert!(r[0].snippet.starts_with("The Async Ecosystem Rust currently"), "{}", r[0].snippet);
        assert!(!r[0].snippet.contains("Read more"));
        assert!(r.iter().all(|h| h.url.starts_with("http") && !h.url.contains("bing.com/ck")));
    }

    #[test]
    fn wikipedia_api() {
        let r = parse_wikipedia(&fixture("wiki.json"), "en").unwrap();
        assert_eq!(r[0].url, "https://en.wikipedia.org/wiki/Tokio_(software)");
        assert!(r[0].snippet.contains("Rust through its built-in runtime"), "{}", r[0].snippet);
        assert!(!r[0].snippet.contains('<'));
    }

    #[test]
    fn mojeek_captcha_benches() {
        let e = parse_mojeek(&fixture("mojeek-captcha.html")).unwrap_err();
        assert!(e.bench);
    }

    #[test]
    fn bing_decode() {
        assert_eq!(bing_target("https://www.bing.com/ck/a?!&&p=x&u=a1aHR0cHM6Ly90b2tpby5ycy8&ntb=1").as_deref(), Some("https://tokio.rs/"));
        assert_eq!(bing_target("https://example.com/").as_deref(), Some("https://example.com/"));
        assert_eq!(bing_target("/images/search"), None);
    }
}
