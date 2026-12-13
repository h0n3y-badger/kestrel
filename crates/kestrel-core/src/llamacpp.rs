//! llama.cpp backend: runs one `llama-server` per loaded model and talks to it.
//!
//! - Each server listens on a private Unix socket in `$XDG_RUNTIME_DIR/kestrel`
//!   (mode 0700), so there are no port collisions and nothing on TCP; it also
//!   requires a random API key, passed through the environment (argv is
//!   world-readable in /proc).
//! - Memory placement is llama.cpp's own `--fit`: anything left on "auto"
//!   (GPU layers, context, MoE expert offload) is chosen at load time to fill the
//!   GPU and spill the rest to system RAM, experts first. `llama-fit-params` runs
//!   the same algorithm as a dry run (metadata only, no weights), which is what
//!   the "before loading" memory preview shows.
//! - Chat goes through `/v1/chat/completions`; the stream is translated into the
//!   same `ChatChunk`s the Ollama client produces, so the engine and all its
//!   safeguards (repetition, budgets, tool caps, wall clock, Stop) are shared.

use crate::ollama::{ChatChunk, ChatRequest, ChunkStream, Message, ToolCall, ToolCallFunction};
use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

// ---------- binaries ----------

/// The llama-server to use: the configured path, else a Kestrel build in
/// ~/.local/opt/llama.cpp-kestrel, else one on PATH, else the copy Ollama ships.
pub fn find_server(configured: &str) -> Option<PathBuf> {
    if !configured.trim().is_empty() {
        let p = PathBuf::from(crate::tools::policy::expand_home(configured.trim(), &dirs::home_dir().unwrap_or_default()));
        return p.is_file().then_some(p);
    }
    let mut cands = Vec::new();
    if let Some(h) = dirs::home_dir() {
        cands.push(h.join(".local/opt/llama.cpp-kestrel/bin/llama-server"));
    }
    cands.extend(path_dirs().into_iter().map(|d| d.join("llama-server")));
    cands.push(PathBuf::from("/usr/lib/ollama/llama-server"));
    cands.into_iter().find(|p| p.is_file())
}

/// The absolute directories on PATH. Empty and relative entries are dropped:
/// they name the current directory, which may be a workspace the model writes.
pub fn path_dirs() -> Vec<PathBuf> {
    std::env::var_os("PATH").map(|p| absolute_dirs(&p)).unwrap_or_default()
}

fn absolute_dirs(path: &std::ffi::OsStr) -> Vec<PathBuf> {
    std::env::split_paths(path).filter(|d| d.is_absolute()).collect()
}

/// Directory to start a llama.cpp binary in. ggml's dynamic backend loader
/// dlopens `libggml-*.so` from the current directory too, so this is never
/// Kestrel's own cwd: the candidate's workdir, else the backend subfolder,
/// else the binary's own directory, else `/`.
pub fn launch_dir(workdir: Option<&Path>, bin: &Path) -> PathBuf {
    if let Some(d) = workdir.filter(|d| d.is_absolute()) {
        return d.to_path_buf();
    }
    if let Some(d) = backend_dir(bin).filter(|d| d.is_absolute()) {
        return d;
    }
    let abs = if bin.is_absolute() { bin.to_path_buf() } else { bin.canonicalize().unwrap_or_default() };
    match abs.parent() {
        Some(d) if d.is_absolute() => d.to_path_buf(),
        _ => PathBuf::from("/"),
    }
}

/// `dir` followed by the inherited LD_LIBRARY_PATH, without empty entries
/// (an empty entry makes the dynamic linker search the current directory).
pub fn ld_library_path(dirs: &[&Path]) -> std::ffi::OsString {
    let inherited = std::env::var_os("LD_LIBRARY_PATH").unwrap_or_default();
    let all: Vec<PathBuf> = dirs.iter().map(|d| d.to_path_buf()).chain(std::env::split_paths(&inherited)).filter(|d| d.is_absolute()).collect();
    std::env::join_paths(all).unwrap_or_default()
}

/// Working directory for a llama.cpp binary. ggml looks for its GPU backend
/// libraries (`libggml-cuda.so`, ...) in the executable's directory and the
/// current directory; Ollama's packaged copy keeps them in subfolders
/// (`cuda_v13/`, `vulkan/`, `rocm/`), so start inside the best one.
pub fn backend_dir(bin: &Path) -> Option<PathBuf> {
    let dir = bin.parent()?;
    let has = |d: &Path, lib: &str| d.join(lib).exists();
    if ["libggml-cuda.so", "libggml-vulkan.so", "libggml-hip.so"].iter().any(|l| has(dir, l)) {
        return None; // backends sit next to the binary already
    }
    let nvidia = Path::new("/proc/driver/nvidia/version").exists();
    let mut subs: Vec<PathBuf> = std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    subs.sort();
    let rank = |p: &Path| {
        let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        match () {
            _ if nvidia && n.starts_with("cuda") && has(p, "libggml-cuda.so") => 3,
            _ if n.starts_with("rocm") && has(p, "libggml-hip.so") => 2,
            _ if n.starts_with("vulkan") && has(p, "libggml-vulkan.so") => 1,
            _ => 0,
        }
    };
    // Highest rank; among CUDA dirs the newest (cuda_v13 over cuda_v12).
    subs.into_iter().filter(|p| rank(p) > 0).max_by_key(|p| (rank(p), p.clone()))
}

/// `llama-fit-params` next to the server binary, if there is one.
pub fn find_fit_tool(server: &Path) -> Option<PathBuf> {
    let p = server.with_file_name("llama-fit-params");
    p.is_file().then_some(p)
}

pub async fn server_version(bin: &Path) -> Result<String> {
    let out = Command::new(bin).arg("--version").output().await?;
    let text = String::from_utf8_lossy(&out.stderr).into_owned() + &String::from_utf8_lossy(&out.stdout);
    Ok(text.lines().find(|l| l.starts_with("version:")).unwrap_or("").trim_start_matches("version:").trim().to_string())
}

// ---------- load spec ----------

/// How to load a model. `None` means "auto" (decided by `--fit`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct LoadSpec {
    pub model: PathBuf,
    pub mmproj: Option<PathBuf>,
    pub ctx: Option<u64>,
    pub n_gpu_layers: Option<i64>,
    pub n_cpu_moe: Option<u64>,
    pub batch: Option<u64>,
    pub ubatch: Option<u64>,
    /// KV cache type for K and V ("f16", "q8_0", ...).
    pub kv_type: Option<String>,
    /// "on" | "off" | "auto"
    pub flash_attn: Option<String>,
    /// n-gram speculative decoding (lossless; big win on code and edits).
    pub spec_ngram: bool,
    pub mlock: bool,
    pub threads: Option<i64>,
    /// MiB to leave free on each GPU (fit target).
    pub fit_target_mib: u64,
    /// Smallest context fit may shrink an "auto" context to.
    pub fit_ctx_min: u64,
    pub embedding: bool,
    /// Chat template to use instead of the GGUF's (bundled fallback for models
    /// that ship without one, e.g. Ollama's gpt-oss blobs).
    pub chat_template: Option<String>,
    /// Extra arguments, passed as-is after Kestrel's own.
    pub extra_args: Vec<String>,
    /// `--device` (from the runtime/compute choice; "none" = CPU only).
    pub device: Option<String>,
    /// Directory to start in (Ollama's per-backend folders); None = auto.
    pub workdir: Option<PathBuf>,
    /// Extra environment (hides GPU backends that weren't chosen, so they don't
    /// even create a context: `CUDA_VISIBLE_DEVICES=""`).
    pub env: Vec<(String, String)>,
}

/// Bundled chat templates for architectures whose GGUFs often lack one.
pub fn fallback_template(arch: &str) -> Option<&'static str> {
    match arch {
        // From openai/gpt-oss (Apache-2.0), as shipped in llama.cpp models/templates.
        "gpt-oss" => Some(include_str!("../templates/gpt-oss.jinja")),
        _ => None,
    }
}

impl LoadSpec {
    /// Arguments that affect memory; shared by the server and the fit dry run.
    fn memory_args(&self) -> Vec<String> {
        let mut a: Vec<String> = vec!["-m".into(), self.model.display().to_string()];
        let mut push = |k: &str, v: String| {
            a.push(k.into());
            a.push(v);
        };
        // Fit adjusts only what is unset; an explicit layer count turns it off
        // (llama.cpp would otherwise refuse), and then a context must be given.
        let fit = self.n_gpu_layers.is_none();
        push("--fit", if fit { "on".into() } else { "off".into() });
        if fit {
            push("--fit-target", self.fit_target_mib.to_string());
            push("--fit-ctx", self.fit_ctx_min.max(512).to_string());
        }
        match (self.ctx, fit) {
            (Some(c), _) => push("-c", c.to_string()),
            (None, false) => push("-c", "8192".into()),
            (None, true) => {}
        }
        if let Some(n) = self.n_gpu_layers {
            push("-ngl", if n < 0 { "all".into() } else { n.to_string() });
        }
        if let Some(n) = self.n_cpu_moe.filter(|n| *n > 0) {
            push("--n-cpu-moe", n.to_string());
        }
        if let Some(b) = self.batch {
            push("-b", b.to_string());
        }
        if let Some(b) = self.ubatch {
            push("-ub", b.to_string());
        }
        if let Some(t) = self.kv_type.as_deref().filter(|t| !t.is_empty() && *t != "f16") {
            push("-ctk", t.into());
            push("-ctv", t.into());
        }
        if let Some(d) = self.device.as_deref().filter(|d| !d.is_empty()) {
            push("--device", d.into());
        }
        push("-fa", self.flash_attn.clone().unwrap_or_else(|| "auto".into()));
        // One slot: each extra slot is another full KV cache (Jan #9183).
        push("-np", "1".into());
        a
    }

    pub fn server_args(&self) -> Vec<String> {
        let mut a = self.memory_args();
        if let Some(m) = &self.mmproj {
            a.extend(["--mmproj".into(), m.display().to_string()]);
        }
        if self.spec_ngram && !self.embedding {
            a.extend(["--spec-type".into(), "ngram-mod".into()]);
        }
        if self.mlock {
            a.push("--mlock".into());
        }
        if let Some(t) = self.threads {
            a.extend(["-t".into(), t.to_string()]);
        }
        if self.embedding {
            a.extend(["--embeddings".into(), "--pooling".into(), "mean".into()]);
        }
        // Verbosity 3 (info) prints the placement: fit decisions, offloaded layers, buffers.
        a.extend(["--jinja".into(), "--no-webui".into(), "--metrics".into(), "-lv".into(), "4".into()]);
        a.extend(self.extra_args.iter().cloned());
        a
    }

    /// The full command line as the user sees it (socket and key left out).
    pub fn command_line(&self, bin: &Path) -> String {
        let mut s = std::iter::once(bin.display().to_string())
            .chain(self.server_args().into_iter().map(|s| if s.contains(' ') { format!("'{s}'") } else { s }))
            .collect::<Vec<_>>()
            .join(" ");
        if self.chat_template.is_some() {
            s.push_str(" --chat-template-file <bundled template>");
        }
        s
    }
}

// ---------- fit dry run ----------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DeviceMemory {
    pub name: String,
    pub model: u64,
    pub context: u64,
    pub compute: u64,
}

impl DeviceMemory {
    pub fn total(&self) -> u64 {
        self.model + self.context + self.compute
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FitPlan {
    /// What fit chose (or what was set).
    pub ctx: u64,
    pub n_gpu_layers: i64,
    /// Tensor overrides fit added (e.g. expert tensors moved to CPU).
    pub overrides: Vec<String>,
    /// MoE layers whose experts stay in system RAM.
    pub expert_layers_on_cpu: usize,
    pub gpus: Vec<DeviceMemory>,
    pub host: DeviceMemory,
    pub elapsed_ms: u64,
}

const MIB: u64 = 1024 * 1024;

fn parse_fitted(out: &str) -> Option<(u64, i64, Vec<String>)> {
    let line = out.lines().rev().find(|l| l.trim_start().starts_with("-c "))?;
    let toks = shell_split(line);
    let mut ctx = 0;
    let mut ngl = 0;
    let mut ot = Vec::new();
    let mut it = toks.iter();
    while let Some(t) = it.next() {
        match t.as_str() {
            "-c" => ctx = it.next()?.parse().ok()?,
            "-ngl" => ngl = it.next()?.parse().ok()?,
            "-ot" => ot = it.next()?.split(',').map(str::to_string).collect(),
            _ => {}
        }
    }
    Some((ctx, ngl, ot))
}

fn parse_print(out: &str) -> (Vec<DeviceMemory>, DeviceMemory) {
    let mut gpus = Vec::new();
    let mut host = DeviceMemory { name: "Host".into(), ..Default::default() };
    for l in out.lines() {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() != 4 || f[1..].iter().any(|x| x.parse::<u64>().is_err()) {
            continue;
        }
        let n = |i: usize| f[i].parse::<u64>().unwrap() * MIB;
        let d = DeviceMemory { name: f[0].to_string(), model: n(1), context: n(2), compute: n(3) };
        if f[0] == "Host" { host = d } else { gpus.push(d) }
    }
    (gpus, host)
}

fn shell_split(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for c in s.trim().chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Run llama.cpp's placement as a dry run: what it would choose, and how much
/// GPU and host memory that takes. Reads metadata only (well under a second).
pub async fn fit_plan(fit_tool: &Path, spec: &LoadSpec) -> Result<FitPlan> {
    let start = Instant::now();
    let base = spec.memory_args();
    let run = |args: Vec<String>| async move {
        let mut cmd = Command::new(fit_tool);
        cmd.args(&args).stdin(Stdio::null()).kill_on_drop(true);
        cmd.envs(spec.env.iter().map(|(k, v)| (k, v)));
        cmd.current_dir(launch_dir(spec.workdir.as_deref(), fit_tool));
        let out = tokio::time::timeout(Duration::from_secs(60), cmd.output())
        .await
        .context("llama-fit-params timed out")??;
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            let tail: Vec<&str> = err.lines().rev().filter(|l| !l.trim().is_empty()).take(4).collect();
            bail!("{}", tail.into_iter().rev().collect::<Vec<_>>().join("\n"));
        }
        Ok(stdout)
    };
    let (ctx, ngl, overrides) = if spec.n_gpu_layers.is_none() {
        parse_fitted(&run(base.clone()).await?).context("unexpected llama-fit-params output")?
    } else {
        (spec.ctx.unwrap_or(8192), spec.n_gpu_layers.unwrap(), Vec::new())
    };
    // Measure the exact placement: fixed values, fit off.
    let mut fixed = LoadSpec { ctx: Some(ctx), n_gpu_layers: Some(ngl), ..spec.clone() }.memory_args();
    if !overrides.is_empty() {
        fixed.extend(["-ot".into(), overrides.join(",")]);
    }
    fixed.extend(["--fit-print".into(), "on".into()]);
    let (gpus, host) = parse_print(&run(fixed).await?);
    let expert_layers_on_cpu = overrides.iter().filter(|o| o.contains("exps") || o.contains("ffn_")).count()
        + spec.n_cpu_moe.unwrap_or(0) as usize;
    Ok(FitPlan { ctx, n_gpu_layers: ngl, overrides, expert_layers_on_cpu, gpus, host, elapsed_ms: start.elapsed().as_millis() as u64 })
}

// ---------- running servers ----------

#[derive(Debug, Clone, Serialize)]
pub struct ServerInfo {
    pub id: String,
    pub pid: Option<u32>,
    pub spec: LoadSpec,
    pub command_line: String,
    pub ctx: u64,
    /// (layers on the GPU, total layers) from the server log.
    pub offloaded: Option<(u64, u64)>,
    pub started: String,
    pub idle_secs: u64,
    pub embedding: bool,
}

pub struct Server {
    pub id: String,
    pub spec: LoadSpec,
    /// The llama-server binary it runs.
    pub bin: PathBuf,
    child: tokio::sync::Mutex<Child>,
    pub pid: Option<u32>,
    socket: PathBuf,
    key: String,
    http: reqwest::Client,
    pub log: Arc<Mutex<VecDeque<String>>>,
    /// The first lines (the load), kept for the whole run.
    log_head: Arc<Mutex<Vec<String>>>,
    started: chrono::DateTime<chrono::Utc>,
    last_used: Mutex<Instant>,
    pub command_line: String,
    pub ctx: Mutex<u64>,
    pub offloaded: Arc<Mutex<Option<(u64, u64)>>>,
    /// Id of the completion streaming right now (for "answer now").
    pub completion: Arc<Mutex<Option<String>>>,
}

const LOG_LINES: usize = 400;
const LOG_HEAD: usize = 200;

impl Server {
    fn url(&self, path: &str) -> String {
        // Host is ignored on a Unix socket; it only has to parse.
        format!("http://llama{path}")
    }

    pub fn touch(&self) {
        *self.last_used.lock().unwrap() = Instant::now();
    }

    /// The load (first lines, always kept) and the last `n` lines after it.
    pub fn log_tail(&self, n: usize) -> Vec<String> {
        let head = self.log_head.lock().unwrap().clone();
        let l = self.log.lock().unwrap();
        let mut out = head;
        if !l.is_empty() {
            out.push(format!("… (last {} lines)", l.len().min(n)));
            out.extend(l.iter().skip(l.len().saturating_sub(n)).cloned());
        }
        out
    }

    async fn get(&self, path: &str) -> Result<reqwest::Response> {
        Ok(self.http.get(self.url(path)).bearer_auth(&self.key).send().await?)
    }

    pub async fn props(&self) -> Result<Value> {
        Ok(self.get("/props").await?.error_for_status()?.json().await?)
    }

    async fn wait_ready(&self, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.child.lock().await.try_wait()? {
                bail!("llama-server exited ({status}) while loading:\n{}", explain(&self.log_tail(12)));
            }
            if let Ok(r) = self.get("/health").await {
                if r.status().is_success() {
                    return Ok(());
                }
            }
            if Instant::now() > deadline {
                bail!("llama-server did not become ready in {} s:\n{}", timeout.as_secs(), self.log_tail(8).join("\n"));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn kill(&self) {
        let mut c = self.child.lock().await;
        if let Some(pid) = self.pid {
            unsafe { libc::kill(pid as i32, libc::SIGTERM) };
            if tokio::time::timeout(Duration::from_secs(5), c.wait()).await.is_ok() {
                let _ = std::fs::remove_file(&self.socket);
                let _ = std::fs::remove_file(self.socket.with_extension("jinja"));
                return;
            }
        }
        let _ = c.kill().await;
        let _ = std::fs::remove_file(&self.socket);
                let _ = std::fs::remove_file(self.socket.with_extension("jinja"));
    }

    pub async fn alive(&self) -> bool {
        matches!(self.child.lock().await.try_wait(), Ok(None))
    }

    /// End the current reasoning block so the model answers now.
    pub async fn end_reasoning(&self, completion_id: &str) -> Result<()> {
        let r = self
            .http
            .post(self.url("/v1/chat/completions/control"))
            .bearer_auth(&self.key)
            .json(&json!({"id": completion_id, "action": "reasoning_end"}))
            .send()
            .await?;
        let v: Value = r.json().await.unwrap_or_default();
        if v["success"] == json!(false) {
            bail!("{}", v["message"].as_str().unwrap_or("reasoning control refused"));
        }
        Ok(())
    }

    pub async fn embed(&self, input: &[String]) -> Result<Vec<Vec<f32>>> {
        self.touch();
        let r = self.http.post(self.url("/v1/embeddings")).bearer_auth(&self.key).json(&json!({"input": input})).send().await?;
        let status = r.status();
        let v: Value = r.json().await?;
        if !status.is_success() {
            bail!("embeddings: {status}: {}", v["error"]["message"].as_str().unwrap_or(""));
        }
        let mut data: Vec<(u64, Vec<f32>)> = v["data"]
            .as_array()
            .context("no embeddings")?
            .iter()
            .map(|d| (d["index"].as_u64().unwrap_or(0), serde_json::from_value(d["embedding"].clone()).unwrap_or_default()))
            .collect();
        data.sort_by_key(|d| d.0);
        Ok(data.into_iter().map(|d| d.1).collect())
    }

    /// Streamed chat in Ollama's chunk shape. Dropping the stream closes the
    /// connection, which makes llama-server stop generating (Stop button).
    pub async fn chat_stream(&self, req: &ChatRequest) -> Result<ChunkStream<ChatChunk>> {
        self.touch();
        let body = openai_request(req);
        let resp = self.http.post(self.url("/v1/chat/completions")).bearer_auth(&self.key).json(&body).send().await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            let msg = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v["error"]["message"].as_str().map(str::to_string))
                .unwrap_or(text);
            bail!("llama-server: {status}: {msg}");
        }
        let mut state = SseState { source: "llama-server", ..Default::default() };
        let lines = sse_lines(resp.bytes_stream());
        let current = self.completion.clone();
        *current.lock().unwrap() = None;
        Ok(Box::pin(lines.flat_map(move |line| {
            let out: Vec<Result<ChatChunk>> = match line {
                Err(e) => vec![Err(e)],
                Ok(l) => state.feed(&l),
            };
            for c in out.iter().flatten() {
                if c.done {
                    *current.lock().unwrap() = None;
                } else if let Some(id) = &c.completion_id {
                    *current.lock().unwrap() = Some(id.clone());
                }
            }
            futures_util::stream::iter(out)
        })))
    }
}

/// Turn a crash log into something actionable.
fn explain(tail: &[String]) -> String {
    let joined = tail.join("\n");
    let low = joined.to_ascii_lowercase();
    let hint = if low.contains("out of memory") || low.contains("failed to allocate") || low.contains("cudamalloc") {
        "Not enough memory. Set GPU layers and context back to Auto, lower the context, or use a smaller quant.\n"
    } else if low.contains("unknown model architecture") || low.contains("unknown architecture") {
        "This llama.cpp build does not know this model's architecture; a newer llama-server is needed.\n"
    } else if low.contains("error loading model") {
        "llama.cpp could not read this model file.\n"
    } else {
        ""
    };
    format!("{hint}{joined}")
}

/// Request body for `/v1/chat/completions` from Ollama-shaped settings.
pub fn openai_request(req: &ChatRequest) -> Value {
    let mut b = Map::new();
    b.insert("model".into(), json!(req.model));
    b.insert("messages".into(), Value::Array(openai_messages(&req.messages)));
    b.insert("stream".into(), json!(true));
    b.insert("stream_options".into(), json!({"include_usage": true}));
    b.insert("cache_prompt".into(), json!(true));
    b.insert("reasoning_format".into(), json!("deepseek"));
    b.insert("reasoning_control".into(), json!(true));
    if let Some(t) = &req.tools {
        b.insert("tools".into(), json!(t));
        b.insert("parallel_tool_calls".into(), json!(true));
        if let Some(c) = &req.tool_choice {
            b.insert("tool_choice".into(), json!(c));
        }
    }
    for (k, v) in &req.options {
        let key = match k.as_str() {
            "temperature" | "top_p" | "top_k" | "min_p" | "repeat_penalty" | "repeat_last_n" | "presence_penalty" | "seed" => k.as_str(),
            "num_predict" => "max_tokens",
            _ => continue, // load options (num_ctx, num_gpu, ...) don't belong in a request
        };
        b.insert(key.into(), v.clone());
    }
    match &req.think {
        Some(Value::Bool(false)) => {
            b.insert("reasoning_effort".into(), json!("none"));
            b.insert("chat_template_kwargs".into(), json!({"enable_thinking": false}));
        }
        Some(Value::String(level)) => {
            b.insert("reasoning_effort".into(), json!(level));
            b.insert("chat_template_kwargs".into(), json!({"reasoning_effort": level}));
        }
        _ => {}
    }
    Value::Object(b)
}

pub(crate) fn openai_messages(msgs: &[Message]) -> Vec<Value> {
    let mut out = Vec::new();
    let mut pending_ids: VecDeque<String> = VecDeque::new();
    let mut n = 0usize;
    for m in msgs {
        match m.role.as_str() {
            "assistant" => {
                let mut o = json!({"role": "assistant", "content": m.content});
                // The engine only keeps thinking on the current reply's earlier
                // rounds; the template decides how to render it (gpt-oss: `thinking`).
                if let Some(t) = m.thinking.as_deref().filter(|t| !t.is_empty()) {
                    o["reasoning_content"] = json!(t);
                }
                if let Some(tcs) = m.tool_calls.as_ref().filter(|t| !t.is_empty()) {
                    pending_ids.clear();
                    let calls: Vec<Value> = tcs
                        .iter()
                        .map(|tc| {
                            n += 1;
                            let id = tc.id.clone().unwrap_or_else(|| format!("call_{n}"));
                            pending_ids.push_back(id.clone());
                            let args = match &tc.function.arguments {
                                Value::String(s) => s.clone(),
                                v => v.to_string(),
                            };
                            json!({"id": id, "type": "function", "function": {"name": tc.function.name, "arguments": args}})
                        })
                        .collect();
                    o["tool_calls"] = Value::Array(calls);
                }
                out.push(o);
            }
            "tool" => {
                n += 1;
                let id = pending_ids.pop_front().unwrap_or_else(|| format!("call_{n}"));
                out.push(json!({"role": "tool", "tool_call_id": id, "content": m.content}));
            }
            r => out.push(json!({"role": r, "content": m.content})),
        }
    }
    out
}

#[derive(Default)]
pub(crate) struct PartialCall {
    pub(crate) id: Option<String>,
    pub(crate) name: String,
    pub(crate) args: String,
}

#[derive(Default)]
pub(crate) struct SseState {
    pub(crate) calls: Vec<PartialCall>,
    pub(crate) finish: Option<String>,
    pub(crate) id: Option<String>,
    pub(crate) id_sent: bool,
    pub(crate) done: bool,
    /// OpenAI `usage` of the final chunk (basalt has no `timings`).
    pub(crate) usage: Option<Value>,
    /// Names the server in stream errors ("llama-server", "basalt").
    pub(crate) source: &'static str,
}

impl SseState {
    pub(crate) fn feed(&mut self, line: &str) -> Vec<Result<ChatChunk>> {
        let Some(data) = line.strip_prefix("data:").map(str::trim) else { return vec![] };
        if self.done {
            return vec![];
        }
        if data == "[DONE]" {
            // A server that ends without a `timings` or usage chunk still gets its
            // final chunk: the calls it streamed and how the reply stopped.
            return vec![Ok(self.finish_chunk(None))];
        }
        let v: Value = match serde_json::from_str(data) {
            Ok(v) => v,
            Err(e) => return vec![Err(anyhow::anyhow!("bad stream data: {e}"))],
        };
        if let Some(err) = v.get("error") {
            let msg = err["message"].as_str().map(str::to_string).unwrap_or_else(|| err.to_string());
            let src = if self.source.is_empty() { "llama-server" } else { self.source };
            return vec![Err(anyhow::anyhow!("{src}: {msg}"))];
        }
        let mut out = Vec::new();
        if self.id.is_none() {
            self.id = v["id"].as_str().map(str::to_string);
        }
        if let Some(choice) = v["choices"].get(0) {
            let d = &choice["delta"];
            let thinking = d["reasoning_content"].as_str().filter(|s| !s.is_empty()).map(str::to_string);
            let content = d["content"].as_str().unwrap_or("").to_string();
            if let Some(tcs) = d["tool_calls"].as_array() {
                for tc in tcs {
                    let i = tc["index"].as_u64().unwrap_or(self.calls.len() as u64) as usize;
                    while self.calls.len() <= i {
                        self.calls.push(PartialCall::default());
                    }
                    let c = &mut self.calls[i];
                    if let Some(id) = tc["id"].as_str() {
                        c.id = Some(id.to_string());
                    }
                    if let Some(nm) = tc["function"]["name"].as_str() {
                        c.name.push_str(nm);
                    }
                    if let Some(a) = tc["function"]["arguments"].as_str() {
                        c.args.push_str(a);
                    }
                }
            }
            if thinking.is_some() || !content.is_empty() {
                let mut chunk = ChatChunk {
                    message: Some(Message { role: "assistant".into(), content, thinking, ..Default::default() }),
                    ..Default::default()
                };
                if !self.id_sent {
                    chunk.completion_id = self.id.clone();
                    self.id_sent = true;
                }
                out.push(Ok(chunk));
            }
            if let Some(f) = choice["finish_reason"].as_str() {
                self.finish = Some(f.to_string());
            }
        }
        let usage_only = v["choices"].as_array().is_some_and(|c| c.is_empty());
        // `stream_options.include_usage`: a usage object of its own (basalt), or on
        // the final chunk (llama.cpp).
        if usage_only && let Some(u) = v.get("usage").filter(|u| u.is_object()) {
            self.usage = Some(u.clone());
        }
        // The final chunk carries `timings` (llama.cpp, or basalt passing them
        // through); basalt's usage-only chunk closes the stream instead.
        if let Some(t) = v.get("timings").filter(|_| self.finish.is_some() || usage_only) {
            out.push(Ok(self.finish_chunk(Some(t))));
        } else if usage_only && self.finish.is_some() {
            out.push(Ok(self.finish_chunk(None)));
        }
        out
    }

    /// The stream's last chunk: the tool calls assembled, how it stopped, and the
    /// token counts (`timings` when present, else OpenAI `usage`).
    fn finish_chunk(&mut self, timings: Option<&Value>) -> ChatChunk {
        self.done = true;
        let calls: Vec<ToolCall> = self
            .calls
            .drain(..)
            .filter(|c| !c.name.is_empty())
            .map(|c| ToolCall {
                id: c.id,
                function: ToolCallFunction {
                    name: c.name,
                    arguments: serde_json::from_str(&c.args).unwrap_or_else(|_| if c.args.trim().is_empty() { json!({}) } else { Value::String(c.args) }),
                },
            })
            .collect();
        let mut chunk = ChatChunk {
            message: (!calls.is_empty()).then(|| Message { role: "assistant".into(), tool_calls: Some(calls), ..Default::default() }),
            done: true,
            done_reason: self.finish.clone(),
            completion_id: self.id.clone(),
            ..Default::default()
        };
        if let Some(t) = timings {
            let u = |k: &str| t[k].as_f64().unwrap_or(0.0);
            let cached = u("cache_n") as u64;
            let fresh = u("prompt_n") as u64;
            chunk.prompt_eval_count = Some(fresh + cached);
            chunk.prompt_eval_cached_count = Some(cached);
            chunk.prompt_eval_duration = Some((u("prompt_ms") * 1e6) as u64);
            chunk.eval_count = Some(u("predicted_n") as u64);
            chunk.eval_duration = Some((u("predicted_ms") * 1e6) as u64);
            chunk.draft_n = t["draft_n"].as_u64();
            chunk.draft_accepted = t["draft_n_accepted"].as_u64();
        } else if let Some(u) = &self.usage {
            // Token counts without timings: no speeds, but the budget maths works.
            chunk.prompt_eval_count = u["prompt_tokens"].as_u64();
            chunk.prompt_eval_cached_count = u["prompt_tokens_details"]["cached_tokens"].as_u64();
            chunk.eval_count = u["completion_tokens"].as_u64();
        }
        chunk
    }
}

pub(crate) fn sse_lines<S, B>(bytes: S) -> impl futures_util::Stream<Item = Result<String>>
where
    S: futures_util::Stream<Item = reqwest::Result<B>> + Send + 'static,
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

// ---------- manager ----------

pub struct Manager {
    servers: Mutex<HashMap<String, Arc<Server>>>,
    /// Serialises loads so two chats can't start the same model twice.
    loading: tokio::sync::Mutex<()>,
    runtime_dir: PathBuf,
}

impl Default for Manager {
    fn default() -> Self {
        Self::new()
    }
}

fn runtime_dir() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join(format!("kestrel-{}", std::process::id()))
}

impl Manager {
    pub fn new() -> Self {
        Self { servers: Default::default(), loading: Default::default(), runtime_dir: runtime_dir() }
    }

    pub fn get(&self, id: &str) -> Option<Arc<Server>> {
        self.servers.lock().unwrap().get(id).cloned()
    }

    pub fn list(&self) -> Vec<ServerInfo> {
        let s = self.servers.lock().unwrap();
        let mut v: Vec<ServerInfo> = s
            .values()
            .map(|x| ServerInfo {
                id: x.id.clone(),
                pid: x.pid,
                spec: x.spec.clone(),
                command_line: x.command_line.clone(),
                ctx: *x.ctx.lock().unwrap(),
                offloaded: *x.offloaded.lock().unwrap(),
                started: x.started.to_rfc3339(),
                idle_secs: x.last_used.lock().unwrap().elapsed().as_secs(),
                embedding: x.spec.embedding,
            })
            .collect();
        v.sort_by(|a, b| a.id.cmp(&b.id));
        v
    }

    /// Make sure `id` runs with exactly `spec`, starting or restarting it.
    /// With `max_chat_models`, the least recently used chat model is stopped first.
    pub async fn ensure(&self, bin: &Path, id: &str, spec: &LoadSpec, max_chat_models: usize) -> Result<Arc<Server>> {
        let _g = self.loading.lock().await;
        if let Some(s) = self.get(id) {
            if s.spec == *spec && s.alive().await {
                s.touch();
                return Ok(s);
            }
            self.unload(id).await;
        }
        if !spec.embedding {
            loop {
                let victim = {
                    let s = self.servers.lock().unwrap();
                    let chat: Vec<&Arc<Server>> = s.values().filter(|x| !x.spec.embedding).collect();
                    if chat.len() < max_chat_models.max(1) {
                        None
                    } else {
                        chat.iter().max_by_key(|x| x.last_used.lock().unwrap().elapsed()).map(|x| x.id.clone())
                    }
                };
                match victim {
                    Some(v) => self.unload(&v).await,
                    None => break,
                }
            }
        }
        let server = self.start(bin, id, spec).await?;
        self.servers.lock().unwrap().insert(id.to_string(), server.clone());
        Ok(server)
    }

    async fn start(&self, bin: &Path, id: &str, spec: &LoadSpec) -> Result<Arc<Server>> {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&self.runtime_dir)?;
        std::fs::set_permissions(&self.runtime_dir, std::fs::Permissions::from_mode(0o700))?;
        let socket = self.runtime_dir.join(format!("{}.sock", uuid::Uuid::new_v4().simple()));
        let key = uuid::Uuid::new_v4().simple().to_string() + &uuid::Uuid::new_v4().simple().to_string();
        let mut cmd = Command::new(bin);
        cmd.args(spec.server_args());
        if let Some(t) = &spec.chat_template {
            let f = socket.with_extension("jinja");
            std::fs::write(&f, t)?;
            cmd.arg("--chat-template-file").arg(&f);
        }
        cmd.args(["--host", &socket.display().to_string()])
            .env("LLAMA_API_KEY", &key)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // Our own LLAMA_ARG_* settings must not be overridden by stray env vars.
        for (k, _) in std::env::vars_os() {
            if k.to_string_lossy().starts_with("LLAMA_ARG_") {
                cmd.env_remove(k);
            }
        }
        cmd.current_dir(launch_dir(spec.workdir.as_deref(), bin));
        cmd.envs(spec.env.iter().map(|(k, v)| (k, v)));
        // Ollama's copy finds its libggml next to it.
        cmd.env("LD_LIBRARY_PATH", ld_library_path(&bin.parent().into_iter().collect::<Vec<_>>()));
        #[cfg(target_os = "linux")]
        unsafe {
            // Die with the app.
            cmd.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
        let mut child = cmd.spawn().with_context(|| format!("starting {}", bin.display()))?;
        let log: Arc<Mutex<VecDeque<String>>> = Default::default();
        let log_head: Arc<Mutex<Vec<String>>> = Default::default();
        let ctx_seen = Arc::new(Mutex::new(0u64));
        let offloaded: Arc<Mutex<Option<(u64, u64)>>> = Default::default();
        for pipe in [child.stdout.take().map(|p| Box::new(p) as Box<dyn tokio::io::AsyncRead + Unpin + Send>), child.stderr.take().map(|p| Box::new(p) as _)]
            .into_iter()
            .flatten()
        {
            let log = log.clone();
            let log_head = log_head.clone();
            let ctx_seen = ctx_seen.clone();
            let offloaded = offloaded.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(pipe).lines();
                while let Ok(Some(l)) = lines.next_line().await {
                    if let Some(n) = parse_ctx_line(&l) {
                        *ctx_seen.lock().unwrap() = n;
                    }
                    if let Some(o) = parse_offload_line(&l) {
                        *offloaded.lock().unwrap() = Some(o);
                    }
                    {
                        let mut h = log_head.lock().unwrap();
                        if h.len() < LOG_HEAD {
                            h.push(l);
                            continue;
                        }
                    }
                    let mut g = log.lock().unwrap();
                    if g.len() >= LOG_LINES {
                        g.pop_front();
                    }
                    g.push_back(l);
                }
            });
        }
        let http = reqwest::Client::builder()
            .unix_socket(socket.clone())
            .no_proxy()
            .connect_timeout(Duration::from_secs(2))
            .build()?;
        let server = Arc::new(Server {
            id: id.to_string(),
            spec: spec.clone(),
            bin: bin.to_path_buf(),
            pid: child.id(),
            child: tokio::sync::Mutex::new(child),
            socket,
            key,
            http,
            log,
            log_head,
            started: chrono::Utc::now(),
            last_used: Mutex::new(Instant::now()),
            command_line: spec.command_line(bin),
            ctx: Mutex::new(0),
            offloaded,
            completion: Default::default(),
        });
        if let Err(e) = server.wait_ready(Duration::from_secs(600)).await {
            server.kill().await;
            return Err(e);
        }
        let n = *ctx_seen.lock().unwrap();
        let n = if n > 0 { n } else { server.props().await.ok().and_then(|p| p["default_generation_settings"]["n_ctx"].as_u64()).unwrap_or(0) };
        *server.ctx.lock().unwrap() = n;
        Ok(server)
    }

    pub async fn unload(&self, id: &str) {
        let s = self.servers.lock().unwrap().remove(id);
        if let Some(s) = s {
            s.kill().await;
        }
    }

    /// Models running on a binary inside `dir` (or on that binary).
    pub fn loaded_on(&self, dir: &Path) -> Vec<String> {
        self.servers.lock().unwrap().values().filter(|s| s.bin.starts_with(dir)).map(|s| s.id.clone()).collect()
    }

    pub async fn unload_all(&self) {
        let ids: Vec<String> = self.servers.lock().unwrap().keys().cloned().collect();
        for id in ids {
            self.unload(&id).await;
        }
    }

    /// Stop servers idle longer than `keep`, and forget ones that died.
    pub async fn reap(&self, keep: Duration) -> Vec<String> {
        let all: Vec<Arc<Server>> = self.servers.lock().unwrap().values().cloned().collect();
        let mut gone = Vec::new();
        for s in all {
            let idle = s.last_used.lock().unwrap().elapsed();
            if idle > keep || !s.alive().await {
                gone.push(s.id.clone());
                self.unload(&s.id).await;
            }
        }
        gone
    }
}

/// "load_tensors: offloaded 37/37 layers to GPU"
fn parse_offload_line(l: &str) -> Option<(u64, u64)> {
    let rest = l.split("offloaded ").nth(1)?;
    let (frac, tail) = rest.split_once(' ')?;
    if !tail.starts_with("layers to GPU") {
        return None;
    }
    let (a, b) = frac.split_once('/')?;
    Some((a.parse().ok()?, b.parse().ok()?))
}

fn parse_ctx_line(l: &str) -> Option<u64> {
    // "llama_context: n_ctx         = 40960"
    let rest = l.split("n_ctx").nth(1)?;
    if !l.contains("llama_context") {
        return None;
    }
    let rest = rest.trim_start();
    let rest = rest.strip_prefix('=')?.trim();
    rest.split_whitespace().next()?.parse().ok()
}

/// Parse "keep loaded" strings like "30m", "2h", "90s", "0" (unload right away), "-1" (forever).
pub fn parse_keep(s: &str) -> Option<Duration> {
    let s = s.trim();
    if s.starts_with('-') {
        return None;
    }
    let (num, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let n: u64 = num.parse().ok()?;
    Some(Duration::from_secs(match unit {
        "" | "s" => n,
        "m" => n * 60,
        "h" => n * 3600,
        _ => return None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_search_skips_cwd_entries() {
        let p = std::ffi::OsString::from(":/usr/bin:.:bin::/opt/x/bin:");
        assert_eq!(absolute_dirs(&p), vec![PathBuf::from("/usr/bin"), PathBuf::from("/opt/x/bin")]);
    }

    #[test]
    fn launch_dir_is_never_the_inherited_cwd() {
        let tmp = std::env::temp_dir().join(format!("kestrel-launch-{}", std::process::id()));
        let bin_dir = tmp.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let bin = bin_dir.join("llama-server");
        std::fs::write(&bin, b"").unwrap();
        // No backends anywhere: the binary's own directory, not Kestrel's cwd.
        assert_eq!(launch_dir(None, &bin), bin_dir);
        // An explicit workdir wins.
        assert_eq!(launch_dir(Some(&tmp), &bin), tmp);
        // A relative workdir is ignored.
        assert_eq!(launch_dir(Some(Path::new("rel")), &bin), bin_dir);
        // A bare relative name that doesn't resolve falls back to /.
        assert_eq!(launch_dir(None, Path::new("no-such-llama-server-xyz")), PathBuf::from("/"));
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn ld_library_path_has_no_empty_entries() {
        let ld = ld_library_path(&[Path::new("/a"), Path::new(""), Path::new("rel")]);
        let s = ld.to_string_lossy();
        assert!(s.starts_with("/a"));
        assert!(!s.split(':').any(|e| e.is_empty() || !e.starts_with('/')), "{s}");
    }

    #[test]
    fn fit_output_parsing() {
        let (c, ngl, ot) = parse_fitted("noise\n-c 32768 -ngl 25 -ot \"blk\\.20\\.ffn_(up|down)_exps=CPU,blk\\.21\\.ffn_(up|down)_exps=CPU\"\n").unwrap();
        assert_eq!((c, ngl, ot.len()), (32768, 25, 2));
        let (g, h) = parse_print("CUDA0 9000 1200 300 \nHost 4000 0 20 \n");
        assert_eq!(g[0].name, "CUDA0");
        assert_eq!(g[0].total(), 10500 * MIB);
        assert_eq!(h.model, 4000 * MIB);
    }

    #[test]
    fn args_follow_fit_rules() {
        let auto = LoadSpec { model: "/m.gguf".into(), fit_target_mib: 1024, fit_ctx_min: 4096, ..Default::default() };
        let a = auto.server_args().join(" ");
        assert!(a.contains("--fit on") && !a.contains("-ngl") && !a.contains(" -c "), "{a}");
        let manual = LoadSpec { n_gpu_layers: Some(20), ..auto.clone() };
        let a = manual.server_args().join(" ");
        assert!(a.contains("--fit off") && a.contains("-ngl 20") && a.contains("-c 8192"), "{a}");
        let ctx = LoadSpec { ctx: Some(32768), kv_type: Some("q8_0".into()), spec_ngram: true, ..auto };
        let a = ctx.server_args().join(" ");
        assert!(a.contains("--fit on") && a.contains("-c 32768") && a.contains("-ctk q8_0") && a.contains("--spec-type ngram-mod"), "{a}");
    }

    #[test]
    fn sse_translation() {
        let mut s = SseState::default();
        let mut all = Vec::new();
        for l in [
            r#"data: {"id":"c1","choices":[{"delta":{"reasoning_content":"hm"}}]}"#,
            r#"data: {"id":"c1","choices":[{"delta":{"content":"Hi"}}]}"#,
            r#"data: {"id":"c1","choices":[{"delta":{"tool_calls":[{"index":0,"id":"t0","function":{"name":"read_file","arguments":"{\"pa"}}]}}]}"#,
            r#"data: {"id":"c1","choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"th\":\"a\"}"}}]}}]}"#,
            r#"data: {"id":"c1","choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
            r#"data: {"id":"c1","choices":[],"usage":{},"timings":{"cache_n":10,"prompt_n":5,"prompt_ms":50,"predicted_n":20,"predicted_ms":400}}"#,
            "data: [DONE]",
        ] {
            all.extend(s.feed(l).into_iter().map(Result::unwrap));
        }
        assert_eq!(all[0].message.as_ref().unwrap().thinking.as_deref(), Some("hm"));
        assert_eq!(all[0].completion_id.as_deref(), Some("c1"));
        assert_eq!(all[1].message.as_ref().unwrap().content, "Hi");
        let last = all.last().unwrap();
        assert!(last.done);
        assert_eq!(last.prompt_eval_count, Some(15));
        assert_eq!(last.prompt_eval_cached_count, Some(10));
        let tc = &last.message.as_ref().unwrap().tool_calls.as_ref().unwrap()[0];
        assert_eq!(tc.function.name, "read_file");
        assert_eq!(tc.function.arguments["path"], "a");
        assert_eq!(tc.id.as_deref(), Some("t0"));
    }

    #[test]
    fn request_mapping() {
        let mut opts = Map::new();
        opts.insert("temperature".into(), json!(0.5));
        opts.insert("num_ctx".into(), json!(9999));
        opts.insert("num_predict".into(), json!(100));
        let msgs = vec![
            Message::new("user", "hi"),
            Message {
                role: "assistant".into(),
                thinking: Some("need x".into()),
                tool_calls: Some(vec![ToolCall { id: None, function: ToolCallFunction { name: "x".into(), arguments: json!({"a": 1}) } }]),
                ..Default::default()
            },
            Message::new("tool", "result"),
        ];
        let req = ChatRequest { model: "m".into(), messages: msgs, tools: None, think: Some(json!(false)), options: opts, keep_alive: None, stream: true, tool_choice: None };
        let b = openai_request(&req);
        assert_eq!(b["messages"][1]["reasoning_content"], "need x");
        assert!(b["messages"][0].get("reasoning_content").is_none());
        assert!(b.get("tool_choice").is_none());
        let req2 = ChatRequest { tools: Some(vec![json!({})]), tool_choice: Some("none".into()), ..req.clone() };
        assert_eq!(openai_request(&req2)["tool_choice"], "none");
        assert_eq!(b["temperature"], 0.5);
        assert_eq!(b["max_tokens"], 100);
        assert!(b.get("num_ctx").is_none());
        assert_eq!(b["reasoning_effort"], "none");
        let id = b["messages"][1]["tool_calls"][0]["id"].as_str().unwrap();
        assert_eq!(b["messages"][2]["tool_call_id"], id);
        assert_eq!(b["messages"][1]["tool_calls"][0]["function"]["arguments"], r#"{"a":1}"#);
    }

    #[test]
    fn misc_parsers() {
        assert_eq!(parse_ctx_line("llama_context: n_ctx         = 40960"), Some(40960));
        assert_eq!(parse_ctx_line("something n_ctx = 5"), None);
        assert_eq!(parse_keep("30m"), Some(Duration::from_secs(1800)));
        assert_eq!(parse_keep("-1"), None);
    }
}
