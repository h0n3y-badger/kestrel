//! Model discovery: the Ollama library (ollama.com has no search API, so its
//! search and tags pages are parsed) and Hugging Face GGUF repos (public API).
//! Everything found here is pulled through Ollama's own `/api/pull`, which already
//! downloads 16 ranged parts in parallel and resumes, including `hf.co/...` names.

use anyhow::Result;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

fn http() -> reqwest::Client {
    // One client for the process: keeps the connection pool and TLS sessions.
    static C: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    C.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent("kestrel/0.1 (local model manager)")
            .timeout(std::time::Duration::from_secs(20))
            .build()
            .expect("client")
    })
    .clone()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LibraryModel {
    pub name: String,
    pub description: String,
    pub capabilities: Vec<String>,
    pub sizes: Vec<String>,
    pub pulls: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LibraryTag {
    /// Full pull name, e.g. "qwen3:8b".
    pub name: String,
    pub size_bytes: u64,
    pub context: String,
    pub latest: bool,
}

static RE_TAG_SPAN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"<span[^>]*>\s*([^<]{1,40}?)\s*</span>"#).unwrap());
static RE_DESC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"<p class="[^"]*line-clamp[^"]*">([^<]*)</p>"#).unwrap());
static RE_PULLS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"title="([\d,]+) downloads""#).unwrap());
static RE_TAG_ROW: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)href="/library/([^"]+)" class="md:hidden.*?<span class="font-mono">\s*[0-9a-f]+</span>\s*•\s*([\d.]+\s*[KMGT]?B)\s*•\s*([\w.]+) context window"#).unwrap()
});

fn unescape(s: &str) -> String {
    s.replace("&amp;", "&").replace("&#39;", "'").replace("&quot;", "\"").replace("&lt;", "<").replace("&gt;", ">").trim().to_string()
}

pub fn parse_size(s: &str) -> u64 {
    let s = s.trim().to_uppercase();
    let (num, mult) = if let Some(n) = s.strip_suffix("TB") {
        (n, 1e12)
    } else if let Some(n) = s.strip_suffix("GB") {
        (n, 1e9)
    } else if let Some(n) = s.strip_suffix("MB") {
        (n, 1e6)
    } else if let Some(n) = s.strip_suffix("KB") {
        (n, 1e3)
    } else {
        (s.trim_end_matches('B'), 1.0)
    };
    (num.trim().parse::<f64>().unwrap_or(0.0) * mult) as u64
}

pub fn parse_library_search(html: &str) -> Vec<LibraryModel> {
    let mut out = Vec::new();
    // Each result is an <li> whose link starts a grid ("group grid").
    for block in html.split(r#"<a href="/library/"#).skip(1) {
        let Some((name, rest)) = block.split_once('"') else { continue };
        if !rest.contains("group grid") || name.contains(':') || name.contains('/') {
            continue;
        }
        let block = rest.split("</li>").next().unwrap_or(rest);
        let description = RE_DESC.captures(block).map(|c| unescape(&c[1])).unwrap_or_default();
        let mut capabilities = Vec::new();
        let mut sizes = Vec::new();
        for c in RE_TAG_SPAN.captures_iter(block) {
            let t = c[1].trim().to_string();
            let whole = c.get(0).unwrap().as_str();
            if whole.contains("bg-indigo") || whole.contains("bg-amber") || whole.contains("bg-cyan") {
                capabilities.push(t);
            } else if whole.contains("bg-[#ddf4ff]") {
                sizes.push(t);
            }
        }
        let pulls = RE_PULLS.captures(block).map(|c| c[1].to_string()).unwrap_or_default();
        out.push(LibraryModel { name: name.to_string(), description, capabilities, sizes, pulls });
    }
    out
}

pub fn parse_library_tags(html: &str) -> Vec<LibraryTag> {
    let mut out: Vec<LibraryTag> = Vec::new();
    for c in RE_TAG_ROW.captures_iter(html) {
        let name = c[1].to_string();
        if out.iter().any(|t| t.name == name) {
            continue;
        }
        let whole = c.get(0).unwrap().as_str();
        out.push(LibraryTag { latest: whole.contains(">latest<"), name, size_bytes: parse_size(&c[2]), context: c[3].to_string() });
    }
    out
}

pub async fn search_ollama(query: &str) -> Result<Vec<LibraryModel>> {
    let html = http().get("https://ollama.com/search").query(&[("q", query)]).send().await?.error_for_status()?.text().await?;
    Ok(parse_library_search(&html))
}

pub async fn ollama_tags(model: &str) -> Result<Vec<LibraryTag>> {
    anyhow::ensure!(model.chars().all(|c| c.is_alphanumeric() || "._-/".contains(c)), "bad model name");
    let url = format!("https://ollama.com/library/{model}/tags");
    let html = http().get(url).send().await?.error_for_status()?.text().await?;
    Ok(parse_library_tags(&html))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HfRepo {
    pub id: String,
    pub downloads: u64,
    pub likes: u64,
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HfQuant {
    pub quant: String,
    pub files: Vec<String>,
    pub size: u64,
    /// The name to pull through Ollama.
    pub pull_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HfQuants {
    pub quants: Vec<HfQuant>,
    /// Vision projector files (pulled automatically with the model by Ollama).
    pub mmproj: Vec<String>,
}

pub async fn search_hf(query: &str) -> Result<Vec<HfRepo>> {
    #[derive(Deserialize)]
    struct M {
        id: String,
        #[serde(default)]
        downloads: u64,
        #[serde(default)]
        likes: u64,
        #[serde(default)]
        tags: Vec<String>,
    }
    // Always anonymous: searches aren't tied to the HF account (so private repos
    // don't show up here; their quants can still be listed by repo name).
    let ms: Vec<M> = http()
        .get("https://huggingface.co/api/models")
        .query(&[("search", query), ("filter", "gguf"), ("sort", "downloads"), ("limit", "40")])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(ms.into_iter().map(|m| HfRepo { id: m.id, downloads: m.downloads, likes: m.likes, tags: m.tags }).collect())
}

static RE_QUANT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[-_.])((?:UD-)?(?:IQ\d_[A-Z]+|Q\d_K_[SMLX]{1,2}|Q\d_K|Q\d_\d|Q\d_[01]|TQ\d_\d|MXFP4(?:_MOE)?|NVFP4|BF16|F16|F32))(?:[-_.]|$)").unwrap()
});
static RE_SPLIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"-(\d{5})-of-(\d{5})\.gguf$").unwrap());

/// Group a repo's GGUF files by quantization.
pub fn group_quants(repo: &str, files: &[(String, u64)]) -> HfQuants {
    let mut quants: Vec<HfQuant> = Vec::new();
    let mut mmproj = Vec::new();
    for (path, size) in files {
        if !path.to_lowercase().ends_with(".gguf") {
            continue;
        }
        let base = path.rsplit('/').next().unwrap_or(path);
        if base.to_lowercase().contains("mmproj") {
            mmproj.push(path.clone());
            continue;
        }
        let stem = RE_SPLIT.replace(base, ".gguf");
        let Some(q) = RE_QUANT.captures(stem.trim_end_matches(".gguf")).map(|c| c[1].to_uppercase()) else { continue };
        match quants.iter_mut().find(|x| x.quant == q) {
            Some(x) => {
                x.files.push(path.clone());
                x.size += size;
            }
            None => quants.push(HfQuant { pull_name: format!("hf.co/{repo}:{q}"), quant: q, files: vec![path.clone()], size: *size }),
        }
    }
    quants.sort_by_key(|q| q.size);
    HfQuants { quants, mmproj }
}

pub async fn hf_quants(repo: &str) -> Result<HfQuants> {
    anyhow::ensure!(repo.split('/').count() == 2 && !repo.contains(".."), "repo must be user/name");
    #[derive(Deserialize)]
    struct F {
        path: String,
        #[serde(default)]
        size: u64,
        #[serde(default)]
        lfs: Option<Lfs>,
        #[serde(rename = "type")]
        kind: String,
    }
    #[derive(Deserialize)]
    struct Lfs {
        size: u64,
    }
    let url = format!("https://huggingface.co/api/models/{repo}/tree/main");
    let resp = crate::hf_auth::send(&url, || http().get(&url).query(&[("recursive", "true")])).await?;
    let files: Vec<F> = crate::hf_auth::check(resp, repo)?.json().await?;
    let files: Vec<(String, u64)> =
        files.into_iter().filter(|f| f.kind == "file").map(|f| (f.path, f.lfs.map(|l| l.size).unwrap_or(f.size))).collect();
    Ok(group_quants(repo, &files))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_saved_ollama_pages() {
        let s = parse_library_search(include_str!("../tests/fixtures/ollama-search-qwen.html"));
        let coder = s.iter().find(|m| m.name == "qwen2.5-coder").expect("qwen2.5-coder in results");
        assert!(coder.description.contains("Code-Specific"));
        assert!(coder.capabilities.iter().any(|c| c == "tools"), "{coder:?}");
        assert!(!coder.sizes.is_empty() && coder.pulls.contains(','), "{coder:?}");
        assert!(s.len() >= 10);
        let t = parse_library_tags(include_str!("../tests/fixtures/ollama-tags-qwen3.html"));
        let q8 = t.iter().find(|t| t.name == "qwen3:8b").expect("qwen3:8b tag");
        assert_eq!(q8.size_bytes, 5_200_000_000);
        assert_eq!(q8.context, "40K");
        assert!(t.len() > 10);
    }

    #[test]
    fn groups_hf_quants() {
        let files = vec![
            ("Qwen3-8B-Q4_K_M.gguf".to_string(), 5),
            ("big/Model-Q8_0-00001-of-00002.gguf".to_string(), 10),
            ("big/Model-Q8_0-00002-of-00002.gguf".to_string(), 7),
            ("mmproj-model-f16.gguf".to_string(), 1),
            ("model-UD-IQ2_XXS.gguf".to_string(), 3),
            ("Model.BF16.gguf".to_string(), 20),
            ("README.md".to_string(), 1),
        ];
        let g = group_quants("u/r", &files);
        let names: Vec<&str> = g.quants.iter().map(|q| q.quant.as_str()).collect();
        assert_eq!(names, ["UD-IQ2_XXS", "Q4_K_M", "Q8_0", "BF16"]);
        assert_eq!(g.quants[2].size, 17);
        assert_eq!(g.quants[1].pull_name, "hf.co/u/r:Q4_K_M");
        assert_eq!(g.mmproj, ["mmproj-model-f16.gguf"]);
    }
}
