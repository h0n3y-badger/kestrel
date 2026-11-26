//! Runs one assistant reply: streaming, safeguards, tool calls with approvals,
//! audit logging and persistence.

use crate::backend::{self, Chat, Embedder, LlamaCpp};
use crate::guard::{Budgets, RepetitionDetector, StopReason, ToolCallTracker, ToolCallVerdict};
use crate::llamacpp::Manager;
use crate::ollama::{ChatRequest, Message, Ollama, ShowResponse, ToolCall};
use crate::sandbox;
use crate::settings::{AppSettings, ChatTools, ModelSettings, PresetValue, Resolved, request_options, resolve_sampling, tool_allowed};
use crate::store::Store;
use crate::tools::{self, Gate, arg_bool, arg_i64, arg_str, policy::Policy};
use anyhow::{Context, Result};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TurnEvent {
    Start { round: u32, model: String },
    Thinking { text: String },
    Content { text: String },
    ToolCall { call_id: String, name: String, args: Value, needs_approval: bool },
    ToolResult { call_id: String, name: String, ok: bool, decision: String, output: String },
    MemoryLookup { call_id: String, kind: String, query: String, method: String, hits: Value },
    /// Search engines hit a captcha / bot check or rate limit and are benched.
    WebBlocked { engines: Vec<String>, message: String },
    Stopped { reason: StopReason, message: String },
    /// Something the user should know that isn't an error (shown inline).
    Notice { message: String },
    /// Transient progress ("Loading model…"); not stored.
    Status { message: String },
    Error { message: String },
    Done { stats: TurnStats },
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TurnStats {
    pub rounds: u32,
    pub tool_calls: u32,
    pub thinking_tokens: u64,
    pub answer_tokens: u64,
    pub prompt_tokens: u64,
    pub cached_prompt_tokens: u64,
    pub eval_tokens_per_s: f64,
    pub prompt_tokens_per_s: f64,
    pub ttft_ms: u64,
    pub wall_ms: u64,
    /// Speculative decoding (llama.cpp): draft tokens proposed and accepted.
    #[serde(default)]
    pub draft_tokens: u64,
    #[serde(default)]
    pub draft_accepted: u64,
    #[serde(default)]
    pub backend: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ApprovalRequest {
    pub id: String,
    pub chat_id: i64,
    pub tool: String,
    pub title: String,
    pub path: Option<String>,
    pub diff: Option<String>,
    pub command: Option<String>,
    pub details: String,
}

pub trait EventSink: Send + Sync {
    fn emit(&self, chat_id: i64, ev: TurnEvent);
}

pub trait Approver: Send + Sync {
    /// Ask the user about one action. `true` = approved for this call only.
    fn approve<'a>(&'a self, req: ApprovalRequest) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>>;
}

pub struct Engine {
    pub store: Arc<Store>,
    pub llama: LlamaCpp,
    pub web: crate::web::WebSlot,
    pub mcp: Arc<crate::mcp::Hub>,
}

struct Ctx<'a> {
    chat_id: i64,
    settings: &'a AppSettings,
    policy: &'a Policy,
    embedder: Embedder<'a>,
    sink: &'a dyn EventSink,
    approver: &'a dyn Approver,
    cancel: &'a CancellationToken,
    /// URL keys the model may fetch without asking (search results, user messages).
    seen_urls: std::sync::Mutex<std::collections::HashSet<String>>,
}

fn short(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { s.chars().take(n).collect::<String>() + "…" }
}

/// Settings that apply to a chat right now, with their sources.
pub struct Effective {
    pub model_settings: ModelSettings,
    pub resolved: Vec<Resolved>,
    pub system_prompt: String,
}

impl Engine {
    pub fn new(store: Arc<Store>) -> Self {
        Self { store, llama: LlamaCpp { mgr: Arc::new(Manager::new()) }, web: Default::default(), mcp: Default::default() }
    }

    pub fn is_llama(s: &AppSettings) -> bool {
        s.backend != backend::OLLAMA
    }

    /// Start (or reuse) the backend for `model` with its current settings.
    async fn chat_backend(&self, s: &AppSettings, model: &str) -> Result<Chat> {
        if Self::is_llama(s) {
            let ms = self.model_settings(model)?;
            Ok(Chat::Llama(self.llama.server(s, model, &ms).await?))
        } else {
            Ok(Chat::Ollama(Ollama::new(&s.ollama_host)))
        }
    }

    /// What the model supports ("tools", "thinking"); empty = unknown.
    async fn capabilities(&self, s: &AppSettings, model: &str) -> Vec<String> {
        if Self::is_llama(s) {
            backend::find_model(s, model).map(|m| backend::llama_capabilities(&m)).unwrap_or_default()
        } else {
            let show: ShowResponse = Ollama::new(&s.ollama_host).show(model, false).await.unwrap_or_default();
            show.capabilities
        }
    }

    pub fn app_settings(&self) -> Result<AppSettings> {
        self.store.get_setting("app")
    }

    pub fn model_settings(&self, model: &str) -> Result<ModelSettings> {
        Ok(self.store.model_settings(model)?.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default())
    }

    pub fn effective(&self, chat_id: i64) -> Result<Effective> {
        let chat = self.store.chat(chat_id)?.context("no such chat")?;
        let ms = self.model_settings(&chat.model)?;
        let preset: Option<PresetValue> = match chat.preset_id {
            Some(id) => self.store.preset(id)?.and_then(|p| serde_json::from_value(p.value).ok()),
            None => None,
        };
        let chat_over = serde_json::from_value(chat.overrides.clone()).unwrap_or_default();
        let resolved = resolve_sampling(&ms.sampling, preset.as_ref().map(|p| &p.sampling), &chat_over);
        let system_prompt = if !chat.system_prompt.is_empty() {
            chat.system_prompt.clone()
        } else if let Some(s) = preset.as_ref().and_then(|p| p.system_prompt.clone()).filter(|s| !s.is_empty()) {
            s
        } else {
            ms.system_prompt.clone().unwrap_or_default()
        };
        Ok(Effective { model_settings: ms, resolved, system_prompt })
    }

    /// Load the model with exactly the load options chats will use, so the first
    /// message doesn't trigger a reload.
    pub async fn preload(&self, model: &str) -> Result<()> {
        let s = self.app_settings()?;
        let ms = self.model_settings(model)?;
        if Self::is_llama(&s) {
            self.llama.server(&s, model, &ms).await.map(|_| ())
        } else {
            Ollama::new(&s.ollama_host).load(model, &ms.load_options(), json!(s.keep_alive)).await
        }
    }

    fn history(&self, chat_id: i64, system: &str) -> Result<Vec<Message>> {
        let mut msgs = Vec::new();
        if !system.is_empty() {
            msgs.push(Message::new("system", system));
        }
        for m in self.store.messages(chat_id)? {
            msgs.push(Message {
                role: m.role,
                content: m.content,
                // Earlier thinking is not sent back: models are trained without it.
                thinking: None,
                tool_calls: m.tool_calls.and_then(|v| serde_json::from_value(v).ok()),
                tool_name: m.tool_name,
            });
        }
        Ok(msgs)
    }

    /// Run one reply. `user_text = None` regenerates from the current history.
    pub async fn run_turn(
        &self,
        chat_id: i64,
        user_text: Option<&str>,
        sink: &dyn EventSink,
        approver: &dyn Approver,
        cancel: CancellationToken,
    ) -> Result<TurnStats> {
        let mut settings = self.app_settings()?;
        let chat = self.store.chat(chat_id)?.context("no such chat")?;
        // This chat's tool switches (from the chat screen) over the app settings.
        let chat_tools = ChatTools::from_overrides(&chat.overrides);
        chat_tools.apply(&mut settings);
        let eff = self.effective(chat_id)?;
        let ollama = Ollama::new(&settings.ollama_host);
        let policy = Policy::new(&settings.policy)?;
        let caps = self.capabilities(&settings, &chat.model).await;
        let has = |c: &str| caps.iter().any(|x| x == c);

        if let Some(text) = user_text {
            self.store.add_message(chat_id, "user", text, None, None, None, &json!({}))?;
            if self.store.messages(chat_id)?.len() == 1 && chat.title == "New chat" {
                let mut c = chat.clone();
                c.title = short(text.lines().next().unwrap_or(text).trim(), 60);
                self.store.update_chat(&c)?;
            }
        }
        self.store.touch_chat(chat_id)?;

        let (mut options, mut think) = request_options(&eff.model_settings, &eff.resolved);
        if !caps.is_empty() && !has("thinking") {
            think = None; // Ollama returns 400 for think on a non-thinking model
        }
        let mut tools = has("tools").then(|| tools::definitions(&settings));
        if let Some(t) = tools.as_mut()
            && settings.mcp_servers.iter().any(|s| s.enabled)
        {
            sink.emit(chat_id, TurnEvent::Status { message: "Connecting MCP servers…".into() });
            self.mcp.sync(&settings.mcp_servers, policy.home()).await;
            t.extend(self.mcp.definitions().await.into_iter().filter(|d| {
                let name = d["function"]["name"].as_str().unwrap_or_default();
                name.split_once("__").is_none_or(|(server, _)| chat_tools.mcp_on(server))
            }));
        }
        let tools = tools.filter(|t| !t.is_empty());
        if settings.tools_web && tools.is_some() {
            self.web.prewarm(&settings.web);
        }
        let seen_urls = {
            let msgs = self.store.messages(chat_id)?;
            let texts = msgs.iter().filter(|m| m.role == "user" || (m.role == "tool" && m.tool_name.as_deref() == Some("web_search"))).map(|m| m.content.as_str());
            std::sync::Mutex::new(crate::web::seen_set(texts))
        };
        let embedder = if Self::is_llama(&settings) {
            Embedder::Llama { backend: &self.llama, settings: &settings }
        } else {
            Embedder::Ollama(&ollama)
        };
        let ctx = Ctx { chat_id, settings: &settings, policy: &policy, embedder, sink, approver, cancel: &cancel, seen_urls };

        // Start the model (llama.cpp) before the clock starts; loading can take a while.
        let backend = if Self::is_llama(&settings) && self.llama.mgr.get(&chat.model).is_none() {
            sink.emit(chat_id, TurnEvent::Status { message: format!("Loading {}…", chat.model) });
            tokio::select! {
                b = self.chat_backend(&settings, &chat.model) => b,
                _ = cancel.cancelled() => Err(anyhow::anyhow!("cancelled while loading")),
            }
        } else {
            self.chat_backend(&settings, &chat.model).await
        };
        let backend = match backend {
            Ok(b) => b,
            Err(e) => {
                sink.emit(chat_id, TurnEvent::Error { message: format!("{e:#}") });
                return Err(e);
            }
        };
        let answer_on_budget = settings.thinking_budget_action == "answer" && matches!(backend, Chat::Llama(_));

        let b: &Budgets = &settings.budgets;
        let started = Instant::now();
        let mut deadline = tokio::time::Instant::now() + Duration::from_secs(b.wall_seconds.max(1));
        let mut stats = TurnStats { backend: if Self::is_llama(&settings) { "llama.cpp".into() } else { "ollama".into() }, ..Default::default() };
        let mut tracker = ToolCallTracker::default();
        let mut think_det = RepetitionDetector::new(settings.repetition.clone(), true);

        let mut last_reply: Option<i64> = None;
        let finish = |stats: &mut TurnStats, last_reply: Option<i64>| {
            stats.wall_ms = started.elapsed().as_millis() as u64;
            if let Some(id) = last_reply {
                let _ = self.store.merge_message_meta(id, &json!({"stats": stats}));
            }
            sink.emit(chat_id, TurnEvent::Done { stats: stats.clone() });
        };
        let mut round = 0;
        loop {
            round += 1;
            stats.rounds = round;
            sink.emit(chat_id, TurnEvent::Start { round, model: chat.model.clone() });
            let used = stats.thinking_tokens + stats.answer_tokens;
            if b.total_tokens > 0 {
                options.insert("num_predict".into(), json!(b.total_tokens.saturating_sub(used).max(1)));
            }
            let req = ChatRequest {
                model: chat.model.clone(),
                messages: self.history(chat_id, &eff.system_prompt)?,
                tools: tools.clone(),
                think: think.clone(),
                options: options.clone(),
                keep_alive: Some(json!(settings.keep_alive)),
                stream: true,
            };
            let mut answer_det = RepetitionDetector::new(settings.repetition.clone(), false);
            let (mut content, mut thinking) = (String::new(), String::new());
            let mut calls: Vec<ToolCall> = Vec::new();
            let mut stop: Option<StopReason> = None;
            let req_start = Instant::now();

            let stream = tokio::select! {
                s = backend.stream(&req) => s,
                _ = cancel.cancelled() => Err(anyhow::anyhow!("cancelled")),
            };
            let mut stream = match stream {
                Ok(s) => s,
                Err(e) if cancel.is_cancelled() => {
                    let _ = e;
                    stop = Some(StopReason::User);
                    Box::pin(futures_util::stream::empty())
                }
                Err(e) => {
                    sink.emit(chat_id, TurnEvent::Error { message: format!("{e:#}") });
                    return Err(e);
                }
            };
            let mut round_eval: Option<(u64, u64)> = None;
            let mut swallowed: Option<u64> = None;
            let mut completion_id: Option<String> = None;
            let mut asked_to_answer = false;
            let mut notices: Vec<String> = Vec::new();
            while stop.is_none() {
                let next = tokio::select! {
                    _ = cancel.cancelled() => { stop = Some(StopReason::User); break; }
                    _ = tokio::time::sleep_until(deadline) => { stop = Some(StopReason::Timeout { seconds: b.wall_seconds }); break; }
                    n = stream.next() => n,
                };
                let Some(chunk) = next else { break };
                let chunk = match chunk {
                    Ok(c) => c,
                    Err(e) => {
                        sink.emit(chat_id, TurnEvent::Error { message: format!("{e:#}") });
                        break;
                    }
                };
                if completion_id.is_none() {
                    completion_id = chunk.completion_id.clone();
                }
                if let Some(m) = &chunk.message {
                    if let Some(t) = m.thinking.as_deref().filter(|t| !t.is_empty()) {
                        if stats.ttft_ms == 0 {
                            stats.ttft_ms = req_start.elapsed().as_millis() as u64;
                        }
                        stats.thinking_tokens += 1;
                        thinking.push_str(t);
                        sink.emit(chat_id, TurnEvent::Thinking { text: t.to_string() });
                        if let Some(hit) = think_det.push(t) {
                            stop = Some(StopReason::Repetition { stream: "thinking", hit });
                        } else if b.thinking_tokens > 0 && stats.thinking_tokens >= b.thinking_tokens {
                            // llama.cpp can end the thinking block and let the model answer;
                            // if it keeps thinking anyway (grace of 256 tokens), stop as usual.
                            let id = completion_id.clone().filter(|_| answer_on_budget && !asked_to_answer);
                            let ended = match id {
                                Some(id) => backend.end_reasoning(&id).await.unwrap_or(false),
                                None => false,
                            };
                            if ended {
                                asked_to_answer = true;
                                let message = format!("Thinking budget ({} tokens) reached: asked the model to answer now.", b.thinking_tokens);
                                notices.push(message.clone());
                                sink.emit(chat_id, TurnEvent::Notice { message });
                            } else if !asked_to_answer || stats.thinking_tokens >= b.thinking_tokens + 256 {
                                stop = Some(StopReason::ThinkingBudget { limit: b.thinking_tokens });
                            }
                        }
                    }
                    if !m.content.is_empty() {
                        if stats.ttft_ms == 0 {
                            stats.ttft_ms = req_start.elapsed().as_millis() as u64;
                        }
                        stats.answer_tokens += 1;
                        content.push_str(&m.content);
                        sink.emit(chat_id, TurnEvent::Content { text: m.content.clone() });
                        if let Some(hit) = answer_det.push(&m.content) {
                            stop = Some(StopReason::Repetition { stream: "answer", hit });
                        }
                    }
                    if let Some(tc) = &m.tool_calls {
                        calls.extend(tc.iter().cloned());
                    }
                    if stop.is_none() && b.total_tokens > 0 && stats.thinking_tokens + stats.answer_tokens >= b.total_tokens {
                        stop = Some(StopReason::TotalBudget { limit: b.total_tokens });
                    }
                }
                if chunk.done {
                    stats.prompt_tokens += chunk.prompt_eval_count.unwrap_or(0);
                    stats.cached_prompt_tokens += chunk.prompt_eval_cached_count.unwrap_or(0);
                    let fresh = chunk.prompt_eval_count.unwrap_or(0).saturating_sub(chunk.prompt_eval_cached_count.unwrap_or(0));
                    if let Some(d) = chunk.prompt_eval_duration.filter(|d| *d > 0) {
                        stats.prompt_tokens_per_s = fresh as f64 / (d as f64 / 1e9);
                    }
                    round_eval = chunk.eval_count.zip(chunk.eval_duration);
                    stats.draft_tokens += chunk.draft_n.unwrap_or(0);
                    stats.draft_accepted += chunk.draft_accepted.unwrap_or(0);
                    if content.is_empty() && thinking.is_empty() && calls.is_empty() {
                        swallowed = chunk.eval_count.filter(|n| *n > 1);
                    }
                    if chunk.done_reason.as_deref() == Some("length") && b.total_tokens > 0 {
                        stop = Some(StopReason::TotalBudget { limit: b.total_tokens });
                    }
                }
            }
            drop(stream); // closes the connection: Ollama stops generating
            if let Some((n, d)) = round_eval.filter(|(n, d)| *n > 1 && *d > 0) {
                stats.eval_tokens_per_s = (n - 1) as f64 / (d as f64 / 1e9);
            }

            let mut meta = json!({"round": round});
            if let Some(n) = swallowed {
                let message = format!(
                    "The model generated {n} tokens that the backend did not return as text or a tool call \
                     (usually a malformed tool call). Try again, or turn tools off for this chat."
                );
                notices.push(message.clone());
                sink.emit(chat_id, TurnEvent::Notice { message });
            }
            if !notices.is_empty() {
                meta["notice"] = json!(notices.join("\n"));
            }
            if let Some(r) = &stop {
                meta["stop"] = json!({"reason": r, "message": r.message()});
            }
            let tc_value = (!calls.is_empty() && stop.is_none()).then(|| serde_json::to_value(&calls).unwrap());
            if !content.is_empty() || !thinking.is_empty() || tc_value.is_some() || stop.is_some() || swallowed.is_some() {
                last_reply = Some(self.store.add_message(
                    chat_id,
                    "assistant",
                    &content,
                    (!thinking.is_empty()).then_some(thinking.as_str()),
                    tc_value.as_ref(),
                    None,
                    &meta,
                )?);
            }
            if let Some(r) = stop {
                sink.emit(chat_id, TurnEvent::Stopped { message: r.message(), reason: r });
                finish(&mut stats, last_reply);
                return Ok(stats);
            }
            if calls.is_empty() {
                break;
            }

            for (i, call) in calls.iter().enumerate() {
                let name = call.function.name.clone();
                let args = call.function.arguments.clone();
                let call_id = call.id.clone().unwrap_or_else(|| format!("r{round}c{i}"));
                stats.tool_calls += 1;
                let verdict = tracker.check(&name, &args, b.tool_calls);
                if let ToolCallVerdict::Stop(r) = verdict {
                    self.store.audit(Some(chat_id), Some(&chat.model), &name, &args, "refused", false, &r.message())?;
                    let id = self.store.add_message(chat_id, "assistant", "", None, None, None, &json!({"stop": {"reason": r, "message": r.message()}}))?;
                    sink.emit(chat_id, TurnEvent::Stopped { message: r.message(), reason: r });
                    finish(&mut stats, Some(id));
                    return Ok(stats);
                }
                let allowed = tool_allowed(&settings, &chat_tools, &name);
                let asks = allowed && self.needs_approval(&ctx, &name, &args).await;
                sink.emit(chat_id, TurnEvent::ToolCall { call_id: call_id.clone(), name: name.clone(), args: args.clone(), needs_approval: asks });
                let (ok, decision, output) = if !allowed {
                    (false, "refused".to_string(), format!("error: the tool {name} is turned off in this chat; answer without it"))
                } else if matches!(verdict, ToolCallVerdict::Duplicate) {
                    (false, "refused".to_string(), "error: this exact call (same tool, same arguments) was already made in this reply; use its earlier result instead of repeating it".to_string())
                } else {
                    let wait_start = tokio::time::Instant::now();
                    let r = self.execute(&ctx, &call_id, &name, &args).await;
                    // Time spent waiting for the user doesn't count against the wall clock.
                    if asks {
                        deadline += wait_start.elapsed();
                    }
                    r
                };
                self.store.audit(Some(chat_id), Some(&chat.model), &name, &args, &decision, ok, &output)?;
                sink.emit(chat_id, TurnEvent::ToolResult { call_id, name: name.clone(), ok, decision: decision.clone(), output: short(&output, 4000) });
                self.store.add_message(chat_id, "tool", &output, None, None, Some(&name), &json!({"decision": decision, "ok": ok, "args": args}))?;
                if cancel.is_cancelled() {
                    sink.emit(chat_id, TurnEvent::Stopped { message: StopReason::User.message(), reason: StopReason::User });
                    finish(&mut stats, last_reply);
                    return Ok(stats);
                }
            }
        }
        finish(&mut stats, last_reply);
        Ok(stats)
    }

    async fn ask(&self, ctx: &Ctx<'_>, req: ApprovalRequest) -> bool {
        tokio::select! {
            ok = ctx.approver.approve(req) => ok,
            _ = ctx.cancel.cancelled() => false,
        }
    }

    /// Will this call stop for the user's approval?
    async fn needs_approval(&self, ctx: &Ctx<'_>, name: &str, args: &Value) -> bool {
        match name {
            "web_fetch" | "fetch_url" => match ctx.settings.web_fetch_approval.as_str() {
                "never" => false,
                "always" => true,
                _ => {
                    let url = arg_str(args, &["url", "link"]).unwrap_or_default();
                    let url = if url.contains("://") { url } else { format!("https://{url}") };
                    !ctx.seen_urls.lock().unwrap().contains(&crate::web::url_key(&url))
                }
            },
            _ if tools::gate(name) == Gate::Approve => true,
            _ => match self.mcp.resolve(name).await {
                Some((c, t)) => crate::mcp::needs_approval(c.config(), &t),
                None => false,
            },
        }
    }

    /// Run one tool call. Returns (ok, decision, output for the model).
    async fn execute(&self, ctx: &Ctx<'_>, call_id: &str, name: &str, args: &Value) -> (bool, String, String) {
        let cwd = tools::policy::expand_home(&ctx.settings.shell.cwd, ctx.policy.home());
        let res: Result<(String, String)> = async {
            match name {
                "list_dir" => {
                    let p = arg_str(args, &["path", "dir", "directory"]).unwrap_or_else(|| "~".into());
                    Ok(("auto".into(), tools::fs::list_dir(ctx.policy, &p, &cwd)?))
                }
                "read_file" => {
                    let p = arg_str(args, &["path", "file"]).context("missing path")?;
                    let off = arg_i64(args, "offset_line").unwrap_or(1).max(1) as usize;
                    let max = arg_i64(args, "max_lines").unwrap_or(0).max(0) as usize;
                    Ok(("auto".into(), tools::fs::read_file(ctx.policy, &p, &cwd, off, max)?))
                }
                "search_files" => {
                    let p = arg_str(args, &["path", "dir", "root"]).unwrap_or_else(|| "~".into());
                    let q = arg_str(args, &["query", "pattern"]).context("missing query")?;
                    let glob = arg_str(args, &["glob"]);
                    Ok(("auto".into(), tools::fs::search_files(ctx.policy, &p, &cwd, &q, arg_bool(args, "regex"), glob.as_deref())?))
                }
                "write_file" => {
                    let p = arg_str(args, &["path", "file"]).context("missing path")?;
                    let content = arg_str(args, &["content", "text"]).context("missing content")?;
                    let w = tools::fs::prepare_write(ctx.policy, &p, &cwd, &content)?;
                    let req = ApprovalRequest {
                        id: uuid::Uuid::new_v4().to_string(),
                        chat_id: ctx.chat_id,
                        tool: name.into(),
                        title: if w.existed { "Overwrite file?".into() } else { "Create file?".into() },
                        path: Some(w.path.display().to_string()),
                        diff: Some(w.diff.clone()),
                        command: None,
                        details: format!("{} bytes", content.len()),
                    };
                    if !self.ask(ctx, req).await {
                        return Ok(("denied".into(), "the user declined this write".into()));
                    }
                    Ok(("approved".into(), tools::fs::commit_write(ctx.policy, &w)?))
                }
                "run_shell" => {
                    let cmd = arg_str(args, &["command", "cmd"]).context("missing command")?;
                    sandbox::check_command(&cmd)?;
                    let s = &ctx.settings.shell;
                    let req = ApprovalRequest {
                        id: uuid::Uuid::new_v4().to_string(),
                        chat_id: ctx.chat_id,
                        tool: name.into(),
                        title: "Run this command?".into(),
                        path: None,
                        diff: None,
                        command: Some(cmd.clone()),
                        details: format!(
                            "Sandboxed: read-only filesystem, no network, private /tmp ({} MB), {} s limit, output capped at {} KB, in {}",
                            s.tmp_size_mb, s.timeout_secs, s.max_output_bytes / 1024, cwd.display()
                        ),
                    };
                    if !self.ask(ctx, req).await {
                        return Ok(("denied".into(), "the user declined to run this command".into()));
                    }
                    let out = sandbox::run(&cmd, ctx.policy, s).await?;
                    let mut text = format!("exit code: {}\n", out.exit_code.map(|c| c.to_string()).unwrap_or_else(|| "killed".into()));
                    if out.timed_out {
                        text.push_str(&format!("timed out after {} s\n", s.timeout_secs));
                    }
                    if !out.stdout.is_empty() {
                        text.push_str(&format!("stdout:\n{}\n", out.stdout));
                    }
                    if !out.stderr.is_empty() {
                        text.push_str(&format!("stderr:\n{}\n", out.stderr));
                    }
                    if out.truncated {
                        text.push_str("(output truncated)\n");
                    }
                    Ok(("approved".into(), text))
                }
                "search_memory" => {
                    let q = arg_str(args, &["query", "q"]).context("missing query")?;
                    let r = tools::memory::search(&self.store, &ctx.embedder,&ctx.settings.embedding_model, &q, 6).await?;
                    ctx.sink.emit(
                        ctx.chat_id,
                        TurnEvent::MemoryLookup { call_id: call_id.into(), kind: "search".into(), query: q.clone(), method: r.method.clone(), hits: json!(r.hits) },
                    );
                    let text = if r.hits.is_empty() {
                        "no matching notes".to_string()
                    } else {
                        r.hits.iter().map(|h| format!("[note {}] {} — {}", h.id, h.title, h.snippet)).collect::<Vec<_>>().join("\n")
                    };
                    Ok(("auto".into(), text))
                }
                "read_note" => {
                    let id = arg_i64(args, "id").context("missing id")?;
                    let n = self.store.note(id)?.with_context(|| format!("no note with id {id}"))?;
                    ctx.sink.emit(
                        ctx.chat_id,
                        TurnEvent::MemoryLookup { call_id: call_id.into(), kind: "read".into(), query: format!("note {id}"), method: "id".into(), hits: json!([{"id": n.id, "title": n.title}]) },
                    );
                    Ok(("auto".into(), format!("# {}\n\n{}", n.title, n.body)))
                }
                "create_note" | "update_note" => {
                    let body = arg_str(args, &["body", "content", "text"]).context("missing body")?;
                    let (old_title, old_body, id) = if name == "update_note" {
                        let id = arg_i64(args, "id").context("missing id")?;
                        let n = self.store.note(id)?.with_context(|| format!("no note with id {id}"))?;
                        (n.title, n.body, Some(id))
                    } else {
                        (String::new(), String::new(), None)
                    };
                    let title = arg_str(args, &["title"]).unwrap_or_else(|| old_title.clone());
                    anyhow::ensure!(!title.trim().is_empty(), "missing title");
                    let diff = tools::fs::unified_diff(&format!("# {old_title}\n\n{old_body}\n"), &format!("# {title}\n\n{body}\n"), "note");
                    let req = ApprovalRequest {
                        id: uuid::Uuid::new_v4().to_string(),
                        chat_id: ctx.chat_id,
                        tool: name.into(),
                        title: if id.is_some() { "Let the model edit this note?".into() } else { "Let the model save a note?".into() },
                        path: None,
                        diff: Some(diff),
                        command: None,
                        details: title.clone(),
                    };
                    if !self.ask(ctx, req).await {
                        return Ok(("denied".into(), "the user declined this note change".into()));
                    }
                    match id {
                        Some(id) => {
                            self.store.update_note(id, &title, &body)?;
                            Ok(("approved".into(), format!("note {id} updated")))
                        }
                        None => {
                            let id = self.store.create_note(&title, &body, "model")?;
                            Ok(("approved".into(), format!("saved as note {id}")))
                        }
                    }
                }
                "web_search" => {
                    anyhow::ensure!(ctx.settings.tools_web, "web search is turned off in settings");
                    let search = self.web.get(&ctx.settings.web)?;
                    let q = arg_str(args, &["query", "q"]).context("missing query")?;
                    let mut query = kestrel_search::Query::new(q);
                    query.page = arg_i64(args, "page").unwrap_or(1).clamp(1, 20) as u32;
                    query.max_results = arg_i64(args, "max_results").map(|n| n.clamp(1, 30) as usize);
                    query.engines = args.get("engines").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect());
                    let r = search.search(&query).await?;
                    // Freshly blocked engines (not ones already benched) pop up a dialog.
                    let fresh: Vec<String> = r.engines.iter().filter(|e| e.blocked && e.ms > 0).map(|e| e.engine.clone()).collect();
                    if !fresh.is_empty() {
                        let all_failed = r.engines.iter().all(|e| !e.ok);
                        ctx.sink.emit(
                            ctx.chat_id,
                            TurnEvent::WebBlocked {
                                engines: fresh.clone(),
                                message: format!(
                                    "{} showed a captcha or rate limit. Kestrel skips {} for {} minutes{}.",
                                    fresh.join(", "),
                                    if fresh.len() > 1 { "them" } else { "it" },
                                    ctx.settings.web.bench_secs / 60,
                                    if all_failed { "; no other engine answered" } else { " and uses the other engines" }
                                ),
                            },
                        );
                    }
                    {
                        let mut seen = ctx.seen_urls.lock().unwrap();
                        for h in &r.results {
                            seen.insert(crate::web::url_key(&h.url));
                        }
                    }
                    let text = kestrel_search::format_results(&r);
                    if r.results.is_empty() && r.engines.iter().all(|e| !e.ok) {
                        anyhow::bail!("{text}");
                    }
                    Ok(("auto".into(), text))
                }
                "web_fetch" | "fetch_url" => {
                    anyhow::ensure!(ctx.settings.tools_web, "web access is turned off in settings");
                    let search = self.web.get(&ctx.settings.web)?;
                    let url = arg_str(args, &["url", "link"]).context("missing url")?;
                    let mut decision = "auto";
                    if self.needs_approval(ctx, name, args).await {
                        let req = ApprovalRequest {
                            id: uuid::Uuid::new_v4().to_string(),
                            chat_id: ctx.chat_id,
                            tool: name.into(),
                            title: "Let the model open this web page?".into(),
                            path: Some(url.clone()),
                            diff: None,
                            command: None,
                            details: "This URL wasn't in a search result or one of your messages. Opening a URL the model wrote can send data to that site (in the address itself).".into(),
                        };
                        if !self.ask(ctx, req).await {
                            return Ok(("denied".into(), "the user declined to open this URL".into()));
                        }
                        decision = "approved";
                    }
                    let off = arg_i64(args, "offset").unwrap_or(0).max(0) as usize;
                    let max = arg_i64(args, "max_chars").map(|n| n.max(500) as usize);
                    let focus = arg_str(args, &["query", "prompt"]);
                    let p = search.fetch(&url, off, max, arg_bool(args, "links"), focus.as_deref()).await?;
                    {
                        let mut seen = ctx.seen_urls.lock().unwrap();
                        seen.insert(crate::web::url_key(&p.url));
                        for (_, l) in &p.links {
                            seen.insert(crate::web::url_key(l));
                        }
                    }
                    Ok((decision.into(), kestrel_search::format_page(&p)))
                }
                other => {
                    let Some((conn, tool)) = self.mcp.resolve(other).await else { anyhow::bail!("unknown tool {other}") };
                    let mut decision = "auto";
                    if crate::mcp::needs_approval(conn.config(), &tool) {
                        let req = ApprovalRequest {
                            id: uuid::Uuid::new_v4().to_string(),
                            chat_id: ctx.chat_id,
                            tool: other.into(),
                            title: format!("Run {} on MCP server {}?", tool.name, conn.config().name),
                            path: None,
                            diff: None,
                            command: Some(serde_json::to_string_pretty(args).unwrap_or_default()),
                            details: tool.description.chars().take(300).collect(),
                        };
                        if !self.ask(ctx, req).await {
                            return Ok(("denied".into(), "the user declined this tool call".into()));
                        }
                        decision = "approved";
                    }
                    let (is_err, text) = tokio::select! {
                        r = conn.call(&tool.name, args) => r?,
                        _ = ctx.cancel.cancelled() => anyhow::bail!("cancelled"),
                    };
                    if is_err {
                        anyhow::bail!("{text}");
                    }
                    Ok((decision.into(), text))
                }
            }
        }
        .await;
        match res {
            Ok((decision, out)) => {
                let ok = decision != "denied";
                (ok, decision, out)
            }
            Err(e) => (false, "refused".into(), format!("error: {e:#}")),
        }
    }
}

/// Paths as the UI shows them (home as ~).
pub fn display_path(p: &Path, home: &Path) -> String {
    match p.strip_prefix(home) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => p.display().to_string(),
    }
}
