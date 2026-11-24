//! Merging engine result lists: URL normalization for de-duplication and
//! weighted reciprocal rank fusion.

use crate::Hit;
use crate::engines::{Engine, RawHit};
use std::collections::HashMap;

/// RRF constant; small because lists are short (10 results).
const K: f64 = 10.0;

const TRACKING: &[&str] = &["fbclid", "gclid", "dclid", "msclkid", "mc_cid", "mc_eid", "yclid", "_hsenc", "_hsmi", "ref_src", "igshid"];

/// Key under which two URLs count as the same result.
pub fn url_key(raw: &str) -> String {
    let Ok(mut u) = url::Url::parse(raw.trim()) else { return raw.trim().to_lowercase() };
    u.set_fragment(None);
    let kept: Vec<(String, String)> = u
        .query_pairs()
        .filter(|(k, _)| !k.starts_with("utm_") && !TRACKING.contains(&k.as_ref()))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let host = u.host_str().unwrap_or("").trim_start_matches("www.").trim_start_matches("m.").to_lowercase();
    let path = u.path().trim_end_matches('/').trim_end_matches("/index.html").to_string();
    let mut key = format!("{host}{path}");
    if !kept.is_empty() {
        key.push('?');
        key.push_str(&kept.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&"));
    }
    key
}

/// Clean URL to show: tracking parameters and fragments removed.
pub fn clean_url(raw: &str) -> String {
    let Ok(mut u) = url::Url::parse(raw.trim()) else { return raw.trim().to_string() };
    let kept: Vec<(String, String)> = u
        .query_pairs()
        .filter(|(k, _)| !k.starts_with("utm_") && !TRACKING.contains(&k.as_ref()))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if kept.is_empty() {
        u.set_query(None);
    } else {
        u.query_pairs_mut().clear().extend_pairs(kept);
    }
    u.set_fragment(None);
    u.to_string()
}

pub fn fuse(lists: &[(Engine, Vec<RawHit>)], max: usize) -> Vec<Hit> {
    let mut by_key: HashMap<String, usize> = HashMap::new();
    let mut hits: Vec<(Hit, f64)> = Vec::new(); // (hit, best single-engine rank score) for ties
    for (engine, list) in lists {
        for (rank, r) in list.iter().enumerate() {
            if r.url.is_empty() {
                continue;
            }
            let s = engine.weight() / (K + rank as f64 + 1.0);
            let key = url_key(&r.url);
            match by_key.get(&key) {
                Some(&i) => {
                    let (h, best) = &mut hits[i];
                    h.score += s;
                    *best = best.max(s);
                    h.engines.push(engine.name().into());
                    if r.snippet.len() > h.snippet.len() {
                        h.snippet = r.snippet.clone();
                    }
                    if h.title.is_empty() {
                        h.title = r.title.clone();
                    }
                    // Prefer https when engines disagree.
                    if h.url.starts_with("http:") && r.url.starts_with("https:") {
                        h.url = clean_url(&r.url);
                    }
                }
                None => {
                    by_key.insert(key, hits.len());
                    hits.push((
                        Hit {
                            title: if r.title.is_empty() { r.url.clone() } else { r.title.clone() },
                            url: clean_url(&r.url),
                            snippet: r.snippet.clone(),
                            engines: vec![engine.name().into()],
                            score: s,
                        },
                        s,
                    ));
                }
            }
        }
    }
    hits.sort_by(|a, b| b.0.score.total_cmp(&a.0.score).then(b.1.total_cmp(&a.1)));
    hits.into_iter()
        .take(max)
        .map(|(mut h, _)| {
            h.score = (h.score * 1000.0).round() / 1000.0;
            if h.snippet.chars().count() > 300 {
                h.snippet = h.snippet.chars().take(300).collect::<String>() + "…";
            }
            h
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rh(u: &str, s: &str) -> RawHit {
        RawHit { title: u.into(), url: u.into(), snippet: s.into() }
    }

    #[test]
    fn dedupes_and_boosts_shared_results() {
        let a = (Engine::Ddg, vec![rh("https://a.com/x", "short"), rh("https://b.com/", ""), rh("https://c.com/", "")]);
        let b = (Engine::Bing, vec![rh("https://www.c.com/?utm_source=x#top", "a longer snippet"), rh("http://a.com/x/", "")]);
        let r = fuse(&[a, b], 10);
        assert_eq!(r.len(), 3);
        assert_eq!(r[0].url, "https://a.com/x");
        assert_eq!(r[0].engines, vec!["ddg", "bing"]);
        assert_eq!(r[1].url, "https://c.com/");
        assert_eq!(r[1].snippet, "a longer snippet");
    }

    #[test]
    fn keys() {
        assert_eq!(url_key("https://www.Example.com/a/?utm_medium=x&id=3#f"), "example.com/a?id=3");
        assert_eq!(clean_url("https://example.com/a?utm_medium=x&id=3#f"), "https://example.com/a?id=3");
        assert_eq!(clean_url("https://example.com/a?fbclid=1"), "https://example.com/a");
    }
}
