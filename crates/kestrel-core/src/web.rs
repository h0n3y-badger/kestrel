//! The in-process kestrel-search instance behind the `web_search` / `web_fetch`
//! tools. Kept across turns so its connections, cache and engine benching
//! persist; rebuilt when the web settings change.

use anyhow::Result;
use kestrel_search::{Config, Search};
use regex::Regex;
use std::collections::HashSet;
use std::sync::{Arc, LazyLock, Mutex};

#[derive(Default)]
pub struct WebSlot(Mutex<Option<(Config, Arc<Search>)>>);

impl WebSlot {
    pub fn get(&self, cfg: &Config) -> Result<Arc<Search>> {
        let mut g = self.0.lock().unwrap();
        if let Some((c, s)) = g.as_ref()
            && c == cfg
        {
            return Ok(s.clone());
        }
        let s = Arc::new(Search::new(cfg.clone())?);
        *g = Some((cfg.clone(), s.clone()));
        Ok(s)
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
