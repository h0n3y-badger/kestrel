//! Thin typed client for the Ollama HTTP API (the only inference backend).

use anyhow::{Context, Result, bail};
use futures_util::{Stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::pin::Pin;

pub const DEFAULT_HOST: &str = "http://127.0.0.1:11434";

#[derive(Clone)]
pub struct Ollama {
    base: String,
    http: reqwest::Client,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ModelDetails {
    #[serde(default)]
    pub family: String,
    #[serde(default)]
    pub parameter_size: String,
    #[serde(default)]
    pub quantization_level: String,
    #[serde(default)]
    pub format: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelEntry {
    pub name: String,
    pub size: u64,
    pub digest: String,
    #[serde(default)]
    pub modified_at: String,
    #[serde(default)]
    pub details: ModelDetails,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunningModel {
    pub name: String,
    pub size: u64,
    pub size_vram: u64,
    #[serde(default)]
    pub context_length: u64,
    #[serde(default)]
    pub expires_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ShowResponse {
    #[serde(default)]
    pub modelfile: String,
    #[serde(default)]
    pub parameters: String,
    #[serde(default)]
    pub template: String,
    #[serde(default)]
    pub details: ModelDetails,
    #[serde(default)]
    pub model_info: Map<String, Value>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// `{values: [...], default: ...}` for thinking-capable models.
    #[serde(default)]
    pub thinking: Option<Value>,
    /// Only with `verbose: true`: `[{name, type, shape}]`.
    #[serde(default)]
    pub tensors: Option<Vec<TensorInfo>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TensorInfo {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub shape: Vec<u64>,
}

impl ShowResponse {
    pub fn has_capability(&self, cap: &str) -> bool {
        self.capabilities.iter().any(|c| c == cap)
    }

    /// The blob path the model's weights live at (`FROM` line of the Modelfile).
    pub fn weights_path(&self) -> Option<String> {
        self.modelfile
            .lines()
            .find_map(|l| l.strip_prefix("FROM "))
            .map(|s| s.trim().to_string())
            .filter(|s| s.starts_with('/'))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolCallFunction {
    pub name: String,
    #[serde(default)]
    pub arguments: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolCall {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub function: ToolCallFunction,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Message {
    pub role: String,
    #[serde(default)]
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
}

impl Message {
    pub fn new(role: &str, content: impl Into<String>) -> Self {
        Self { role: role.into(), content: content.into(), ..Default::default() }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<Message>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub think: Option<Value>,
    pub options: Map<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_alive: Option<Value>,
    pub stream: bool,
    /// llama.cpp only ("none" = tools stay in the prompt, but no call is parsed).
    #[serde(skip)]
    pub tool_choice: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct ChatChunk {
    #[serde(default)]
    pub message: Option<Message>,
    #[serde(default)]
    pub done: bool,
    #[serde(default)]
    pub done_reason: Option<String>,
    #[serde(default)]
    pub prompt_eval_count: Option<u64>,
    #[serde(default)]
    pub prompt_eval_cached_count: Option<u64>,
    #[serde(default)]
    pub prompt_eval_duration: Option<u64>,
    #[serde(default)]
    pub eval_count: Option<u64>,
    #[serde(default)]
    pub eval_duration: Option<u64>,
    #[serde(default)]
    pub load_duration: Option<u64>,
    #[serde(default)]
    pub error: Option<String>,
    /// llama.cpp only: id of the completion (for reasoning control).
    #[serde(default)]
    pub completion_id: Option<String>,
    /// llama.cpp only: speculative draft tokens proposed / accepted.
    #[serde(default)]
    pub draft_n: Option<u64>,
    #[serde(default)]
    pub draft_accepted: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PullProgress {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub digest: Option<String>,
    #[serde(default)]
    pub total: Option<u64>,
    #[serde(default)]
    pub completed: Option<u64>,
    #[serde(default)]
    pub error: Option<String>,
}

pub type ChunkStream<T> = Pin<Box<dyn Stream<Item = Result<T>> + Send>>;

impl Ollama {
    pub fn new(base: impl Into<String>) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(5))
            .build()
            .expect("http client");
        Self { base: base.into().trim_end_matches('/').to_string(), http }
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    async fn post_json<T: for<'de> Deserialize<'de>>(&self, path: &str, body: &Value) -> Result<T> {
        let resp = self.http.post(format!("{}{}", self.base, path)).json(body).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            bail!("ollama {path}: {status}: {}", error_text(&text));
        }
        serde_json::from_str(&text).with_context(|| format!("decoding {path}"))
    }

    pub async fn version(&self) -> Result<String> {
        let v: Value = self.http.get(format!("{}/api/version", self.base)).send().await?.json().await?;
        Ok(v["version"].as_str().unwrap_or_default().to_string())
    }

    pub async fn tags(&self) -> Result<Vec<ModelEntry>> {
        #[derive(Deserialize)]
        struct Tags {
            models: Vec<ModelEntry>,
        }
        let t: Tags = self.http.get(format!("{}/api/tags", self.base)).send().await?.json().await?;
        Ok(t.models)
    }

    pub async fn ps(&self) -> Result<Vec<RunningModel>> {
        #[derive(Deserialize)]
        struct Ps {
            models: Vec<RunningModel>,
        }
        let p: Ps = self.http.get(format!("{}/api/ps", self.base)).send().await?.json().await?;
        Ok(p.models)
    }

    pub async fn show(&self, model: &str, verbose: bool) -> Result<ShowResponse> {
        self.post_json("/api/show", &serde_json::json!({"model": model, "verbose": verbose})).await
    }

    pub async fn delete(&self, model: &str) -> Result<()> {
        let resp = self
            .http
            .delete(format!("{}/api/delete", self.base))
            .json(&serde_json::json!({"model": model}))
            .send()
            .await?;
        if !resp.status().is_success() {
            let s = resp.status();
            bail!("delete {model}: {s}: {}", error_text(&resp.text().await.unwrap_or_default()));
        }
        Ok(())
    }

    /// Load `model` with these options and keep it resident (empty chat = load only).
    pub async fn load(&self, model: &str, options: &Map<String, Value>, keep_alive: Value) -> Result<()> {
        let _: Value = self
            .post_json(
                "/api/chat",
                &serde_json::json!({"model": model, "messages": [], "options": options,
                                    "keep_alive": keep_alive, "stream": false}),
            )
            .await?;
        Ok(())
    }

    pub async fn unload(&self, model: &str) -> Result<()> {
        let _: Value = self
            .post_json("/api/generate", &serde_json::json!({"model": model, "keep_alive": 0, "stream": false}))
            .await?;
        Ok(())
    }

    pub async fn embed(&self, model: &str, input: &[String]) -> Result<Vec<Vec<f32>>> {
        #[derive(Deserialize)]
        struct Emb {
            embeddings: Vec<Vec<f32>>,
        }
        let e: Emb = self.post_json("/api/embed", &serde_json::json!({"model": model, "input": input})).await?;
        Ok(e.embeddings)
    }

    /// Streamed chat. Dropping the stream closes the connection, which makes Ollama
    /// cancel generation: this is how Stop works.
    pub async fn chat_stream(&self, req: &ChatRequest) -> Result<ChunkStream<ChatChunk>> {
        self.ndjson("/api/chat", serde_json::to_value(req)?).await
    }

    /// Streamed pull. Ollama downloads 16 ranged parts per blob in parallel and keeps
    /// `-partial` files, so cancelling (dropping) and pulling again resumes.
    pub async fn pull_stream(&self, model: &str) -> Result<ChunkStream<PullProgress>> {
        self.ndjson("/api/pull", serde_json::json!({"model": model, "stream": true})).await
    }

    async fn ndjson<T: for<'de> Deserialize<'de> + Send + 'static>(
        &self,
        path: &str,
        body: Value,
    ) -> Result<ChunkStream<T>> {
        let resp = self.http.post(format!("{}{}", self.base, path)).json(&body).send().await?;
        let status = resp.status();
        if !status.is_success() {
            bail!("ollama {path}: {status}: {}", error_text(&resp.text().await.unwrap_or_default()));
        }
        Ok(Box::pin(ndjson_lines(resp.bytes_stream()).map(|line| {
            let line = line?;
            let v: Value = serde_json::from_str(&line).context("bad NDJSON line")?;
            if let Some(err) = v.get("error").and_then(Value::as_str) {
                bail!("ollama: {err}");
            }
            Ok(serde_json::from_value(v)?)
        })))
    }
}

fn error_text(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| body.chars().take(300).collect())
}

/// Split a byte stream into newline-delimited text lines.
fn ndjson_lines<S, B>(bytes: S) -> impl Stream<Item = Result<String>>
where
    S: Stream<Item = reqwest::Result<B>> + Send + 'static,
    B: AsRef<[u8]>,
{
    let mut buf: Vec<u8> = Vec::new();
    bytes
        .map(move |chunk| -> Result<Vec<String>> {
            buf.extend_from_slice(chunk?.as_ref());
            let mut out = Vec::new();
            while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = buf.drain(..=pos).collect();
                let s = String::from_utf8_lossy(&line).trim().to_string();
                if !s.is_empty() {
                    out.push(s);
                }
            }
            Ok(out)
        })
        .flat_map(|r| {
            futures_util::stream::iter(match r {
                Ok(lines) => lines.into_iter().map(Ok).collect::<Vec<_>>(),
                Err(e) => vec![Err(e)],
            })
        })
}
