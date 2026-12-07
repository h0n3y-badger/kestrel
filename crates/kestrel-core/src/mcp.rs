//! MCP client: Kestrel connects to MCP servers the user configures (stdio
//! processes or Streamable HTTP endpoints) and offers their tools to the model as
//! `<server>__<tool>`. Connections are opened lazily on the first turn that needs
//! them, kept open, and re-opened when the server's settings change.

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, oneshot};

pub const PROTOCOL_VERSION: &str = "2025-06-18";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct McpServerConfig {
    /// Short id, also the tool-name prefix: letters, digits, '-' and '_'.
    pub name: String,
    pub enabled: bool,
    /// "stdio" or "http".
    pub transport: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// Working directory for stdio servers ("" = home).
    pub cwd: String,
    pub url: String,
    /// Extra HTTP headers (e.g. Authorization).
    pub headers: BTreeMap<String, String>,
    /// "ask" (approve every call), "read_only" (auto for tools the server marks
    /// read-only, ask for the rest) or "auto" (never ask).
    pub approval: String,
    /// Tools not offered to the model.
    pub disabled_tools: Vec<String>,
}

impl Default for McpServerConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            enabled: true,
            transport: "stdio".into(),
            command: String::new(),
            args: Vec::new(),
            env: BTreeMap::new(),
            cwd: String::new(),
            url: String::new(),
            headers: BTreeMap::new(),
            approval: "ask".into(),
            disabled_tools: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub read_only: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ServerStatus {
    pub name: String,
    pub connected: bool,
    pub server_info: Value,
    pub tools: Vec<McpTool>,
    pub error: Option<String>,
    /// Last lines the server wrote to stderr (stdio servers).
    pub log: Vec<String>,
}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>;
/// Why a stdio server stopped answering (set before `pending` is cleared).
type Dead = Arc<std::sync::Mutex<Option<String>>>;

enum Transport {
    Stdio { stdin: Mutex<tokio::process::ChildStdin>, pending: Pending, dead: Dead, _child: Mutex<tokio::process::Child> },
    Http { client: reqwest::Client, url: String, headers: BTreeMap<String, String>, session: std::sync::Mutex<Option<String>> },
}

pub struct Conn {
    cfg: McpServerConfig,
    transport: Transport,
    next_id: AtomicU64,
    pub server_info: Value,
    pub tools: Vec<McpTool>,
    log: Arc<std::sync::Mutex<VecDeque<String>>>,
}

fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 32 && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') && !n.contains("__")
}

/// Model-facing tool name; providers allow [a-zA-Z0-9_-]{1,64}.
pub fn tool_name(server: &str, tool: &str) -> String {
    let t: String = tool.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    let mut n = format!("{server}__{t}");
    n.truncate(64);
    n
}

/// Largest single message (stdout line, SSE event or JSON body) a server may
/// send. A bigger one fails the server instead of growing memory without end.
pub const MAX_MESSAGE: usize = 8 << 20;

/// Inherited variables a stdio server gets; everything else (API keys,
/// tokens, SSH/GPG agent sockets, Kestrel's own settings) stays out. The
/// server's configured `env` is added on top.
fn inherited_env_ok(k: &str) -> bool {
    matches!(k, "PATH" | "HOME" | "USER" | "LOGNAME" | "SHELL" | "LANG" | "LANGUAGE" | "TERM" | "TMPDIR") || k.starts_with("LC_") || k.starts_with("XDG_")
}

fn stdio_env(inherited: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>, configured: &BTreeMap<String, String>) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    let mut out: Vec<_> = inherited.filter(|(k, _)| k.to_str().is_some_and(inherited_env_ok)).collect();
    out.extend(configured.iter().map(|(k, v)| (k.into(), v.into())));
    out
}

/// Read one line (without its '\n') into `buf`, at most `max` bytes. Returns
/// `None` at end of input, else whether the line was cut at `max` (the rest
/// stays unread).
async fn read_line_capped<R: tokio::io::AsyncBufRead + Unpin>(r: &mut R, buf: &mut Vec<u8>, max: usize) -> std::io::Result<Option<bool>> {
    buf.clear();
    let mut any = false;
    loop {
        let avail = r.fill_buf().await?;
        if avail.is_empty() {
            return Ok(any.then_some(false));
        }
        any = true;
        let nl = avail.iter().position(|&b| b == b'\n');
        let chunk = &avail[..nl.unwrap_or(avail.len())];
        let room = max - buf.len();
        if chunk.len() > room {
            buf.extend_from_slice(&chunk[..room]);
            r.consume(room);
            return Ok(Some(true));
        }
        buf.extend_from_slice(chunk);
        let used = nl.map_or(avail.len(), |i| i + 1);
        r.consume(used);
        if nl.is_some() {
            return Ok(Some(false));
        }
    }
}

/// A response body, refusing anything over `max` bytes.
async fn body_capped(resp: reqwest::Response, max: usize) -> Result<Vec<u8>> {
    use futures_util::StreamExt;
    if resp.content_length().is_some_and(|n| n > max as u64) {
        bail!("reply over {} MiB", max >> 20);
    }
    let mut out = Vec::new();
    let mut s = resp.bytes_stream();
    while let Some(c) = s.next().await {
        let c = c?;
        if out.len() + c.len() > max {
            bail!("reply over {} MiB", max >> 20);
        }
        out.extend_from_slice(&c);
    }
    Ok(out)
}

impl Conn {
    pub async fn connect(cfg: &McpServerConfig, home: &std::path::Path) -> Result<Arc<Conn>> {
        if !valid_name(&cfg.name) {
            bail!("server name {:?} must be 1-32 letters, digits, '-' or '_' (no \"__\")", cfg.name);
        }
        let log = Arc::new(std::sync::Mutex::new(VecDeque::new()));
        let transport = match cfg.transport.as_str() {
            "http" => {
                anyhow::ensure!(cfg.url.starts_with("http://") || cfg.url.starts_with("https://"), "HTTP servers need an http(s):// URL");
                Transport::Http {
                    // No redirects: reqwest would re-send the configured headers
                    // (API keys) to whatever host a redirect names.
                    client: reqwest::Client::builder().connect_timeout(Duration::from_secs(10)).redirect(reqwest::redirect::Policy::none()).build()?,
                    url: cfg.url.clone(),
                    headers: cfg.headers.clone(),
                    session: std::sync::Mutex::new(None),
                }
            }
            _ => {
                anyhow::ensure!(!cfg.command.trim().is_empty(), "no command set");
                let cmd = crate::tools::policy::expand_home(cfg.command.trim(), home);
                let cwd = if cfg.cwd.trim().is_empty() { home.to_path_buf() } else { crate::tools::policy::expand_home(cfg.cwd.trim(), home) };
                let mut c = tokio::process::Command::new(&cmd);
                // Only a small allowlist of the environment, plus the server's own
                // env: Kestrel's HF token, API keys and agent sockets stay out (set
                // a variable in the server's env to pass one).
                c.env_clear().envs(stdio_env(std::env::vars_os(), &cfg.env));
                c.args(&cfg.args).current_dir(&cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
                let mut child = c.spawn().with_context(|| format!("could not start {}", cmd.display()))?;
                let stdin = child.stdin.take().unwrap();
                let stdout = child.stdout.take().unwrap();
                let stderr = child.stderr.take().unwrap();
                let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
                let dead: Dead = Default::default();
                let lg = log.clone();
                tokio::spawn(async move {
                    let mut r = BufReader::new(stderr);
                    let mut buf = Vec::new();
                    // Long lines are split, so a chatty server can't grow this.
                    while let Ok(Some(_)) = read_line_capped(&mut r, &mut buf, 4096).await {
                        let mut g = lg.lock().unwrap();
                        g.push_back(String::from_utf8_lossy(&buf).chars().take(400).collect());
                        if g.len() > 40 {
                            g.pop_front();
                        }
                    }
                });
                let p = pending.clone();
                let d = dead.clone();
                tokio::spawn(async move {
                    let mut r = BufReader::new(stdout);
                    let mut buf = Vec::new();
                    loop {
                        match read_line_capped(&mut r, &mut buf, MAX_MESSAGE).await {
                            Ok(Some(false)) => {}
                            Ok(Some(true)) => {
                                *d.lock().unwrap() = Some(format!("the server sent a message over {} MiB", MAX_MESSAGE >> 20));
                                break;
                            }
                            Ok(None) | Err(_) => break,
                        }
                        let Ok(v) = serde_json::from_slice::<Value>(&buf) else { continue };
                        if let Some(id) = v.get("id").and_then(|i| i.as_u64())
                            && (v.get("result").is_some() || v.get("error").is_some())
                            && let Some(tx) = p.lock().await.remove(&id)
                        {
                            let _ = tx.send(v);
                        }
                        // Server requests (roots, sampling) and notifications are not supported / ignored.
                    }
                    d.lock().unwrap().get_or_insert_with(|| "the server exited".into());
                    p.lock().await.clear(); // wakes waiters with a closed channel
                });
                Transport::Stdio { stdin: Mutex::new(stdin), pending, dead, _child: Mutex::new(child) }
            }
        };
        let mut conn = Conn { cfg: cfg.clone(), transport, next_id: AtomicU64::new(1), server_info: Value::Null, tools: Vec::new(), log };
        let init = conn
            .request(
                "initialize",
                json!({"protocolVersion": PROTOCOL_VERSION, "capabilities": {}, "clientInfo": {"name": "kestrel", "version": env!("CARGO_PKG_VERSION")}}),
                Duration::from_secs(30),
            )
            .await
            .map_err(|e| conn.with_log(e))?;
        conn.server_info = init.get("serverInfo").cloned().unwrap_or(Value::Null);
        conn.notify("notifications/initialized", json!({})).await?;
        let mut cursor: Option<String> = None;
        loop {
            let params = match &cursor {
                Some(c) => json!({"cursor": c}),
                None => json!({}),
            };
            let r = conn.request("tools/list", params, Duration::from_secs(30)).await.map_err(|e| conn.with_log(e))?;
            for t in r["tools"].as_array().cloned().unwrap_or_default() {
                let Some(name) = t["name"].as_str() else { continue };
                conn.tools.push(McpTool {
                    name: name.to_string(),
                    description: t["description"].as_str().unwrap_or("").to_string(),
                    input_schema: t.get("inputSchema").cloned().unwrap_or(json!({"type": "object", "properties": {}})),
                    read_only: t["annotations"]["readOnlyHint"].as_bool().unwrap_or(false),
                });
            }
            cursor = r["nextCursor"].as_str().map(str::to_string);
            if cursor.is_none() || conn.tools.len() > 500 {
                break;
            }
        }
        Ok(Arc::new(conn))
    }

    fn with_log(&self, e: anyhow::Error) -> anyhow::Error {
        let log = self.log();
        if log.is_empty() { e } else { anyhow!("{e:#}\nserver log:\n{}", log.iter().rev().take(8).rev().cloned().collect::<Vec<_>>().join("\n")) }
    }

    pub fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().iter().cloned().collect()
    }

    async fn notify(&self, method: &str, params: Value) -> Result<()> {
        let msg = json!({"jsonrpc": "2.0", "method": method, "params": params});
        match &self.transport {
            Transport::Stdio { stdin, .. } => {
                let mut s = serde_json::to_string(&msg)?;
                s.push('\n');
                let mut w = stdin.lock().await;
                w.write_all(s.as_bytes()).await?;
                w.flush().await?;
            }
            Transport::Http { .. } => {
                let _ = self.http_post(&msg, None).await?;
            }
        }
        Ok(())
    }

    async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let reply = match &self.transport {
            Transport::Stdio { stdin, pending, dead, _child: child } => {
                let (tx, rx) = oneshot::channel();
                pending.lock().await.insert(id, tx);
                // Checked after inserting: the reader sets `dead` before clearing.
                let why = dead.lock().unwrap().clone();
                if let Some(why) = why {
                    pending.lock().await.remove(&id);
                    let _ = child.lock().await.start_kill();
                    bail!("{why}");
                }
                let mut s = serde_json::to_string(&msg)?;
                s.push('\n');
                {
                    let mut w = stdin.lock().await;
                    w.write_all(s.as_bytes()).await.context("server closed its input")?;
                    w.flush().await?;
                }
                match tokio::time::timeout(timeout, rx).await {
                    Ok(Ok(v)) => v,
                    Ok(Err(_)) => {
                        let why = dead.lock().unwrap().clone();
                        let _ = child.lock().await.start_kill();
                        bail!("{}", why.unwrap_or_else(|| "the server exited".into()))
                    }
                    Err(_) => {
                        pending.lock().await.remove(&id);
                        bail!("no answer to {method} within {} s", timeout.as_secs())
                    }
                }
            }
            Transport::Http { .. } => tokio::time::timeout(timeout, self.http_post(&msg, Some(id)))
                .await
                .map_err(|_| anyhow!("no answer to {method} within {} s", timeout.as_secs()))??
                .context("empty reply")?,
        };
        if let Some(e) = reply.get("error") {
            bail!("{} (code {})", e["message"].as_str().unwrap_or("error"), e["code"]);
        }
        Ok(reply.get("result").cloned().unwrap_or(Value::Null))
    }

    /// Streamable HTTP: POST one message; the reply is JSON or an SSE stream.
    async fn http_post(&self, msg: &Value, want: Option<u64>) -> Result<Option<Value>> {
        let Transport::Http { client, url, headers, session } = &self.transport else { unreachable!() };
        let mut req = client
            .post(url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", PROTOCOL_VERSION)
            .body(serde_json::to_vec(msg)?);
        for (k, v) in headers {
            req = req.header(k, v);
        }
        if let Some(s) = session.lock().unwrap().clone() {
            req = req.header("Mcp-Session-Id", s);
        }
        let resp = req.send().await?;
        if let Some(s) = resp.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()) {
            *session.lock().unwrap() = Some(s.to_string());
        }
        let status = resp.status();
        if status.as_u16() == 202 || want.is_none() {
            return Ok(None);
        }
        if status.is_redirection() {
            let to = resp.headers().get("location").and_then(|v| v.to_str().ok()).unwrap_or("?").to_string();
            bail!("HTTP {} redirect to {to}: not followed (set the final URL in the server's settings)", status.as_u16());
        }
        if !status.is_success() {
            let body = body_capped(resp, 64 << 10).await.unwrap_or_default();
            bail!("HTTP {}: {}", status.as_u16(), String::from_utf8_lossy(&body).chars().take(300).collect::<String>());
        }
        let ct = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        if ct.starts_with("text/event-stream") {
            use futures_util::StreamExt;
            let mut stream = resp.bytes_stream();
            let mut buf: Vec<u8> = Vec::new();
            // Bytes already searched for an event end (so big events stay linear).
            let mut scanned = 0usize;
            while let Some(chunk) = stream.next().await {
                buf.extend_from_slice(&chunk?);
                while let Some(end) = buf[scanned.saturating_sub(1)..].windows(2).position(|w| w == b"\n\n").map(|p| p + scanned.saturating_sub(1)) {
                    scanned = 0;
                    let event: Vec<u8> = buf.drain(..end + 2).collect();
                    let event = String::from_utf8_lossy(&event);
                    let data: String = event.lines().filter_map(|l| l.strip_prefix("data:")).map(str::trim_start).collect::<Vec<_>>().join("\n");
                    if let Ok(v) = serde_json::from_str::<Value>(&data)
                        && v.get("id").and_then(|i| i.as_u64()) == want
                    {
                        return Ok(Some(v));
                    }
                }
                // What's left is one unfinished event.
                scanned = buf.len();
                if buf.len() > MAX_MESSAGE {
                    bail!("event stream message over {} MiB", MAX_MESSAGE >> 20);
                }
            }
            bail!("event stream ended without a reply")
        } else {
            Ok(Some(serde_json::from_slice(&body_capped(resp, MAX_MESSAGE).await?)?))
        }
    }

    /// Call a tool; returns (is_error, text).
    pub async fn call(&self, tool: &str, args: &Value) -> Result<(bool, String)> {
        let r = self.request("tools/call", json!({"name": tool, "arguments": args}), Duration::from_secs(180)).await.map_err(|e| self.with_log(e))?;
        let mut parts = Vec::new();
        for c in r["content"].as_array().cloned().unwrap_or_default() {
            match c["type"].as_str() {
                Some("text") => parts.push(c["text"].as_str().unwrap_or("").to_string()),
                Some("resource") => parts.push(c["resource"]["text"].as_str().map(str::to_string).unwrap_or_else(|| format!("[resource {}]", c["resource"]["uri"]))),
                Some("resource_link") => parts.push(format!("[link {}]", c["uri"].as_str().unwrap_or(""))),
                Some(t) => parts.push(format!("[{t} content not shown]")),
                None => {}
            }
        }
        if parts.is_empty()
            && let Some(sc) = r.get("structuredContent")
        {
            parts.push(sc.to_string());
        }
        Ok((r["isError"].as_bool().unwrap_or(false), parts.join("\n")))
    }

    pub fn config(&self) -> &McpServerConfig {
        &self.cfg
    }
}

/// All live connections, keyed by server name.
#[derive(Default)]
pub struct Hub {
    conns: Mutex<HashMap<String, Arc<Conn>>>,
    errors: std::sync::Mutex<HashMap<String, String>>,
}

impl Hub {
    /// Connect enabled servers that aren't connected (or whose settings changed),
    /// drop removed or disabled ones. Servers connect in parallel; failures are
    /// remembered and shown in settings, not raised.
    pub async fn sync(&self, servers: &[McpServerConfig], home: &std::path::Path) {
        let mut conns = self.conns.lock().await;
        conns.retain(|name, c| servers.iter().any(|s| s.enabled && s.name == *name && s == c.config()));
        let todo: Vec<McpServerConfig> = servers.iter().filter(|s| s.enabled && !conns.contains_key(&s.name)).cloned().collect();
        let results = futures_util::future::join_all(todo.iter().map(|s| Conn::connect(s, home))).await;
        let mut errs = self.errors.lock().unwrap();
        errs.retain(|n, _| servers.iter().any(|s| s.enabled && s.name == *n));
        for (s, r) in todo.iter().zip(results) {
            match r {
                Ok(c) => {
                    errs.remove(&s.name);
                    conns.insert(s.name.clone(), c);
                }
                Err(e) => {
                    errs.insert(s.name.clone(), format!("{e:#}"));
                }
            }
        }
    }

    /// Drop a connection so the next sync reconnects it.
    pub async fn reset(&self, name: &str) {
        self.conns.lock().await.remove(name);
        self.errors.lock().unwrap().remove(name);
    }

    pub async fn status(&self, servers: &[McpServerConfig]) -> Vec<ServerStatus> {
        let conns = self.conns.lock().await;
        let errs = self.errors.lock().unwrap().clone();
        servers
            .iter()
            .map(|s| {
                let c = conns.get(&s.name);
                ServerStatus {
                    name: s.name.clone(),
                    connected: c.is_some(),
                    server_info: c.map(|c| c.server_info.clone()).unwrap_or(Value::Null),
                    tools: c.map(|c| c.tools.clone()).unwrap_or_default(),
                    error: errs.get(&s.name).cloned(),
                    log: c.map(|c| c.log()).unwrap_or_default(),
                }
            })
            .collect()
    }

    /// OpenAI-style function definitions for every enabled tool.
    pub async fn definitions(&self) -> Vec<Value> {
        let conns = self.conns.lock().await;
        let mut names: Vec<&String> = conns.keys().collect();
        names.sort();
        let mut out = Vec::new();
        for n in names {
            let c = &conns[n];
            for t in c.tools.iter().filter(|t| !c.cfg.disabled_tools.contains(&t.name)) {
                let desc = format!("[MCP server {n}] {}", t.description.chars().take(1000).collect::<String>());
                out.push(json!({"type": "function", "function": {"name": tool_name(n, &t.name), "description": desc, "parameters": t.input_schema}}));
            }
        }
        out
    }

    /// Find the connection and tool behind a model-facing name.
    pub async fn resolve(&self, model_name: &str) -> Option<(Arc<Conn>, McpTool)> {
        let (server, _) = model_name.split_once("__")?;
        let conns = self.conns.lock().await;
        let c = conns.get(server)?;
        let t = c.tools.iter().find(|t| tool_name(server, &t.name) == model_name && !c.cfg.disabled_tools.contains(&t.name))?.clone();
        Some((c.clone(), t))
    }
}

/// Does this call need the user's approval under the server's rule?
pub fn needs_approval(cfg: &McpServerConfig, tool: &McpTool) -> bool {
    match cfg.approval.as_str() {
        "auto" => false,
        "read_only" => !tool.read_only,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(tool_name("files", "read.file"), "files__read_file");
        assert!(valid_name("kestrel-search") && !valid_name("a__b") && !valid_name("has space") && !valid_name(""));
    }

    #[test]
    fn stdio_env_is_an_allowlist() {
        let vars = ["PATH", "HOME", "LANG", "LC_ALL", "XDG_RUNTIME_DIR", "HF_TOKEN", "OPENAI_API_KEY", "SSH_AUTH_SOCK", "AWS_SECRET_ACCESS_KEY", "LD_PRELOAD"]
            .map(|k| (std::ffi::OsString::from(k), std::ffi::OsString::from("v")));
        let mut conf = BTreeMap::new();
        conf.insert("MY_KEY".to_string(), "1".to_string());
        let env = stdio_env(vars.into_iter(), &conf);
        let keys: Vec<String> = env.iter().map(|(k, _)| k.to_string_lossy().into_owned()).collect();
        assert_eq!(keys, ["PATH", "HOME", "LANG", "LC_ALL", "XDG_RUNTIME_DIR", "MY_KEY"]);
    }

    fn stdio(script: &str, env: &[(&str, &str)]) -> McpServerConfig {
        McpServerConfig {
            name: "t".into(),
            command: "sh".into(),
            args: vec!["-c".into(), script.into()],
            env: env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn stdio_server_gets_only_allowed_env() {
        // Cargo sets CARGO_MANIFEST_DIR for the test process; it must not reach the server.
        assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
        let script = r#"read l; printf '{"jsonrpc":"2.0","id":1,"result":{"serverInfo":{"name":"%s|%s"}}}\n' "$KESTREL_T" "${CARGO_MANIFEST_DIR:-unset}"; read l; read l; printf '{"jsonrpc":"2.0","id":2,"result":{"tools":[]}}\n'; sleep 5"#;
        let home = std::env::temp_dir();
        let c = Conn::connect(&stdio(script, &[("KESTREL_T", "given")]), &home).await.unwrap();
        assert_eq!(c.server_info["name"], "given|unset");
    }

    #[tokio::test]
    async fn oversized_stdio_message_fails_the_server() {
        let script = "head -c 9000000 /dev/zero | tr '\\000' a; sleep 30";
        let t = std::time::Instant::now();
        let e = Conn::connect(&stdio(script, &[]), &std::env::temp_dir()).await.err().expect("must fail");
        assert!(format!("{e:#}").contains("over 8 MiB"), "{e:#}");
        assert!(t.elapsed() < Duration::from_secs(20));
    }

    /// HTTP server on 127.0.0.1 that answers every request with `reply` and
    /// counts the requests it got.
    async fn http_stub(reply: Vec<u8>) -> (String, Arc<AtomicU64>) {
        use tokio::io::AsyncReadExt;
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let hits = Arc::new(AtomicU64::new(0));
        let h = hits.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                h.fetch_add(1, Ordering::SeqCst);
                let reply = reply.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 65536];
                    let _ = s.read(&mut buf).await;
                    let _ = s.write_all(&reply).await;
                    let _ = s.shutdown().await;
                });
            }
        });
        (format!("http://{addr}/mcp"), hits)
    }

    fn http_cfg(url: &str) -> McpServerConfig {
        let mut headers = BTreeMap::new();
        headers.insert("X-API-Key".to_string(), "secret".to_string());
        McpServerConfig { name: "h".into(), transport: "http".into(), url: url.into(), headers, ..Default::default() }
    }

    #[tokio::test]
    async fn http_redirects_are_not_followed() {
        let (target, hits) = http_stub(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()).await;
        let (url, _) = http_stub(format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()).await;
        let e = Conn::connect(&http_cfg(&url), &std::env::temp_dir()).await.err().expect("must fail");
        assert!(format!("{e:#}").contains("not followed"), "{e:#}");
        assert_eq!(hits.load(Ordering::SeqCst), 0, "the API key went to the redirect target");
    }

    #[tokio::test]
    async fn oversized_http_replies_are_refused() {
        let big = MAX_MESSAGE + 10;
        let (url, _) = http_stub(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {big}\r\nConnection: close\r\n\r\n{{").into_bytes()).await;
        let e = Conn::connect(&http_cfg(&url), &std::env::temp_dir()).await.err().expect("must fail");
        assert!(format!("{e:#}").contains("over 8 MiB"), "{e:#}");
        // An event stream whose one event never ends.
        let mut sse = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: ".to_vec();
        sse.extend(std::iter::repeat_n(b'a', MAX_MESSAGE + 10));
        let (url, _) = http_stub(sse).await;
        let e = Conn::connect(&http_cfg(&url), &std::env::temp_dir()).await.err().expect("must fail");
        assert!(format!("{e:#}").contains("over 8 MiB"), "{e:#}");
    }
}
