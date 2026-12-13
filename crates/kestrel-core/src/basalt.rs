//! Basalt backend: talks to a running basalt server over HTTP.
//!
//! Basalt is a separate long-running server (Python, OpenAI/Anthropic-compatible).
//! Unlike llama.cpp (which Kestrel spawns per model), basalt manages its own model
//! lifecycle via config and `/v1/load`/`/v1/unload` endpoints. Kestrel just sends
//! chat requests and translates the SSE stream into the same `ChatChunk`s the other
//! backends produce.
//!
//! Basalt's API:
//! - `POST /v1/chat/completions` — OpenAI-compatible chat (streaming SSE)
//! - `GET /v1/models` — list configured models
//! - `GET /health` — server status, loaded models, context info
//! - `POST /v1/load` / `POST /v1/unload` — model lifecycle (optional; basalt lazy-loads)
//! - `POST /v1/answer_now` — end reasoning and let the model answer (like llama.cpp's control endpoint)
//!
//! Auth: optional API key via `Authorization: Bearer <key>` header.
//!
//! The server is either Kestrel's own (`basalt_server`: the bundled runtime
//! with a config written from the packs found) or one the user runs.

use crate::ollama::{ChatChunk, ChatRequest, ChunkStream};
use crate::llamacpp::{openai_messages, sse_lines, SseState};
use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

pub const DEFAULT_URL: &str = "http://127.0.0.1:8080";

/// The most tokens basalt's repetition penalty window holds.
const PENALTY_WINDOW_MAX: u64 = 4096;

/// A model as basalt reports it in `/v1/models`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BasaltModel {
    pub id: String,
    #[serde(default)]
    pub object: String,
    #[serde(default)]
    pub created: u64,
    #[serde(default)]
    pub owned_by: String,
    /// "loaded", "unloaded", "loading", "failed"
    #[serde(default)]
    pub status: ModelStatus,
    /// Context length (top-level field OpenAI-shaped clients read).
    #[serde(default)]
    pub context_length: Option<u64>,
    /// Reasoning efforts the dialect supports (empty = no thinking).
    #[serde(default)]
    pub reasoning: Option<ReasoningInfo>,
    /// Input modalities (text, image, video).
    #[serde(default)]
    pub architecture: Option<ArchitectureInfo>,
}

impl BasaltModel {
    /// The thinking choices: off, then the dialect's effort tiers. A model with
    /// only basalt's switch (`["none"]`: Gemma 4, which thinks without levels)
    /// gets off/on. `None` when basalt names no reasoning at all.
    pub fn thinking_values(&self) -> Option<Vec<Value>> {
        let r = self.reasoning.as_ref()?;
        if r.supported_efforts.is_empty() {
            return None;
        }
        let mut v = vec![json!(false)];
        let tiers: Vec<Value> = r.supported_efforts.iter().filter(|e| e.as_str() != "none").map(|e| json!(e)).collect();
        if tiers.is_empty() {
            v.push(json!(true));
        } else {
            v.extend(tiers);
        }
        Some(v)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ModelStatus {
    /// "loaded" | "unloaded" | "loading" | "failed"
    pub value: String,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ReasoningInfo {
    #[serde(default)]
    pub supported_efforts: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ArchitectureInfo {
    #[serde(default)]
    pub input_modalities: Vec<String>,
    #[serde(default)]
    pub output_modalities: Vec<String>,
}

/// Server health from `/health`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Health {
    /// "ok" | "loading" | "starting"
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub loaded: bool,
    #[serde(default)]
    pub loading: bool,
    /// Model name (if one is loaded).
    #[serde(default)]
    pub model: Option<String>,
    /// Maximum context size.
    #[serde(default)]
    pub max_context: Option<u64>,
}

/// Client for a running basalt server.
#[derive(Clone)]
pub struct Basalt {
    url: String,
    key: String,
    http: reqwest::Client,
    /// Context size per model, learned from `/v1/models` or `/health` (0 = unknown).
    ctx: Arc<Mutex<std::collections::HashMap<String, u64>>>,
    /// Id of the completion streaming right now, per model (for "answer now").
    completion: Arc<Mutex<std::collections::HashMap<String, String>>>,
    /// Requests in flight (replies streaming, loads): a managed server is not
    /// restarted under them.
    inflight: Arc<AtomicUsize>,
}

/// Counts a request in flight until dropped.
struct Inflight(Arc<AtomicUsize>);

impl Inflight {
    fn new(n: &Arc<AtomicUsize>) -> Self {
        n.fetch_add(1, Ordering::SeqCst);
        Self(n.clone())
    }
}

impl Drop for Inflight {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Basalt {
    pub fn new(url: impl Into<String>, key: impl Into<String>) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(5))
            .build()
            .expect("http client");
        Self {
            url: url.into().trim_end_matches('/').to_string(),
            key: key.into().trim().to_string(),
            http,
            ctx: Arc::new(Mutex::new(std::collections::HashMap::new())),
            completion: Default::default(),
            inflight: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    /// The context size learned for `model` (0 = not learned yet).
    pub fn ctx_of(&self, model: &str) -> u64 {
        *self.ctx.lock().unwrap().get(model).unwrap_or(&0)
    }

    pub fn set_ctx(&self, model: &str, ctx: u64) {
        if ctx > 0 {
            self.ctx.lock().unwrap().insert(model.to_string(), ctx);
        }
    }

    /// The completion streaming from `model` right now.
    pub fn completion_of(&self, model: &str) -> Option<String> {
        self.completion.lock().unwrap().get(model).cloned()
    }

    /// A reply is streaming or a load is running.
    pub fn busy(&self) -> bool {
        self.inflight.load(Ordering::SeqCst) > 0
    }

    fn auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if self.key.is_empty() { req } else { req.bearer_auth(&self.key) }
    }

    /// List models from `/v1/models`.
    pub async fn models(&self) -> Result<Vec<BasaltModel>> {
        let resp = self.auth(self.http.get(format!("{}/v1/models", self.url))).send().await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            bail!("basalt /v1/models: {status}: {}", error_text(&text));
        }
        let v: Value = resp.json().await.context("decoding /v1/models")?;
        let models: Vec<BasaltModel> = serde_json::from_value(v["data"].clone())
            .context("decoding model list")?;
        for m in &models {
            if let Some(ctx) = m.context_length.filter(|c| *c > 0) {
                self.set_ctx(&m.id, ctx);
            }
        }
        Ok(models)
    }

    /// Server health from `/health`. Returns `None` if the server is starting (503).
    pub async fn health(&self) -> Result<Option<Health>> {
        let resp = self.auth(self.http.get(format!("{}/health", self.url))).send().await?;
        let status = resp.status();
        if status == reqwest::StatusCode::SERVICE_UNAVAILABLE {
            return Ok(None); // server still starting
        }
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            bail!("basalt /health: {status}: {}", error_text(&text));
        }
        let h: Health = resp.json().await.context("decoding /health")?;
        // Learn the context size of whatever is loaded.
        if let (Some(m), Some(ctx)) = (h.model.clone(), h.max_context.filter(|c| *c > 0)) {
            self.set_ctx(&m, ctx);
        }
        Ok(Some(h))
    }

    /// Load a model (optional; basalt lazy-loads on first request).
    pub async fn load(&self, model: &str) -> Result<()> {
        let _busy = Inflight::new(&self.inflight);
        let resp = self.auth(self.http.post(format!("{}/v1/load", self.url)))
            .json(&json!({"model": model}))
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            bail!("basalt /v1/load: {status}: {}", error_text(&text));
        }
        Ok(())
    }

    /// Unload a model.
    pub async fn unload(&self, model: &str) -> Result<()> {
        let resp = self.auth(self.http.post(format!("{}/v1/unload", self.url)))
            .json(&json!({"model": model}))
            .send()
            .await?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if status == reqwest::StatusCode::NOT_FOUND && !text.contains("model not found") {
            bail!("basalt /v1/unload: not served on this port (a server with --web-port answers load/unload on its page's port)");
        }
        if !status.is_success() {
            bail!("basalt /v1/unload: {status}: {}", error_text(&text));
        }
        // 200 with "unloaded" or "not loaded" is done; "unsupported" is not.
        let v: Value = serde_json::from_str(&text).unwrap_or_default();
        match v["status"].as_str() {
            Some("unsupported") => bail!("basalt cannot unload this model"),
            Some("busy") => bail!("basalt is busy with a request; stop it first"),
            _ => Ok(()),
        }
    }

    /// End the current reasoning block so the model answers now.
    /// Returns `true` if the request was accepted.
    pub async fn end_reasoning(&self, completion_id: &str) -> Result<bool> {
        let resp = self.auth(self.http.post(format!("{}/v1/answer_now", self.url)))
            .json(&json!({"request_id": completion_id}))
            .send()
            .await?;
        let status = resp.status();
        let v: Value = resp.json().await.unwrap_or_default();
        if !status.is_success() {
            let msg = v["error"]["message"].as_str().unwrap_or("answer now refused");
            bail!("basalt /v1/answer_now: {status}: {msg}");
        }
        Ok(true)
    }

    /// Streamed chat in Ollama's chunk shape. Dropping the stream closes the
    /// connection, which makes basalt stop generating (Stop button).
    pub async fn chat_stream(&self, req: &ChatRequest) -> Result<ChunkStream<ChatChunk>> {
        let busy = Inflight::new(&self.inflight);
        let mut body = basalt_request(req);
        let mut resp = self.post_chat(&body).await?;
        // A reply cap past the room the prompt leaves is refused (400) unless the
        // server runs with fit-max-tokens (Kestrel's own server does). Kestrel's
        // cap is a budget, not a promise: retry once with the room basalt names.
        if resp.status() == reqwest::StatusCode::BAD_REQUEST && body.get("max_tokens").is_some() {
            let text = resp.text().await.unwrap_or_default();
            let msg = error_text(&text);
            match room_from_overflow(&msg) {
                Some(room) => {
                    if room > 0 {
                        body["max_tokens"] = json!(room);
                    } else {
                        body.as_object_mut().unwrap().remove("max_tokens");
                    }
                    resp = self.post_chat(&body).await?;
                }
                None => bail!("basalt: {} {}", reqwest::StatusCode::BAD_REQUEST, msg),
            }
        }
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            bail!("basalt: {status}: {}", error_text(&text));
        }
        let mut state = SseState { source: "basalt", ..Default::default() };
        let lines = sse_lines(resp.bytes_stream());
        let current = self.completion.clone();
        let model = req.model.clone();
        current.lock().unwrap().remove(&model);
        // Forget this reply's id when the stream ends or is dropped (Stop), unless
        // a newer reply on the model has replaced it.
        let slot = CompletionSlot { map: current.clone(), model: model.clone(), id: Mutex::new(None) };
        Ok(Box::pin(lines.flat_map(move |line| {
            let _busy = &busy; // in flight until the stream is dropped
            let out: Vec<Result<ChatChunk>> = match line {
                Err(e) => vec![Err(e)],
                Ok(l) => state.feed(&l),
            };
            for c in out.iter().flatten() {
                if c.done {
                    slot.clear();
                } else if let Some(id) = &c.completion_id {
                    *slot.id.lock().unwrap() = Some(id.clone());
                    current.lock().unwrap().insert(model.clone(), id.clone());
                }
            }
            futures_util::stream::iter(out)
        })))
    }
}

/// One reply's entry in the per-model "answer now" map.
struct CompletionSlot {
    map: Arc<Mutex<std::collections::HashMap<String, String>>>,
    model: String,
    id: Mutex<Option<String>>,
}

impl CompletionSlot {
    fn clear(&self) {
        if let Some(id) = self.id.lock().unwrap().take() {
            let mut m = self.map.lock().unwrap();
            if m.get(&self.model) == Some(&id) {
                m.remove(&self.model);
            }
        }
    }
}

impl Drop for CompletionSlot {
    fn drop(&mut self) {
        self.clear();
    }
}

impl Basalt {
    async fn post_chat(&self, body: &Value) -> Result<reqwest::Response> {
        Ok(self.auth(self.http.post(format!("{}/v1/chat/completions", self.url))).json(body).send().await?)
    }
}

/// The room basalt names when a reply cap overflows the context: "... (at most
/// 128272 here) ..." → `Some(128272)`; `Some(0)` when it is an overflow without
/// a number (send no cap: the server then uses the room left); `None` for any
/// other 400.
fn room_from_overflow(msg: &str) -> Option<u64> {
    if !msg.contains("exceeds the context window") {
        return None;
    }
    let n = msg
        .split("at most ")
        .nth(1)
        .and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|d| d.parse().ok())
        .unwrap_or(0);
    Some(n)
}

fn error_text(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(str::to_string))
        .unwrap_or_else(|| body.chars().take(300).collect())
}

/// Request body for `/v1/chat/completions` from Ollama-shaped settings.
/// Similar to llama.cpp's `openai_request`, but without llama.cpp-specific fields.
pub fn basalt_request(req: &ChatRequest) -> Value {
    let mut b = Map::new();
    b.insert("model".into(), json!(req.model));
    b.insert("messages".into(), Value::Array(openai_messages(&req.messages)));
    b.insert("stream".into(), json!(true));
    b.insert("stream_options".into(), json!({"include_usage": true}));
    if let Some(t) = &req.tools {
        b.insert("tools".into(), json!(t));
        if let Some(c) = &req.tool_choice {
            b.insert("tool_choice".into(), json!(c));
        }
    }
    for (k, v) in &req.options {
        let key = match k.as_str() {
            "temperature" | "top_p" | "top_k" | "min_p" | "presence_penalty" | "seed" => k.as_str(),
            // Basalt uses different names for repeat penalty/last_n.
            "repeat_penalty" => "repetition_penalty",
            "repeat_last_n" => "penalty_last_n",
            "num_predict" => "max_tokens",
            _ => continue, // load options (num_ctx, num_gpu, ...) don't belong in a request
        };
        // Values llama.cpp takes but basalt refuses with a 400 (its ranges, serve/config.py):
        // dropped or clamped to what they mean.
        let v = match (key, v.as_f64()) {
            ("top_p", Some(p)) if p <= 0.0 => json!(1e-6),            // llama.cpp: keep only the top token
            ("top_p", Some(p)) if p > 1.0 => json!(1.0),
            ("min_p", Some(p)) if !(0.0..=1.0).contains(&p) => json!(p.clamp(0.0, 1.0)),
            ("temperature", Some(t)) if t < 0.0 => json!(0.0),       // greedy, as llama.cpp reads it
            ("top_k", Some(k)) if k < 0.0 => json!(0),               // off
            ("repetition_penalty", Some(r)) if r <= 0.0 => continue,
            ("penalty_last_n", Some(n)) if n < 0.0 => json!(PENALTY_WINDOW_MAX), // -1 = "the context": the most basalt keeps
            ("penalty_last_n", Some(n)) if n > PENALTY_WINDOW_MAX as f64 => json!(PENALTY_WINDOW_MAX),
            ("max_tokens", Some(n)) if n <= 0.0 => continue,         // the rest of the context
            _ => v.clone(),
        };
        b.insert(key.into(), v);
    }
    // Thinking: basalt takes one `reasoning_effort` and normalizes it per model
    // ("none" is every model's thinking-off switch; levels are the model's tiers).
    match &req.think {
        Some(Value::Bool(false)) => {
            b.insert("reasoning_effort".into(), json!("none"));
        }
        Some(Value::String(level)) => {
            b.insert("reasoning_effort".into(), json!(level));
        }
        _ => {}
    }
    Value::Object(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ollama::Message;

    #[test]
    fn request_mapping() {
        let mut opts = Map::new();
        opts.insert("temperature".into(), json!(0.7));
        opts.insert("repeat_penalty".into(), json!(1.1));
        opts.insert("num_predict".into(), json!(100));
        opts.insert("num_ctx".into(), json!(9999)); // should be skipped
        let msgs = vec![Message::new("user", "hi")];
        let req = ChatRequest {
            model: "test-model".into(),
            messages: msgs,
            tools: None,
            think: Some(json!(false)),
            options: opts,
            keep_alive: None,
            stream: true,
            tool_choice: None,
        };
        let b = basalt_request(&req);
        assert_eq!(b["model"], "test-model");
        assert_eq!(b["temperature"], 0.7);
        assert_eq!(b["repetition_penalty"], 1.1); // remapped
        assert_eq!(b["max_tokens"], 100);
        assert!(b.get("num_ctx").is_none()); // load option skipped
        assert_eq!(b["reasoning_effort"], "none");
        // A level passes through as basalt's own `reasoning_effort`.
        let req = ChatRequest { think: Some(json!("high")), ..req };
        assert_eq!(basalt_request(&req)["reasoning_effort"], "high");
    }

    /// llama.cpp values basalt would refuse with a 400 map to what they mean.
    #[test]
    fn out_of_range_sampling() {
        let mut opts = Map::new();
        opts.insert("top_p".into(), json!(0.0));
        opts.insert("min_p".into(), json!(1.5));
        opts.insert("temperature".into(), json!(-1.0));
        opts.insert("top_k".into(), json!(-1));
        opts.insert("repeat_last_n".into(), json!(-1));
        opts.insert("repeat_penalty".into(), json!(0.0));
        opts.insert("num_predict".into(), json!(-1));
        let req = ChatRequest {
            model: "m".into(),
            messages: vec![],
            tools: None,
            think: None,
            options: opts,
            keep_alive: None,
            stream: true,
            tool_choice: None,
        };
        let b = basalt_request(&req);
        assert!(b["top_p"].as_f64().unwrap() > 0.0 && b["top_p"].as_f64().unwrap() < 0.001);
        assert_eq!((b["min_p"].as_f64(), b["temperature"].as_f64(), b["top_k"].as_i64()), (Some(1.0), Some(0.0), Some(0)));
        assert_eq!(b["penalty_last_n"], json!(PENALTY_WINDOW_MAX));
        assert!(b.get("repetition_penalty").is_none() && b.get("max_tokens").is_none());
    }

    #[test]
    fn overflow_room() {
        let msg = "request exceeds the context window: prompt (2792 tokens) + max tokens (191984) exceeds the context (131072); requests are never truncated. Send a smaller max_tokens (at most 128272 here), or start the server with --fit-max-tokens";
        assert_eq!(room_from_overflow(msg), Some(128272));
        assert_eq!(room_from_overflow("request exceeds the context window"), Some(0));
        assert_eq!(room_from_overflow("top_p: 0 < top_p <= 1"), None);
    }

    #[test]
    fn thinking_choices() {
        let m = |efforts: &[&str]| BasaltModel {
            id: "x".into(),
            object: String::new(),
            created: 0,
            owned_by: String::new(),
            status: Default::default(),
            context_length: None,
            reasoning: Some(ReasoningInfo { supported_efforts: efforts.iter().map(|s| s.to_string()).collect() }),
            architecture: None,
        };
        assert_eq!(m(&["high", "low", "none"]).thinking_values(), Some(vec![json!(false), json!("high"), json!("low")]));
        // Gemma 4: only the switch.
        assert_eq!(m(&["none"]).thinking_values(), Some(vec![json!(false), json!(true)]));
        assert_eq!(m(&[]).thinking_values(), None);
    }

    #[test]
    fn tool_choice_mapping() {
        let req = ChatRequest {
            model: "m".into(),
            messages: vec![],
            tools: Some(vec![json!({"type": "function"})]),
            think: None,
            options: Map::new(),
            keep_alive: None,
            stream: true,
            tool_choice: Some("none".into()),
        };
        let b = basalt_request(&req);
        assert_eq!(b["tool_choice"], "none");
        assert!(b["tools"].is_array());
    }

    /// Basalt's stream: content chunks, a finish chunk (usage null when
    /// include_usage), then the usage-only chunk that closes it.
    #[test]
    fn sse_translation_basalt() {
        let mut s = SseState { source: "basalt", ..Default::default() };
        let mut all = Vec::new();
        for l in [
            r#"data: {"id":"chatcmpl-1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"reasoning_content":"hm"},"finish_reason":null}]}"#,
            r#"data: {"id":"chatcmpl-1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":"Hi"},"finish_reason":null}]}"#,
            r#"data: {"id":"chatcmpl-1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":null}"#,
            r#"data: {"id":"chatcmpl-1","object":"chat.completion.chunk","choices":[],"usage":{"prompt_tokens":100,"completion_tokens":20,"total_tokens":120,"prompt_tokens_details":{"cached_tokens":64}}}"#,
            "data: [DONE]",
        ] {
            all.extend(s.feed(l).into_iter().map(Result::unwrap));
        }
        assert_eq!(all[0].message.as_ref().unwrap().thinking.as_deref(), Some("hm"));
        assert_eq!(all[0].completion_id.as_deref(), Some("chatcmpl-1"));
        assert_eq!(all[1].message.as_ref().unwrap().content, "Hi");
        assert_eq!(all.len(), 3);
        let last = all.last().unwrap();
        assert!(last.done);
        assert_eq!(last.done_reason.as_deref(), Some("stop"));
        assert_eq!(last.prompt_eval_count, Some(100));
        assert_eq!(last.prompt_eval_cached_count, Some(64));
        assert_eq!(last.eval_count, Some(20));
        // The usage chunk carried no timings: no speeds, only counts.
        assert_eq!(last.prompt_eval_duration, None);
        assert_eq!(last.eval_duration, None);
    }
}