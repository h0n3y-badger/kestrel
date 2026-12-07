//! Local GGUF model library for the llama.cpp backend.
//!
//! Three sources, all used in place (nothing is copied):
//! - Kestrel's own models dir: `<dir>/<org>/<repo>/<file>.gguf`, id `org/repo/file`.
//!   `mmproj*.gguf` files beside a model are its vision projector, not models.
//! - An Ollama store (read-only): manifests point at GGUF blobs; id `ollama/<name>:<tag>`.
//! - Single files the user imported by path: id `file/<stem>`.

use crate::gguf;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalModel {
    pub id: String,
    /// First (or only) GGUF file; llama.cpp finds the other split parts itself.
    pub path: PathBuf,
    pub parts: Vec<PathBuf>,
    pub mmproj: Option<PathBuf>,
    /// "kestrel" | "ollama" | "import"
    pub source: String,
    pub size: u64,
    pub modified: String,
    /// Sampling defaults that came with the model (Ollama params layer).
    #[serde(default)]
    pub defaults: serde_json::Map<String, Value>,
}

impl LocalModel {
    pub fn deletable(&self) -> bool {
        self.source == "kestrel"
    }
}

fn modified(p: &Path) -> String {
    p.metadata()
        .and_then(|m| m.modified())
        .map(|t| chrono::DateTime::<chrono::Utc>::from(t).to_rfc3339())
        .unwrap_or_default()
}

fn is_gguf(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("gguf"))
}

fn is_mmproj(p: &Path) -> bool {
    p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.to_ascii_lowercase().contains("mmproj"))
}

/// Partial downloads end in `.part`, so they never show up here.
pub fn scan_kestrel_dir(root: &Path) -> Vec<LocalModel> {
    let mut out = Vec::new();
    let re = regex::Regex::new(r"-(\d{5})-of-(\d{5})$").unwrap();
    for e in walk(root, 4) {
        if !is_gguf(&e) || is_mmproj(&e) {
            continue;
        }
        let rel = e.strip_prefix(root).unwrap_or(&e).with_extension("");
        let rel_s = rel.to_string_lossy().replace('\\', "/");
        let id = match re.captures(&rel_s) {
            Some(c) if &c[1] != "00001" => continue, // later parts belong to part 1
            Some(_) => re.replace(&rel_s, "").into_owned(),
            None => rel_s,
        };
        let parts = gguf::split_parts(&e);
        if !parts.iter().all(|p| p.exists()) {
            continue;
        }
        let size = parts.iter().filter_map(|p| p.metadata().ok()).map(|m| m.len()).sum();
        let mmproj = e.parent().and_then(|d| {
            std::fs::read_dir(d).ok()?.flatten().map(|x| x.path()).filter(|p| is_gguf(p) && is_mmproj(p)).min()
        });
        // Sampling defaults saved by a download from the Ollama registry.
        let mut side = e.as_os_str().to_owned();
        side.push(".params.json");
        let defaults = std::fs::read_to_string(PathBuf::from(side)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        out.push(LocalModel { id, modified: modified(&e), path: e, parts, mmproj, source: "kestrel".into(), size, defaults });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

fn walk(root: &Path, depth: usize) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(root) else { return out };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() && depth > 0 {
            out.extend(walk(&p, depth - 1));
        } else if ft.is_file() || ft.is_symlink() {
            out.push(p);
        }
    }
    out
}

/// Models in an Ollama store (`OLLAMA_MODELS`), read-only.
pub fn scan_ollama_store(store: &Path) -> Vec<LocalModel> {
    let mut out = Vec::new();
    let mroot = store.join("manifests");
    for f in walk(&mroot, 5) {
        let Ok(rel) = f.strip_prefix(&mroot) else { continue };
        let comps: Vec<String> = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
        if comps.len() < 3 {
            continue;
        }
        let tag = comps.last().unwrap().clone();
        let name = if comps[0] == "registry.ollama.ai" && comps.get(1).map(String::as_str) == Some("library") {
            comps[2..comps.len() - 1].join("/")
        } else {
            comps[..comps.len() - 1].join("/")
        };
        let Ok(text) = std::fs::read_to_string(&f) else { continue };
        let Ok(m) = serde_json::from_str::<Value>(&text) else { continue };
        let blob = |media: &str| -> Option<(PathBuf, u64)> {
            m["layers"].as_array()?.iter().find(|l| l["mediaType"] == media).and_then(|l| {
                // `sha256:<hex>` only: the digest becomes a path under blobs/.
                let hex = crate::fetch::sha256_digest(l["digest"].as_str()?)?;
                Some((store.join("blobs").join(format!("sha256-{hex}")), l["size"].as_u64().unwrap_or(0)))
            })
        };
        let Some((path, size)) = blob("application/vnd.ollama.image.model") else { continue };
        if !path.exists() {
            continue;
        }
        let mmproj = blob("application/vnd.ollama.image.projector").map(|b| b.0).filter(|p| p.exists());
        let defaults = blob("application/vnd.ollama.image.params")
            .and_then(|(p, _)| std::fs::read_to_string(p).ok())
            .and_then(|t| serde_json::from_str::<serde_json::Map<String, Value>>(&t).ok())
            .unwrap_or_default();
        out.push(LocalModel {
            id: format!("ollama/{name}:{tag}"),
            modified: modified(&f),
            parts: vec![path.clone()],
            path,
            mmproj,
            source: "ollama".into(),
            size,
            defaults,
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

pub fn import_file(path: &Path) -> Result<LocalModel> {
    let path = path.canonicalize().with_context(|| format!("{} not found", path.display()))?;
    gguf::read_cached(&path)?; // validate (memoised: this runs on every library listing)
    let parts = gguf::split_parts(&path);
    let size = parts.iter().filter_map(|p| p.metadata().ok()).map(|m| m.len()).sum();
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("model").to_string();
    Ok(LocalModel { id: format!("file/{stem}"), modified: modified(&path), path, parts, mmproj: None, source: "import".into(), size, defaults: Default::default() })
}

/// The Ollama store path: `OLLAMA_MODELS` from the dinit env file or the
/// environment, else the usual locations.
pub fn default_ollama_store() -> Option<PathBuf> {
    let from_conf = std::fs::read_to_string("/etc/dinit.d/config/ollama.conf")
        .ok()
        .and_then(|t| t.lines().find_map(|l| l.trim().strip_prefix("OLLAMA_MODELS=").map(|v| v.trim().trim_matches('"').to_string())));
    let cands = [
        from_conf.map(PathBuf::from),
        std::env::var("OLLAMA_MODELS").ok().map(PathBuf::from),
        Some(PathBuf::from("/var/lib/ollama")),
        dirs::home_dir().map(|h| h.join(".ollama/models")),
        Some(PathBuf::from("/usr/share/ollama/.ollama/models")),
    ];
    cands.into_iter().flatten().find(|p| p.join("manifests").is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kestrel_dir_ids_splits_and_mmproj() {
        let d = tempfile::tempdir().unwrap();
        let repo = d.path().join("org/Model-GGUF");
        std::fs::create_dir_all(&repo).unwrap();
        for f in ["Model-Q4_K_M.gguf", "mmproj-F16.gguf", "Big-Q8_0-00001-of-00002.gguf", "Big-Q8_0-00002-of-00002.gguf", "Half-Q2_K.gguf.part"] {
            std::fs::write(repo.join(f), b"x").unwrap();
        }
        let v = scan_kestrel_dir(d.path());
        let ids: Vec<_> = v.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["org/Model-GGUF/Big-Q8_0", "org/Model-GGUF/Model-Q4_K_M"]);
        assert_eq!(v[0].parts.len(), 2);
        assert_eq!(v[0].size, 2);
        assert!(v[1].mmproj.as_ref().unwrap().ends_with("mmproj-F16.gguf"));
    }

    #[test]
    fn ollama_store_manifest() {
        let d = tempfile::tempdir().unwrap();
        let m = d.path().join("manifests/registry.ollama.ai/library/qwen3");
        std::fs::create_dir_all(&m).unwrap();
        std::fs::create_dir_all(d.path().join("blobs")).unwrap();
        std::fs::write(d.path().join("blobs/sha256-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"), b"GGUF").unwrap();
        std::fs::write(d.path().join("blobs/sha256-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"), br#"{"temperature":0.6,"top_k":20}"#).unwrap();
        std::fs::write(
            m.join("8b"),
            r#"{"layers":[{"digest":"sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","mediaType":"application/vnd.ollama.image.model","size":4},
                          {"digest":"sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","mediaType":"application/vnd.ollama.image.params","size":30}]}"#,
        )
        .unwrap();
        // A digest that isn't sha256:<hex> must not become a path.
        let evil = d.path().join("manifests/registry.ollama.ai/library/evil");
        std::fs::create_dir_all(&evil).unwrap();
        std::fs::write(d.path().join("passwd"), b"GGUF").unwrap();
        std::fs::write(evil.join("1"), r#"{"layers":[{"digest":"sha256:../passwd","mediaType":"application/vnd.ollama.image.model","size":4}]}"#).unwrap();
        let v = scan_ollama_store(d.path());
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].id, "ollama/qwen3:8b");
        assert_eq!(v[0].defaults["top_k"], 20);
    }
}
