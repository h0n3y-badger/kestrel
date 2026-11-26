//! Disk usage per model, from Ollama's manifests: how much space a model takes and
//! how much deleting it would actually free (blobs shared with other tags stay).

use anyhow::{Context, Result};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DiskUsage {
    pub model: String,
    /// Sum of all blobs the model references.
    pub total_bytes: u64,
    /// Blobs no other model references: what deleting it frees.
    pub freed_bytes: u64,
    /// Other models sharing blobs with this one.
    pub shared_with: Vec<String>,
}

/// The store root (OLLAMA_MODELS) from a blob path like /var/lib/ollama/blobs/sha256-…
pub fn models_dir_from_blob(blob: &str) -> Option<PathBuf> {
    let p = Path::new(blob);
    (p.parent()?.file_name()? == "blobs").then(|| p.parent().unwrap().parent().unwrap().to_path_buf())
}

/// Model name as `ollama list` shows it, from a manifest path relative to manifests/.
fn manifest_name(rel: &Path) -> Option<String> {
    let parts: Vec<String> = rel.iter().map(|s| s.to_string_lossy().into_owned()).collect();
    let [host, ns @ .., model, tag] = parts.as_slice() else { return None };
    let ns = ns.join("/");
    Some(match (host.as_str(), ns.as_str()) {
        ("registry.ollama.ai", "library") => format!("{model}:{tag}"),
        ("registry.ollama.ai", ns) => format!("{ns}/{model}:{tag}"),
        (host, "") => format!("{host}/{model}:{tag}"),
        (host, ns) => format!("{host}/{ns}/{model}:{tag}"),
    })
}

/// name → (digest → size) for every manifest in the store.
pub fn read_manifests(models_dir: &Path) -> Result<Manifests> {
    let mut out = HashMap::new();
    for sub in ["manifests", "manifests-v2"] {
        let root = models_dir.join(sub);
        if !root.is_dir() {
            continue;
        }
        for e in ignore::WalkBuilder::new(&root).hidden(false).standard_filters(false).build().flatten() {
            if !e.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let Some(name) = e.path().strip_prefix(&root).ok().and_then(manifest_name) else { continue };
            let Ok(text) = std::fs::read_to_string(e.path()) else { continue };
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
            let mut blobs = HashMap::new();
            let layers = v["layers"].as_array().cloned().unwrap_or_default();
            for l in layers.iter().chain(std::iter::once(&v["config"])) {
                if let (Some(d), Some(s)) = (l["digest"].as_str(), l["size"].as_u64()) {
                    blobs.insert(d.to_string(), s);
                }
            }
            out.insert(name, blobs);
        }
    }
    Ok(out)
}

fn normalize(name: &str) -> String {
    if name.contains(':') { name.to_string() } else { format!("{name}:latest") }
}

pub type Manifests = HashMap<String, HashMap<String, u64>>;

pub fn usage(models_dir: &Path, model: &str) -> Result<DiskUsage> {
    let all = read_manifests(models_dir)?;
    usage_in(&all, model).with_context(|| format!("no manifest for {} in {}", normalize(model), models_dir.display()))
}

/// `usage` against manifests already read (read them once per listing, not per model).
pub fn usage_in(all: &Manifests, model: &str) -> Option<DiskUsage> {
    let model = normalize(model);
    let mine = all.get(&model)?;
    let mut others: HashSet<&str> = HashSet::new();
    let mut shared_with = Vec::new();
    for (name, blobs) in all {
        if *name == model {
            continue;
        }
        let mut shares = false;
        for d in blobs.keys() {
            if mine.contains_key(d) {
                others.insert(d);
                shares = true;
            }
        }
        if shares {
            shared_with.push(name.clone());
        }
    }
    shared_with.sort();
    Some(DiskUsage {
        total_bytes: mine.values().sum(),
        freed_bytes: mine.iter().filter(|(d, _)| !others.contains(d.as_str())).map(|(_, s)| s).sum(),
        shared_with,
        model,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(dir: &Path, rel: &str, layers: &[(&str, u64)]) {
        let p = dir.join("manifests").join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let l: Vec<_> = layers.iter().map(|(d, s)| serde_json::json!({"digest": d, "size": s})).collect();
        std::fs::write(p, serde_json::json!({"config": {"digest": format!("cfg-{rel}"), "size": 1}, "layers": l}).to_string()).unwrap();
    }

    #[test]
    fn shared_blobs_are_not_counted_as_freed() {
        let t = tempfile::tempdir().unwrap();
        manifest(t.path(), "registry.ollama.ai/library/qwen3/8b", &[("w", 5000), ("tmpl", 10)]);
        manifest(t.path(), "registry.ollama.ai/library/qwen3/latest", &[("w", 5000), ("tmpl", 10)]);
        manifest(t.path(), "hf.co/user/Repo-GGUF/Q4_K_M", &[("other", 900)]);
        let u = usage(t.path(), "qwen3:8b").unwrap();
        assert_eq!(u.total_bytes, 5011);
        assert_eq!(u.freed_bytes, 1, "only its own config blob is freed");
        assert_eq!(u.shared_with, ["qwen3:latest"]);
        let u = usage(t.path(), "hf.co/user/Repo-GGUF:Q4_K_M").unwrap();
        assert_eq!(u.freed_bytes, 901);
    }

    #[test]
    fn real_store_if_present() {
        let dir = Path::new("/var/lib/ollama");
        if !dir.join("manifests").is_dir() {
            return;
        }
        let all = read_manifests(dir).unwrap();
        for name in all.keys() {
            let u = usage(dir, name).unwrap();
            assert!(u.freed_bytes <= u.total_bytes);
            eprintln!("{name}: {} bytes, frees {}", u.total_bytes, u.freed_bytes);
        }
    }
}
