//! Per-model settings, presets and per-chat overrides, and how they combine.
//!
//! Settings are applied as Ollama API `options` on every request (and on the
//! preload), not baked into generated Modelfiles. A request option and a Modelfile
//! PARAMETER have the same effect in Ollama (both land in the same Options struct),
//! so options avoid cluttering `ollama list` with derived model copies, apply
//! instantly when a slider moves, and keep the user's models untouched.
//!
//! Precedence, lowest to highest: Ollama/model defaults → model settings →
//! preset → chat override. Load settings (context, GPU layers, batch) are
//! per-model only, because changing them reloads the model.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::guard::{Budgets, RepetitionConfig};
use crate::sandbox::ShellConfig;
use crate::tools::policy::PolicyConfig;

pub const SAMPLING_KEYS: &[&str] = &["temperature", "top_p", "top_k", "min_p", "repeat_penalty", "repeat_last_n", "seed"];

/// Sampling values; `None` = inherit from the level below.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct Sampling {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_k: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_p: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repeat_penalty: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repeat_last_n: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<i64>,
    /// Thinking mode: true/false or "low"/"medium"/"high" (model-dependent).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub think: Option<Value>,
}

impl Sampling {
    fn as_map(&self) -> Map<String, Value> {
        match serde_json::to_value(self) {
            Ok(Value::Object(m)) => m,
            _ => Map::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct ModelSettings {
    /// Context length. None = let Ollama decide (4096 on a 16 GB card).
    pub num_ctx: Option<u64>,
    /// GPU layers. None = automatic (llama.cpp fit).
    pub num_gpu: Option<i64>,
    pub num_batch: Option<u64>,
    /// Expert layers kept on CPU (MoE). Needs the patched Ollama (`num_cpu_moe`).
    pub num_cpu_moe: Option<u64>,
    pub sampling: Sampling,
    pub system_prompt: Option<String>,
    /// Learned ratio actual/estimated VRAM, refined after each load.
    pub vram_correction: Option<f64>,
    // llama.cpp only (None = app default / auto):
    pub num_ubatch: Option<u64>,
    /// KV cache type ("f16", "q8_0", "q4_0").
    pub kv_type: Option<String>,
    /// Flash attention: "auto" | "on" | "off".
    pub flash_attn: Option<String>,
    /// n-gram speculative decoding.
    pub spec_ngram: Option<bool>,
    /// Load the vision projector (mmproj) if the model has one.
    pub use_mmproj: Option<bool>,
    pub mlock: Option<bool>,
    /// Extra llama-server arguments, space separated.
    pub extra_args: Option<String>,
}

impl ModelSettings {
    pub fn load_options(&self) -> Map<String, Value> {
        let mut m = Map::new();
        if let Some(v) = self.num_ctx {
            m.insert("num_ctx".into(), json!(v));
        }
        if let Some(v) = self.num_gpu {
            m.insert("num_gpu".into(), json!(v));
        }
        if let Some(v) = self.num_batch {
            m.insert("num_batch".into(), json!(v));
        }
        if let Some(v) = self.num_cpu_moe.filter(|v| *v > 0) {
            m.insert("num_cpu_moe".into(), json!(v));
        }
        m
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct PresetValue {
    pub sampling: Sampling,
    pub system_prompt: Option<String>,
}

/// One resolved value and where it came from.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Resolved {
    pub key: String,
    pub value: Value,
    /// "chat" | "preset" | "model"
    pub source: &'static str,
}

/// Merge sampling layers; later layers win.
pub fn resolve_sampling(model: &Sampling, preset: Option<&Sampling>, chat: &Sampling) -> Vec<Resolved> {
    let mut out: Map<String, Value> = Map::new();
    let mut src: std::collections::HashMap<String, &'static str> = Default::default();
    for (layer, name) in [(Some(model), "model"), (preset, "preset"), (Some(chat), "chat")] {
        if let Some(l) = layer {
            for (k, v) in l.as_map() {
                src.insert(k.clone(), name);
                out.insert(k, v);
            }
        }
    }
    let mut v: Vec<Resolved> = out.into_iter().map(|(k, value)| Resolved { source: src[&k], key: k, value }).collect();
    v.sort_by(|a, b| a.key.cmp(&b.key));
    v
}

/// Ollama `options` for a request: load settings + resolved sampling (minus think).
pub fn request_options(ms: &ModelSettings, resolved: &[Resolved]) -> (Map<String, Value>, Option<Value>) {
    let mut opts = ms.load_options();
    let mut think = None;
    for r in resolved {
        if r.key == "think" {
            think = Some(r.value.clone());
        } else {
            opts.insert(r.key.clone(), r.value.clone());
        }
    }
    (opts, think)
}

/// App-wide settings (stored under the "app" key).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AppSettings {
    /// "llamacpp" (default) or "ollama".
    pub backend: String,
    /// llama-server binary ("" = find one).
    pub llama_server: String,
    /// Where downloads go ("" = ~/.local/share/kestrel/models).
    pub models_dir: String,
    /// Also offer models from the Ollama store (used in place, read-only).
    pub use_ollama_store: bool,
    /// Ollama store path ("" = find it).
    pub ollama_store: String,
    /// GGUF files added by path, used in place.
    pub imported_files: Vec<String>,
    /// Chat models kept loaded at once (llama.cpp); the least recently used goes first.
    pub max_loaded_models: usize,
    /// Default KV cache type for llama.cpp.
    pub kv_type: String,
    /// Default for n-gram speculative decoding.
    pub spec_ngram: bool,
    /// Smallest context `--fit` may shrink an Auto context to.
    pub fit_ctx_min: u64,
    /// When the thinking budget is reached: "answer" (end thinking, let the model
    /// answer; llama.cpp) or "stop".
    pub thinking_budget_action: String,
    pub ollama_host: String,
    pub policy: PolicyConfig,
    pub shell: ShellConfig,
    pub repetition: RepetitionConfig,
    pub budgets: Budgets,
    /// Tool groups the model may use (only offered to tool-capable models).
    pub tools_fs_read: bool,
    pub tools_fs_write: bool,
    pub tools_memory: bool,
    pub tools_notes_write: bool,
    /// Web search and page reading (kestrel-search, in-process).
    pub tools_web: bool,
    pub web: kestrel_search::Config,
    /// When `web_fetch` asks first: "unlisted" (URLs that weren't in a search
    /// result or a message from you), "always" or "never".
    pub web_fetch_approval: String,
    /// External MCP servers whose tools are offered to the model.
    pub mcp_servers: Vec<crate::mcp::McpServerConfig>,
    /// Ollama embedding model for memory search ("" = FTS only).
    pub embedding_model: String,
    pub keep_alive: String,
    /// Hide thinking panels by default.
    pub hide_thinking: bool,
    /// VRAM kept free for the desktop and llama.cpp's fit margin, MiB.
    pub vram_headroom_mib: u64,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            backend: crate::backend::LLAMACPP.into(),
            llama_server: String::new(),
            models_dir: String::new(),
            use_ollama_store: true,
            ollama_store: String::new(),
            imported_files: Vec::new(),
            max_loaded_models: 1,
            kv_type: "f16".into(),
            spec_ngram: true,
            fit_ctx_min: 8192,
            thinking_budget_action: "answer".into(),
            ollama_host: crate::ollama::DEFAULT_HOST.into(),
            policy: PolicyConfig::default(),
            shell: ShellConfig::default(),
            repetition: RepetitionConfig::default(),
            budgets: Budgets::default(),
            tools_fs_read: true,
            tools_fs_write: true,
            tools_memory: true,
            tools_notes_write: true,
            tools_web: true,
            web: kestrel_search::Config::default(),
            web_fetch_approval: "unlisted".into(),
            mcp_servers: Vec::new(),
            embedding_model: String::new(),
            keep_alive: "30m".into(),
            hide_thinking: false,
            vram_headroom_mib: 1024,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precedence() {
        let model = Sampling { temperature: Some(0.7), top_k: Some(40), ..Default::default() };
        let preset = Sampling { temperature: Some(0.2), min_p: Some(0.05), ..Default::default() };
        let chat = Sampling { temperature: Some(1.1), think: Some(json!("low")), ..Default::default() };
        let r = resolve_sampling(&model, Some(&preset), &chat);
        let get = |k: &str| r.iter().find(|x| x.key == k).cloned().unwrap();
        assert_eq!((get("temperature").value, get("temperature").source), (json!(1.1), "chat"));
        assert_eq!(get("min_p").source, "preset");
        assert_eq!(get("top_k").source, "model");
        let ms = ModelSettings { num_ctx: Some(32768), ..Default::default() };
        let (opts, think) = request_options(&ms, &r);
        assert_eq!(opts["num_ctx"], json!(32768));
        assert_eq!(opts["temperature"], json!(1.1));
        assert_eq!(think, Some(json!("low")));
        assert!(!opts.contains_key("think"));
    }
}
