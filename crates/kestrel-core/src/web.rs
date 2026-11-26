//! The in-process kestrel-search instance behind the `web_search` / `web_fetch`
//! tools. Kept across turns so its connections, cache and engine benching
//! persist; rebuilt when the web settings change.

use anyhow::Result;
use kestrel_search::{Config, Search};
use regex::Regex;
use std::collections::HashSet;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct WebSlot {
    slot: Mutex<Option<(Config, Arc<Search>)>>,
    warmed: Mutex<Option<Instant>>,
}

impl WebSlot {
    pub fn get(&self, cfg: &Config) -> Result<Arc<Search>> {
        let mut g = self.slot.lock().unwrap();
        if let Some((c, s)) = g.as_ref()
            && c == cfg
        {
            return Ok(s.clone());
        }
        let s = Arc::new(Search::new(cfg.clone())?);
        *g = Some((cfg.clone(), s.clone()));
        *self.warmed.lock().unwrap() = None;
        Ok(s)
    }

    /// At the start of a turn that may search: open connections to the engines in
    /// the background (DNS + TCP + TLS, ~100 ms direct, seconds over Tor) while the
    /// model is still reading the prompt. At most once a minute, since idle pooled
    /// connections stay open for 90 s.
    pub fn prewarm(&self, cfg: &Config) {
        let Ok(s) = self.get(cfg) else { return };
        {
            let mut w = self.warmed.lock().unwrap();
            if w.is_some_and(|t| t.elapsed() < Duration::from_secs(60)) {
                return;
            }
            *w = Some(Instant::now());
        }
        tokio::spawn(async move { s.warm_up().await });
    }
}

static URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"https?://[^\s<>"'`)\]]+"#).unwrap());

/// http(s) URLs in a text, trailing punctuation trimmed.
pub fn urls_in(text: &str) -> Vec<String> {
    URL.find_iter(text).map(|m| m.as_str().trim_end_matches(['.', ',', ';', ':', '!', '?']).to_string()).collect()
}

/// Same-page key for "was this URL shown to the model already".
pub fn url_key(u: &str) -> String {
    kestrel_search::merge::url_key(u)
}

pub fn seen_set<'a>(texts: impl Iterator<Item = &'a str>) -> HashSet<String> {
    texts.flat_map(urls_in).map(|u| url_key(&u)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_urls() {
        assert_eq!(urls_in("see https://a.com/x. and (http://b.org/y?z=1), done"), vec!["https://a.com/x", "http://b.org/y?z=1"]);
        assert_eq!(url_key("https://www.a.com/x/"), url_key("http://a.com/x#frag"));
    }
}
