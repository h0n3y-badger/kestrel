//! Runs one assistant reply: the harness (mode, assembled system prompt,
//! context fitting), streaming, safeguards, tool calls with approvals, audit
//! logging and persistence.

use crate::backend::{self, Chat, Embedder, LlamaCpp};
use crate::context::{self, Item, Ratios};
use crate::guard::{Budgets, RepetitionDetector, StopReason, ToolCallTracker, ToolCallVerdict, canonical_json};
use crate::harness::{self, ModeConfig, Section, Workspace, prompts};
use crate::llamacpp::Manager;
use crate::permissions::{self, Outcome, PermissionMode};
use crate::ollama::{ChatRequest, Message, Ollama, ShowResponse, ToolCall};
use crate::sandbox;
use crate::settings::{AppSettings, ChatTools, ModelSettings, PresetValue, Resolved, request_options, resolve_sampling, tool_allowed};
use crate::store::{Chat as StoredChat, Compaction, Store, StoredMessage};
use crate::tools::{self, Gate, arg_bool, arg_i64, arg_str, policy::Policy};
use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::future::Future;
use std::path::{Path, PathBuf};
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
    /// `reason`: why auto mode allowed, refused or asked about the call.
    ToolResult {
        call_id: String,
        name: String,
        ok: bool,
        decision: String,
        output: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    MemoryLookup { call_id: String, kind: String, query: String, method: String, hits: Value },
    /// Search engines hit a captcha / bot check or rate limit and are benched.
    WebBlocked { engines: Vec<String>, message: String },
    /// The model's checklist (update_plan), whole list each time.
    Plan { steps: Value },
    /// How full the context is for the request about to be sent (estimated tokens).
    Context { used: u64, limit: u64, elided: u32, compacted: bool },
    Stopped { reason: StopReason, message: String },
    /// Something the user should know that isn't an error (shown inline).
    Notice { message: String },
    /// Pentest mode recorded a finding or mapped a host: the panel should refresh.
    Pentest { kind: String },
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
    /// Tokens in the context after the last round (prompt + reply), and its size.
    #[serde(default)]
    pub ctx_used: u64,
    #[serde(default)]
    pub ctx_limit: u64,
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
    /// The basalt client, kept between calls so it remembers the context
    /// sizes it learned; replaced when the settings' URL or key change.
    pub basalt: std::sync::Mutex<Option<Arc<crate::basalt::Basalt>>>,
    /// The basalt server Kestrel runs itself (`basalt_managed`).
    pub basalt_srv: crate::basalt_server::Supervisor,
    pub web: crate::web::WebSlot,
    pub mcp: Arc<crate::mcp::Hub>,
    /// Per-chat bytes-per-token, calibrated from real prompt sizes.
    pub ratios: Ratios,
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
    /// Where relative paths and shell commands start (workspace, else the shell setting).
    cwd: PathBuf,
    /// Directory the shell may write in (code mode, allowlisted workspace).
    shell_writable: Option<PathBuf>,
    /// Who answers calls that would ask (normal = the user, auto = jess, unbound = yes),
    /// as it was when the reply started; `Engine::mode` re-reads it at each call.
    permissions: PermissionMode,
    /// A web page, search result or MCP result in the chat contained `<tool_call>`
    /// markup, so a call recovered from the model's text may be quoted from it.
    quoted_markup: std::sync::atomic::AtomicBool,
    /// Pentest engagement scope (inactive outside pentest mode). Gates the
    /// networked shell: out-of-scope commands always ask (see `pentest.rs`).
    pentest: crate::pentest::Scope,
    /// jess's view of where calls happen, and its per-reply state (taint, denies).
    jess_env: jess::Env,
    jess_session: std::sync::Mutex<jess::Session>,
    /// Calls that ask the user whatever the mode (salvaged from text after outside content).
    forced: std::sync::Mutex<std::collections::HashSet<String>>,
    /// The model's context size (0 = unknown).
    n_ctx: u64,
}

fn short(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { s.chars().take(n).collect::<String>() + "…" }
}

/// Settings that apply to a chat right now, with their sources.
pub struct Effective {
    pub model_settings: ModelSettings,
    pub resolved: Vec<Resolved>,
    /// The user's own system prompt (chat → preset → model), before the harness.
    pub system_prompt: String,
}

/// Everything about a chat that the harness derives before a request.
struct Setup {
    /// App settings with the mode's and the chat's tool switches and budgets applied.
    settings: AppSettings,
    chat_tools: ChatTools,
    mode: ModeConfig,
    workspace: Option<Workspace>,
    eff: Effective,
    caps: Vec<String>,
    tools: Option<Vec<Value>>,
    tool_names: Vec<String>,
    /// The chat's engagement scope (pentest mode); inactive otherwise.
    pentest: crate::pentest::Scope,
}

#[derive(Debug, Clone, Serialize)]
pub struct PromptPreview {
    pub mode: String,
    pub text: String,
    /// The system prompt's tokens (estimated).
    pub tokens_est: u64,
    /// The tool definitions' tokens (estimated); they are sent with every request too.
    pub tools_tokens_est: u64,
    pub sections: Vec<Section>,
    pub tools: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ContextInfo {
    /// Estimated tokens of the next request (system prompt, tools, history).
    pub used: u64,
    /// The context size; 0 = the model isn't loaded.
    pub limit: u64,
    pub compaction: Option<Compaction>,
    /// Share of the context at which auto-compact summarises; 0 = off.
    pub compact_at: f64,
}

/// The conversation as sent, and what the fitter knows about each stored message.
struct Built {
    msgs: Vec<Message>,
    items: Vec<Item>,
    /// Stored messages after the compaction point.
    stored: Vec<StoredMessage>,
}

/// One tool call on its way through approval and execution.
struct Call {
    call_id: String,
    name: String,
    args: Value,
    asks: bool,
    /// Decided without running (refused, duplicate, over the cap).
    pre: Option<(bool, String, String)>,
    /// Changes state (write, command, note): runs alone, never in a parallel batch
    /// (a command could otherwise race a file tool's checks).
    solo: bool,
}

impl Engine {
    pub fn new(store: Arc<Store>) -> Self {
        Self {
            store,
            llama: LlamaCpp { mgr: Arc::new(Manager::new()) },
            basalt: std::sync::Mutex::new(None),
            basalt_srv: Default::default(),
            web: Default::default(),
            mcp: Default::default(),
            ratios: Ratios::default(),
        }
    }

    /// The basalt client for `url`/`key`, created once and reused (it learns
    /// context sizes); replaced when they change (another server, a restart).
    fn basalt_client_for(&self, url: &str, key: &str) -> Arc<crate::basalt::Basalt> {
        let mut g = self.basalt.lock().unwrap();
        if g.as_ref().map_or(true, |b| b.url() != url.trim_end_matches('/') || b.key() != key) {
            *g = Some(Arc::new(crate::basalt::Basalt::new(url, key)));
        }
        g.as_ref().unwrap().clone()
    }

    /// The external server's client (Settings → Basalt server and key).
    fn basalt_external(&self, s: &AppSettings) -> Arc<crate::basalt::Basalt> {
        let url = if s.basalt_url.trim().is_empty() { crate::basalt::DEFAULT_URL } else { s.basalt_url.trim() };
        self.basalt_client_for(url, s.basalt_api_key.trim())
    }

    /// The basalt client, starting Kestrel's own server first when Kestrel runs
    /// it (`basalt_managed`): its config is written from the packs found and
    /// each one's settings, and a changed config restarts it (not mid-reply).
    pub async fn basalt(&self, s: &AppSettings) -> Result<Arc<crate::basalt::Basalt>> {
        if !s.basalt_managed {
            return Ok(self.basalt_external(s));
        }
        let install = crate::basalt_server::find_install(&s.basalt_dir).with_context(|| {
            if s.basalt_dir.trim().is_empty() {
                format!(
                    "basalt is not installed: run packaging/install-basalt.sh from Kestrel's source (it installs to ~/{}), or set its folder in Settings → Backend",
                    crate::basalt_server::INSTALL_DIR
                )
            } else {
                format!("no basalt runtime (bin/basalt and serve/) in {}", s.basalt_dir.trim())
            }
        })?;
        let packs = crate::basalt_server::scan_packs(s);
        if packs.is_empty() {
            bail!(
                "no .basalt models found in {} or the Hugging Face cache (hf download <repo> <file>.basalt)",
                backend::models_dir(s).display()
            );
        }
        let config = crate::basalt_server::config(&packs, |alias| self.model_settings(alias).unwrap_or_default(), s);
        let busy = self.basalt.lock().unwrap().as_ref().is_some_and(|b| b.busy());
        let r = self.basalt_srv.ensure(&install, &config, busy).await?;
        Ok(self.basalt_client_for(&r.url, &r.key))
    }

    /// The basalt client if its server is up, without starting one (polling,
    /// unload, answer now). External servers are always "up".
    pub fn basalt_running(&self, s: &AppSettings) -> Option<Arc<crate::basalt::Basalt>> {
        if !s.basalt_managed {
            return Some(self.basalt_external(s));
        }
        let r = self.basalt_srv.current()?;
        Some(self.basalt_client_for(&r.url, &r.key))
    }

    /// Stop Kestrel's own basalt server (backend switched, app closing).
    pub async fn stop_basalt(&self) {
        self.basalt_srv.stop().await;
    }

    /// Is the llama.cpp backend active (spawns `llama-server` per model)?
    /// Basalt is a separate running server, not spawned.
    pub fn is_llama(s: &AppSettings) -> bool {
        s.backend == backend::LLAMACPP
    }

    /// Start (or reuse) the backend for `model` with its current settings.
    async fn chat_backend(&self, s: &AppSettings, model: &str) -> Result<Chat> {
        if s.backend == backend::BASALT {
            // Basalt runs its own server; the client just points at it. The
            // model is loaded lazily by basalt on the first request (or ahead
            // of it by `preload`).
            let _ = model;
            Ok(Chat::Basalt(self.basalt(s).await?))
        } else if Self::is_llama(s) {
            let ms = self.model_settings(model)?;
            Ok(Chat::Llama(self.llama.server(s, model, &ms).await?))
        } else {
            Ok(Chat::Ollama(Ollama::new(&s.ollama_host)))
        }
    }

    /// What the model supports ("tools", "thinking"); empty = unknown.
    async fn capabilities(&self, s: &AppSettings, model: &str) -> Vec<String> {
        if s.backend == backend::BASALT {
            // Basalt's parsers handle tool calls for every model; thinking is
            // the dialect's effort tiers beyond the "none" switch.
            let models = match self.basalt(s).await {
                Ok(b) => b.models().await.unwrap_or_default(),
                Err(_) => Vec::new(),
            };
            let mut caps = vec!["tools".to_string()];
            if models.iter().find(|m| m.id == model).is_some_and(|m| m.thinking_values().is_some()) {
                caps.push("thinking".to_string());
            }
            caps
        } else if Self::is_llama(s) {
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
        if s.backend == backend::BASALT {
            // Basalt loads the model itself; ask it to load ahead of the first
            // message (it blocks until the weights are in, like the llama.cpp load).
            self.basalt(&s).await?.load(model).await
        } else if Self::is_llama(&s) {
            self.llama.server(&s, model, &ms).await.map(|_| ())
        } else {
            Ollama::new(&s.ollama_host).load(model, &ms.load_options(), json!(s.keep_alive)).await
        }
    }

    /// The chat's mode id as it applies right now.
    pub fn chat_mode_id(&self, chat_id: i64) -> Result<String> {
        let chat = self.store.chat(chat_id)?.context("no such chat")?;
        Ok(harness::chat_mode(&self.app_settings()?, &chat.overrides).id)
    }

    /// Mode, tool switches, workspace and tool definitions for a chat.
    /// `connect` = connect enabled MCP servers first (a real turn).
    async fn setup(&self, chat: &StoredChat, connect: Option<&dyn EventSink>) -> Result<Setup> {
        let app = self.app_settings()?;
        let (mut settings, chat_tools, mode) = harness::chat_settings(&app, &chat.overrides);
        let eff = self.effective(chat.id)?;
        settings.budgets = settings.budgets.for_model(&eff.model_settings.budgets);
        let policy = Policy::new(&settings.policy)?;
        let workspace = harness::chat_workspace(&policy, &chat.overrides);
        let caps = self.capabilities(&settings, &chat.model).await;
        let mut tools = caps.iter().any(|c| c == "tools").then(|| tools::definitions(&settings));
        // Pentest tools (record_finding, note_host) are offered only in pentest mode.
        if mode.id == harness::PENTEST
            && let Some(t) = tools.as_mut()
        {
            t.extend(tools::pentest_defs());
        }
        if let Some(t) = tools.as_mut()
            && settings.mcp_servers.iter().any(|s| s.enabled)
        {
            if let Some(sink) = connect {
                sink.emit(chat.id, TurnEvent::Status { message: "Connecting MCP servers…".into() });
                self.mcp.sync(&settings.mcp_servers, policy.home()).await;
            }
            let pentest_mode = mode.id == harness::PENTEST;
            t.extend(self.mcp.definitions().await.into_iter().filter(|d| {
                let name = d["function"]["name"].as_str().unwrap_or_default();
                match name.split_once("__") {
                    None => true,
                    // The recon server's tools are offered only in pentest mode.
                    Some((server, _)) => chat_tools.mcp_on(server) && (pentest_mode || server != crate::pentest::RECON_SERVER),
                }
            }));
        }
        let tools = tools.filter(|t| !t.is_empty());
        let tool_names = tools
            .iter()
            .flatten()
            .filter_map(|d| d["function"]["name"].as_str().map(str::to_string))
            .collect();
        let pentest = crate::pentest::Scope::from_overrides(
            mode.id == harness::PENTEST,
            chat.overrides.get("pentest").unwrap_or(&Value::Null),
        );
        Ok(Setup { settings, chat_tools, mode, workspace, eff, caps, tools, tool_names, pentest })
    }

    fn sections(&self, setup: &Setup, compaction: Option<&Compaction>) -> Result<Vec<Section>> {
        let h = &setup.settings.harness;
        let pinned = if h.enabled && h.pinned_notes { self.store.pinned_notes()? } else { Vec::new() };
        let home = dirs::home_dir().unwrap_or_default();
        Ok(harness::assemble(&harness::PromptInputs {
            settings: &setup.settings,
            mode: &setup.mode,
            tools: &setup.tool_names,
            workspace: setup.workspace.as_ref(),
            pinned: &pinned,
            compaction,
            user_prompt: &setup.eff.system_prompt,
            today: chrono::Local::now().date_naive(),
            home: &home,
            scope: Some(&setup.pentest),
        }))
    }

    /// The system prompt a chat's next reply would get, section by section.
    pub async fn preview_prompt(&self, chat_id: i64) -> Result<PromptPreview> {
        let chat = self.store.chat(chat_id)?.context("no such chat")?;
        let setup = self.setup(&chat, None).await?;
        let sections = self.sections(&setup, self.store.compaction(chat_id)?.as_ref())?;
        let text = harness::join(&sections);
        let bpt = self.ratios.get(chat_id);
        let tools_bytes = setup.tools.as_ref().map_or(0, |t| serde_json::to_string(t).map_or(0, |s| s.len()));
        Ok(PromptPreview {
            mode: setup.mode.id.clone(),
            tokens_est: context::tokens(text.len(), bpt),
            tools_tokens_est: context::tokens(tools_bytes, bpt),
            text,
            sections,
            tools: setup.tool_names,
        })
    }

    /// The context size of a chat's model, if known without loading it.
    fn known_ctx(&self, s: &AppSettings, model: &str, ms: &ModelSettings) -> u64 {
        if s.backend == backend::BASALT {
            // What the server says it runs (learned from /v1/models or /health);
            // the model's own setting is a fallback while that is unknown.
            let c = self.basalt.lock().unwrap().as_ref().map_or(0, |b| b.ctx_of(model));
            let own = if s.basalt_managed { Some(ms.num_ctx.filter(|c| *c > 0).unwrap_or(crate::basalt_server::DEFAULT_CTX)) } else { ms.num_ctx };
            if c > 0 { c } else { own.unwrap_or(0) }
        } else if Self::is_llama(s) {
            self.llama.mgr.get(model).map(|srv| *srv.ctx.lock().unwrap()).unwrap_or(0)
        } else {
            ms.num_ctx.unwrap_or(4096)
        }
    }

    fn backend_ctx(backend: &Chat, model: &str, ms: &ModelSettings) -> u64 {
        match backend {
            Chat::Llama(s) => *s.ctx.lock().unwrap(),
            Chat::Ollama(_) => ms.num_ctx.unwrap_or(4096),
            Chat::Basalt(b) => {
                let c = b.ctx_of(model);
                if c > 0 { c } else { ms.num_ctx.unwrap_or(0) }
            }
        }
    }

    /// How full a chat's context will be on its next request.
    pub async fn context_info(&self, chat_id: i64) -> Result<ContextInfo> {
        let chat = self.store.chat(chat_id)?.context("no such chat")?;
        let setup = self.setup(&chat, None).await?;
        let compaction = self.store.compaction(chat_id)?;
        let system = harness::join(&self.sections(&setup, compaction.as_ref())?);
        let built = self.build(chat_id, &system, compaction.as_ref())?;
        let bytes = context::request_bytes(&built.msgs, setup.tools.as_deref());
        Ok(ContextInfo {
            used: context::tokens(bytes, self.ratios.get(chat_id)),
            limit: self.known_ctx(&setup.settings, &chat.model, &setup.eff.model_settings),
            compaction,
            compact_at: { let c = &setup.settings.harness.context; if c.auto_compact { c.compact_share() } else { 0.0 } },
        })
    }

    /// The conversation as the model sees it: after the compaction point,
    /// elided tool results replaced, and thinking only on the current reply's
    /// earlier rounds (models are trained without older reasoning).
    fn build(&self, chat_id: i64, system: &str, compaction: Option<&Compaction>) -> Result<Built> {
        let stored = self.uncovered(chat_id, compaction)?;
        let last_user = stored.iter().rposition(|m| m.role == "user");
        let mut msgs = Vec::with_capacity(stored.len() + 1);
        if !system.is_empty() {
            msgs.push(Message::new("system", system));
        }
        let mut items = Vec::with_capacity(stored.len());
        for (i, m) in stored.iter().enumerate() {
            let current = last_user.is_some_and(|u| i > u);
            let elided = m.role == "tool" && m.meta.get("elided").and_then(Value::as_bool).unwrap_or(false);
            let msg = Message {
                role: m.role.clone(),
                content: if elided { prompts::ELIDED.to_string() } else { m.content.clone() },
                thinking: if m.role == "assistant" && current { m.thinking.clone().filter(|t| !t.is_empty()) } else { None },
                tool_calls: m.tool_calls.clone().and_then(|v| serde_json::from_value(v).ok()),
                tool_name: m.tool_name.clone(),
            };
            items.push(Item { id: m.id, is_tool: m.role == "tool" && !elided, bytes: context::request_bytes(std::slice::from_ref(&msg), None), current });
            msgs.push(msg);
        }
        Ok(Built { msgs, items, stored })
    }

    /// The messages the summary doesn't cover, plus the last user message when
    /// it does (a compaction inside a long reply covers the request itself, but
    /// the model keeps seeing it verbatim).
    fn uncovered(&self, chat_id: i64, compaction: Option<&Compaction>) -> Result<Vec<StoredMessage>> {
        let upto = compaction.map_or(0, |c| c.upto_message_id);
        let all = self.store.messages(chat_id)?;
        let last_user = all.iter().rposition(|m| m.role == "user");
        Ok(all.into_iter().enumerate().filter(|(i, m)| m.id > upto || Some(*i) == last_user).map(|(_, m)| m).collect())
    }

    /// Ask the model for a summary of `msgs` (and the previous summary). A
    /// transcript too big for one request is summarised in parts (each request
    /// sees only its own part), and the part summaries are merged.
    #[allow(clippy::too_many_arguments, clippy::single_range_in_vec_init)]
    async fn summarize(
        &self,
        backend: &Chat,
        model: &str,
        caps: &[String],
        n_ctx: u64,
        bpt: f64,
        previous: Option<&Compaction>,
        msgs: &[StoredMessage],
        split: bool,
        status: &(dyn Fn(String) + Sync),
    ) -> Result<String> {
        let out_tokens = 1200u64;
        let room = n_ctx.saturating_sub(out_tokens + 800).max(1024);
        let max_bytes = (room as f64 * bpt * 0.9) as usize;
        let prev = previous.map(|c| c.summary.as_str());
        let parts = if split { context::split_for_summary(prev, msgs, max_bytes, 8) } else { vec![0..msgs.len()] };
        if parts.len() == 1 {
            let transcript = context::transcript(prev, msgs, max_bytes);
            return self.summary_request(backend, model, caps, out_tokens, prompts::COMPACTION, &format!("{transcript}\n\n---\n{}", prompts::COMPACTION_REQUEST)).await;
        }
        let total = parts.len();
        let mut summaries = Vec::with_capacity(total);
        for (i, r) in parts.into_iter().enumerate() {
            status(format!("Summarizing earlier messages, part {} of {total}…", i + 1));
            let transcript = context::transcript(if i == 0 { prev } else { None }, &msgs[r], max_bytes);
            let ask = prompts::COMPACTION_PART_REQUEST.replace("{n}", &(i + 1).to_string()).replace("{total}", &total.to_string());
            summaries.push(self.summary_request(backend, model, caps, out_tokens, prompts::COMPACTION, &format!("{transcript}\n\n---\n{ask}")).await?);
        }
        status(format!("Combining the {total} summaries…"));
        let joined: String = summaries.iter().enumerate().map(|(i, s)| format!("# Part {} of {total}\n{}\n\n", i + 1, s.trim())).collect();
        match self.summary_request(backend, model, caps, 1600, prompts::COMPACTION_MERGE, &format!("{joined}---\n{}", prompts::COMPACTION_MERGE_REQUEST)).await {
            Ok(s) => Ok(s),
            // Better the parts side by side than no summary at all.
            Err(_) => Ok(joined.trim().to_string()),
        }
    }

    /// One summary request: no tools, thinking off, the reply text.
    async fn summary_request(&self, backend: &Chat, model: &str, caps: &[String], out_tokens: u64, system: &str, user: &str) -> Result<String> {
        let mut options = serde_json::Map::new();
        options.insert("temperature".into(), json!(0.3));
        options.insert("num_predict".into(), json!(out_tokens));
        let req = ChatRequest {
            model: model.to_string(),
            messages: vec![Message::new("system", system), Message::new("user", user)],
            tools: None,
            think: caps.iter().any(|c| c == "thinking").then(|| json!(false)),
            options,
            keep_alive: None,
            stream: true,
            tool_choice: None,
        };
        let mut stream = backend.stream(&req).await?;
        let mut text = String::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            if let Some(m) = &chunk.message {
                text.push_str(&m.content);
            }
            if chunk.done {
                break;
            }
        }
        let text = text.trim().to_string();
        anyhow::ensure!(!text.is_empty(), "the model returned an empty summary");
        Ok(text)
    }

    /// Summarise everything before the last two exchanges and store it.
    /// Summarise `stored[..n]` (the messages after the previous summary, see
    /// [`Self::uncovered`]) into a new summary that ends at message `point`.
    #[allow(clippy::too_many_arguments)]
    async fn compact_with(
        &self,
        chat_id: i64,
        model: &str,
        backend: &Chat,
        caps: &[String],
        n_ctx: u64,
        previous: Option<&Compaction>,
        stored: &[StoredMessage],
        (point, n): (i64, usize),
        split: bool,
        status: &(dyn Fn(String) + Sync),
    ) -> Result<Compaction> {
        let upto = previous.map_or(0, |c| c.upto_message_id);
        let summary = self.summarize(backend, model, caps, n_ctx, self.ratios.get(chat_id), previous, &stored[..n], split, status).await?;
        // The pinned user message may already be counted.
        let covered = previous.map_or(0, |c| c.messages_covered) + stored[..n].iter().filter(|m| m.id > upto).count() as i64;
        self.store.set_compaction(chat_id, point, &summary, covered)
    }

    /// Compact a chat now (the "Compact" button). Loads the model if needed.
    /// Summarises everything before the last two exchanges, or, when the last
    /// reply is big on its own, everything but its latest rounds.
    pub async fn compact_chat(&self, chat_id: i64) -> Result<Compaction> {
        let chat = self.store.chat(chat_id)?.context("no such chat")?;
        let setup = self.setup(&chat, None).await?;
        let backend = self.chat_backend(&setup.settings, &chat.model).await?;
        let n_ctx = Self::backend_ctx(&backend, &chat.model, &setup.eff.model_settings).max(4096);
        let previous = self.store.compaction(chat_id)?;
        let stored = self.uncovered(chat_id, previous.as_ref())?;
        let keep = (n_ctx as f64 * self.ratios.get(chat_id) / 4.0) as usize;
        let point = context::pick_compaction(&stored, keep).context("nothing to summarise yet: the last two exchanges always stay as they are")?;
        let split = setup.settings.harness.context.split_summaries;
        self.compact_with(chat_id, &chat.model, &backend, &setup.caps, n_ctx, previous.as_ref(), &stored, point, split, &|_| {}).await
    }

    /// Fit the next request into the context. With auto-compact, once the
    /// request would fill `compact_at` of the context, the model summarises
    /// what came before (between exchanges, or inside a reply that has grown
    /// too big on its own). Over the hard budget (context minus the reply
    /// reserve): drop old tool results, compact if that hasn't happened, then
    /// drop the current reply's older results. Everything dropped stays dropped
    /// (marked in the store), so later requests share the prefix.
    #[allow(clippy::too_many_arguments)]
    async fn fit(
        &self,
        chat_id: i64,
        model: &str,
        setup: &Setup,
        backend: &Chat,
        n_ctx: u64,
        system: &mut String,
        compaction: &mut Option<Compaction>,
        sink: &dyn EventSink,
        cancel: &CancellationToken,
    ) -> Result<(Built, u64, u32, bool)> {
        let bpt = self.ratios.get(chat_id);
        let tools = setup.tools.as_deref();
        let mut built = self.build(chat_id, system, compaction.as_ref())?;
        let mut total = context::request_bytes(&built.msgs, tools);
        let (mut elided, mut compacted) = (0u32, false);
        if n_ctx == 0 {
            return Ok((built, context::tokens(total, bpt), 0, false));
        }
        let cfg = &setup.settings.harness.context;
        let reserve = context::reserve(n_ctx, setup.settings.budgets.thinking_tokens);
        let budget = ((n_ctx - reserve) as f64 * bpt) as usize;
        let soft = if cfg.auto_compact { ((n_ctx as f64 * cfg.compact_share() * bpt) as usize).min(budget) } else { budget };
        let placeholder = prompts::ELIDED.len() + context::request_bytes(&[Message::new("tool", "")], None);
        let status = |message: String| sink.emit(chat_id, TurnEvent::Status { message });
        let mut tried = false;
        // 0: compact at the threshold; 1: drop earlier replies' results; 2: compact; 3: drop the current reply's older results.
        for step in 0..4 {
            if total <= if step == 0 { soft } else { budget } {
                if step == 0 {
                    continue;
                }
                break;
            }
            match step {
                1 | 3 => {
                    let (ids, _) = context::plan_elisions(&built.items, total, budget, step == 3, placeholder);
                    for id in &ids {
                        self.store.merge_message_meta(*id, &json!({"elided": true}))?;
                    }
                    elided += ids.len() as u32;
                }
                _ => {
                    if !cfg.auto_compact || tried {
                        continue;
                    }
                    // What stays verbatim should leave room to work before the next compaction.
                    let Some(point) = context::pick_compaction(&built.stored, soft / 3) else { continue };
                    let last_user = built.stored.iter().rposition(|m| m.role == "user");
                    let gain: usize = built.items[..point.1].iter().enumerate().filter(|(i, _)| Some(*i) != last_user).map(|(_, it)| it.bytes).sum();
                    // Only when it frees a worthwhile share: a summary costs a model call, and
                    // when the bulk is tool definitions or the newest results it wouldn't help.
                    if gain < total / 10 {
                        continue;
                    }
                    tried = true;
                    let in_reply = last_user.is_none_or(|u| u < point.1);
                    status(if in_reply { "Summarizing this reply's earlier steps to free up context…".into() } else { "Summarizing earlier messages to free up context…".into() });
                    let run = self.compact_with(chat_id, model, backend, &setup.caps, n_ctx, compaction.as_ref(), &built.stored, point, cfg.split_summaries, &status);
                    let res = tokio::select! {
                        r = run => r,
                        // Stopped: leave the chat as it was; the request after this sees the cancel.
                        _ = cancel.cancelled() => break,
                    };
                    match res {
                        Ok(c) => {
                            let pct = context::tokens(total, bpt) * 100 / n_ctx;
                            sink.emit(chat_id, TurnEvent::Notice {
                                message: if in_reply {
                                    format!("The context was {pct}% full: this reply's earlier steps (and everything before) were summarized. Your request and the latest steps stay as they are.")
                                } else {
                                    format!("The context was {pct}% full: earlier messages ({} so far) were summarized.", c.messages_covered)
                                },
                            });
                            *compaction = Some(c);
                            *system = harness::join(&self.sections(setup, compaction.as_ref())?);
                            compacted = true;
                        }
                        Err(e) => sink.emit(chat_id, TurnEvent::Notice { message: format!("Couldn't summarize earlier messages: {e:#}") }),
                    }
                }
            }
            built = self.build(chat_id, system, compaction.as_ref())?;
            total = context::request_bytes(&built.msgs, tools);
        }
        if total > budget {
            sink.emit(chat_id, TurnEvent::Notice {
                message: format!(
                    "This conversation is about {} tokens, more than fits next to a reply in the model's {n_ctx}-token context. \
                     Start a new chat, or give the model a larger context in its settings.",
                    context::tokens(total, bpt)
                ),
            });
        }
        Ok((built, context::tokens(total, bpt), elided, compacted))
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
        let chat = self.store.chat(chat_id)?.context("no such chat")?;
        if let Some(text) = user_text {
            self.store.add_message(chat_id, "user", text, None, None, None, &json!({}))?;
            if self.store.messages(chat_id)?.len() == 1 && chat.title == "New chat" {
                let mut c = chat.clone();
                c.title = short(text.lines().next().unwrap_or(text).trim(), 60);
                self.store.update_chat(&c)?;
            }
        }
        self.store.touch_chat(chat_id)?;

        let setup = self.setup(&chat, Some(sink)).await?;
        let settings = &setup.settings;
        let ollama = Ollama::new(&settings.ollama_host);
        let policy = Policy::new(&settings.policy)?;
        let has = |c: &str| setup.caps.iter().any(|x| x == c);

        let (mut options, mut think) = request_options(&setup.eff.model_settings, &setup.eff.resolved);
        if !setup.caps.is_empty() && !has("thinking") {
            think = None; // Ollama returns 400 for think on a non-thinking model
        }
        let tools = setup.tools.clone();
        if settings.tools_web && tools.is_some() {
            self.web.prewarm(&settings.web);
        }
        let (seen_urls, outside_content, quoted_markup) = {
            let msgs = self.store.messages(chat_id)?;
            let texts = msgs.iter().filter(|m| m.role == "user" || (m.role == "tool" && m.tool_name.as_deref() == Some("web_search"))).map(|m| m.content.as_str());
            // Web pages and MCP results from earlier replies are still in the context.
            let outside: Vec<&str> =
                msgs.iter().filter(|m| m.role == "tool" && m.tool_name.as_deref().is_some_and(taints)).map(|m| m.content.as_str()).collect();
            let markup = outside.iter().any(|t| has_call_markup(t));
            (std::sync::Mutex::new(crate::web::seen_set(texts)), !outside.is_empty(), markup)
        };
        // Basalt has no embeddings endpoint of its own; memory search goes
        // through Ollama (and fails if none is running).
        let embedder = if Self::is_llama(settings) {
            Embedder::Llama { backend: &self.llama, settings }
        } else {
            Embedder::Ollama(&ollama)
        };
        let cwd = match &setup.workspace {
            Some(w) => w.path.clone(),
            None => tools::policy::expand_home(&settings.shell.cwd, policy.home()),
        };
        let shell_writable = setup.workspace.as_ref().filter(|w| setup.mode.shell_writable && w.writable).map(|w| w.path.clone());

        // Start the model (llama.cpp) before the clock starts; loading can take a while.
        let backend = if Self::is_llama(settings) && self.llama.mgr.get(&chat.model).is_none() {
            sink.emit(chat_id, TurnEvent::Status { message: format!("Loading {}…", chat.model) });
            tokio::select! {
                b = self.chat_backend(settings, &chat.model) => b,
                _ = cancel.cancelled() => Err(anyhow::anyhow!("cancelled while loading")),
            }
        } else {
            self.chat_backend(settings, &chat.model).await
        };
        let backend = match backend {
            Ok(b) => b,
            Err(e) => {
                sink.emit(chat_id, TurnEvent::Error { message: format!("{e:#}") });
                return Err(e);
            }
        };
        let is_llama_backend = matches!(backend, Chat::Llama(_));
        let is_basalt_backend = matches!(backend, Chat::Basalt(_));
        // Ollama loads inside the first request: say so until the first token.
        let mut ollama_cold = !is_llama_backend
            && settings.backend == backend::OLLAMA
            && ollama.ps().await.map(|ps| !ps.iter().any(|p| p.name == chat.model)).unwrap_or(false);
        // Basalt loads the model inside the first request too; the check also
        // learns the context sizes for the fitter.
        let mut basalt_cold = if let Chat::Basalt(b) = &backend {
            b.models()
                .await
                .map(|ms| !ms.iter().any(|m| m.id == chat.model && m.status.value == "loaded"))
                .unwrap_or(false)
        } else {
            false
        };
        // Load it now, before the reply's clock starts (a cold load can take
        // longer than the time limit), and learn the context it runs with.
        if let (Chat::Basalt(b), true) = (&backend, basalt_cold) {
            sink.emit(chat_id, TurnEvent::Status { message: format!("Loading {}…", chat.model) });
            let loaded = tokio::select! {
                r = b.load(&chat.model) => r,
                _ = cancel.cancelled() => Err(anyhow::anyhow!("cancelled while loading")),
            };
            if let Err(e) = loaded {
                sink.emit(chat_id, TurnEvent::Error { message: format!("{e:#}") });
                return Err(e);
            }
            let _ = b.models().await;
            basalt_cold = false;
        }
        let answer_on_budget = settings.thinking_budget_action == "answer" && (is_llama_backend || is_basalt_backend);
        let n_ctx = Self::backend_ctx(&backend, &chat.model, &setup.eff.model_settings);
        let permissions = permissions::chat_mode(&settings.permission_mode, &chat.overrides);
        let jess_env = permissions::env(policy.home(), setup.workspace.as_ref().map(|w| w.path.clone()), &cwd);
        let mut jess_session = jess::Session::new();
        if outside_content {
            jess_session.taint();
        }
        let jess_session = std::sync::Mutex::new(jess_session);
        let ctx = Ctx {
            chat_id,
            settings,
            policy: &policy,
            embedder,
            sink,
            approver,
            cancel: &cancel,
            seen_urls,
            cwd,
            shell_writable,
            n_ctx,
            permissions,
            pentest: setup.pentest.clone(),
            quoted_markup: quoted_markup.into(),
            jess_env,
            jess_session,
            forced: Default::default(),
        };
        let mut compaction = self.store.compaction(chat_id)?;
        let mut system = harness::join(&self.sections(&setup, compaction.as_ref())?);

        let b: &Budgets = &settings.budgets;
        let started = Instant::now();
        // wall_seconds 0 = no time limit (the deadline branch below is off).
        let mut deadline = tokio::time::Instant::now() + Duration::from_secs(b.wall_seconds);
        let mut stats = TurnStats {
            backend: match settings.backend.as_str() {
                backend::LLAMACPP => "llama.cpp".into(),
                backend::BASALT => "basalt".into(),
                _ => "ollama".into(),
            },
            ctx_limit: n_ctx,
            ..Default::default()
        };
        let mut tracker = ToolCallTracker::default();
        // Outputs of this reply's read-only calls, for a call that is made again.
        let mut earlier: std::collections::HashMap<String, String> = Default::default();
        // Tools that succeeded in this reply (for the research source check).
        let mut used_tools: std::collections::HashSet<String> = Default::default();
        let mut think_det = RepetitionDetector::new(settings.repetition.clone(), true);
        // After the tool-call cap: one more round in which the model must answer.
        let mut final_round = false;
        // A round that ended with neither an answer nor a call gets one nudge per reply.
        let mut nudged = false;
        let mut nudge_now: Option<&'static str> = None;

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
            let (built, est, elided, compacted) =
                self.fit(chat_id, &chat.model, &setup, &backend, n_ctx, &mut system, &mut compaction, sink, &cancel).await?;
            sink.emit(chat_id, TurnEvent::Context { used: est, limit: n_ctx, elided, compacted });
            let mut msgs = built.msgs;
            if let Some(nudge) = nudge_now.take() {
                // Only in this request; not stored, not shown.
                msgs.push(Message::new("user", nudge));
            }
            let req_bytes = context::request_bytes(&msgs, tools.as_deref());
            let (round_tools, tool_choice) = match (&tools, final_round) {
                (Some(t), true) if is_llama_backend || is_basalt_backend => (Some(t.clone()), Some("none".to_string())),
                (_, true) => (None, None),
                (t, false) => (t.clone(), None),
            };
            let req = ChatRequest {
                model: chat.model.clone(),
                messages: msgs,
                tools: round_tools,
                think: think.clone(),
                options: options.clone(),
                keep_alive: Some(json!(settings.keep_alive)),
                stream: true,
                tool_choice,
            };
            let mut answer_det = RepetitionDetector::new(settings.repetition.clone(), false);
            let (mut content, mut thinking) = (String::new(), String::new());
            let mut calls: Vec<ToolCall> = Vec::new();
            let mut stop: Option<StopReason> = None;
            let req_start = Instant::now();

            if std::mem::take(&mut ollama_cold) || std::mem::take(&mut basalt_cold) {
                sink.emit(chat_id, TurnEvent::Status { message: format!("Loading {}…", chat.model) });
            }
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
            // The thinking budget is per thinking block: each round starts a new one.
            let mut block_thinking: u64 = 0;
            let mut notices: Vec<String> = Vec::new();
            while stop.is_none() {
                let next = tokio::select! {
                    _ = cancel.cancelled() => { stop = Some(StopReason::User); break; }
                    _ = tokio::time::sleep_until(deadline), if b.wall_seconds > 0 => { stop = Some(StopReason::Timeout { seconds: b.wall_seconds }); break; }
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
                        block_thinking += 1;
                        thinking.push_str(t);
                        sink.emit(chat_id, TurnEvent::Thinking { text: t.to_string() });
                        if let Some(hit) = think_det.push(t) {
                            stop = Some(StopReason::Repetition { stream: "thinking", hit });
                        } else if b.thinking_tokens > 0 && block_thinking >= b.thinking_tokens {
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
                            } else if !asked_to_answer || block_thinking >= b.thinking_tokens + 256 {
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
                    let prompt = chunk.prompt_eval_count.unwrap_or(0);
                    stats.prompt_tokens += prompt;
                    stats.cached_prompt_tokens += chunk.prompt_eval_cached_count.unwrap_or(0);
                    let fresh = prompt.saturating_sub(chunk.prompt_eval_cached_count.unwrap_or(0));
                    if let Some(d) = chunk.prompt_eval_duration.filter(|d| *d > 0) {
                        stats.prompt_tokens_per_s = fresh as f64 / (d as f64 / 1e9);
                    }
                    self.ratios.observe(chat_id, req_bytes, prompt);
                    stats.ctx_used = prompt + chunk.eval_count.unwrap_or(0);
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
            drop(stream); // closes the connection: the backend stops generating
            if let Some((n, d)) = round_eval.filter(|(n, d)| *n > 1 && *d > 0) {
                stats.eval_tokens_per_s = (n - 1) as f64 / (d as f64 / 1e9);
            }

            if final_round {
                // Tools are off in the last round; whatever it tried to call is dropped,
                // including a call typed out as text ("<tool_call>{…}").
                calls.clear();
                if let Some(i) = content.find("<tool_call>") {
                    content.truncate(i);
                    notices.push("The model tried to call another tool after its tool calls ran out; that part was left out.".into());
                }
            }
            let mut salvaged = false;
            if !final_round && calls.is_empty() && tools.is_some() && stop.is_none() {
                // Calls the template parser missed: typed into the answer as text, or
                // (Qwen3 does this) written inside the thinking before the reply ended.
                let (found, rest) = salvage_tool_calls(&content);
                if !found.is_empty() {
                    calls = found;
                    content = rest;
                    salvaged = true;
                } else if content.trim().is_empty() {
                    calls = salvage_tool_calls(&thinking).0;
                    salvaged = !calls.is_empty();
                }
            }
            let mut meta = json!({"round": round});
            if salvaged {
                meta["salvaged_calls"] = json!(true);
            }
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
            let silent = content.trim().is_empty() && (round > 1 || !thinking.trim().is_empty());
            // Research: an answer from snippets alone, or citations without URLs.
            let sources_gap = (setup.mode.verify_sources && !content.trim().is_empty())
                .then(|| {
                    if used_tools.contains("web_search") && !used_tools.contains("web_fetch") && !used_tools.contains("fetch_url") {
                        Some(prompts::NUDGE_READ)
                    } else if used_tools.contains("web_fetch") && !content.contains("http") {
                        Some(prompts::NUDGE_SOURCES)
                    } else {
                        None
                    }
                })
                .flatten();
            if calls.is_empty() && !final_round && !nudged && tools.is_some() && (silent || announces_action(&content) || sources_gap.is_some()) {
                // Stopped without acting: after thinking or tool rounds with no reply
                // at all, after announcing a step ("Let me read the file.") without
                // the call, or (research) with unread or unlisted sources. Asked once
                // per reply to go on.
                nudged = true;
                nudge_now = Some(if silent { prompts::NUDGE } else { sources_gap.unwrap_or(prompts::NUDGE_ANNOUNCED) });
                continue;
            }
            if calls.is_empty() || final_round {
                break;
            }

            // Decide every call first (in order: the duplicate and cap checks count
            // calls), then run them: approval-free calls in parallel batches.
            let mut prepared: Vec<Call> = Vec::with_capacity(calls.len());
            for (i, call) in calls.iter().enumerate() {
                let name = call.function.name.clone();
                let args = call.function.arguments.clone();
                let call_id = call.id.clone().unwrap_or_else(|| format!("r{round}c{i}"));
                stats.tool_calls += 1;
                let verdict = tracker.check(&name, &args, b.tool_calls);
                let allowed = tool_allowed(settings, &setup.chat_tools, &name);
                let refuse = |msg: &str| Some((false, "refused".to_string(), msg.to_string()));
                let pre = match verdict {
                    ToolCallVerdict::Stop(r) => {
                        if !final_round {
                            final_round = true;
                            let message = format!("{}; the model was asked to answer with what it has.", r.message().trim_start_matches("stopped: "));
                            sink.emit(chat_id, TurnEvent::Notice { message });
                        }
                        refuse(if matches!(r, StopReason::RepeatedToolCall { .. }) { prompts::REPEATED_CALL } else { prompts::TOOL_CAP_REACHED })
                    }
                    _ if !allowed => refuse(&format!("error: the tool {name} is turned off in this chat; answer without it")),
                    // A read-only call made again gets its result again (the model may
                    // have lost track of which parallel result was which); anything else
                    // is refused.
                    ToolCallVerdict::Duplicate => match earlier.get(&call_key(&name, &args)) {
                        Some(prev) if tools::gate(&name) == Gate::Auto => Some((true, "auto".to_string(), format!("{}\n{prev}", prompts::DUPLICATE_RESENT))),
                        _ => refuse(prompts::DUPLICATE_CALL),
                    },
                    ToolCallVerdict::Run => None,
                };
                // A call recovered from the reply's text or thinking may be quoted from
                // outside content (a page saying <tool_call>…): once such content is in
                // the chat, anything but a local read asks the user, in every mode.
                let forced = pre.is_none()
                    && salvaged
                    && !local_read(&name)
                    && ctx.quoted_markup.load(std::sync::atomic::Ordering::Relaxed);
                if forced {
                    ctx.forced.lock().unwrap().insert(call_id.clone());
                }
                let asks = pre.is_none() && (forced || self.needs_approval(&ctx, &name, &args).await);
                sink.emit(chat_id, TurnEvent::ToolCall { call_id: call_id.clone(), name: name.clone(), args: args.clone(), needs_approval: asks });
                let solo = tools::gate(&name) == Gate::Approve;
                prepared.push(Call { call_id, name, args, asks, pre, solo });
            }
            let parallel = settings.harness.parallel_tools;
            let mut i = 0;
            while i < prepared.len() {
                let mut j = i + 1;
                let alone = |c: &Call| c.asks || c.solo;
                if parallel && !alone(&prepared[i]) {
                    while j < prepared.len() && !alone(&prepared[j]) {
                        j += 1;
                    }
                }
                let batch = &prepared[i..j];
                let results = futures_util::future::join_all(batch.iter().map(|c| self.run_call(&ctx, &chat.model, c))).await;
                for (c, (output, meta, waited)) in batch.iter().zip(results) {
                    // Time spent waiting for the user doesn't count against the wall clock.
                    deadline += waited;
                    self.store.add_message(chat_id, "tool", &output, None, None, Some(&c.name), &meta)?;
                    if meta["ok"] == true && c.pre.is_none() {
                        used_tools.insert(c.name.clone());
                    }
                    if meta["decision"] == "auto" && meta["ok"] == true && c.pre.is_none() {
                        earlier.insert(call_key(&c.name, &c.args), output.clone());
                    }
                    // An approved action (write, command, note change) can change what
                    // any call returns: running the tests again after an edit is no repeat.
                    if meta["decision"].as_str().is_some_and(permissions::is_approved) && meta["ok"] == true {
                        tracker.changed_by(&c.name, &c.args);
                        earlier.clear();
                    }
                }
                if cancel.is_cancelled() {
                    sink.emit(chat_id, TurnEvent::Stopped { message: StopReason::User.message(), reason: StopReason::User });
                    finish(&mut stats, last_reply);
                    return Ok(stats);
                }
                i = j;
            }
        }
        finish(&mut stats, last_reply);
        Ok(stats)
    }

    /// Execute (or apply the decision for) one call, log it, cap its output for
    /// the context and tell the UI. Returns (output for the model, stored meta,
    /// time spent waiting for the user's approval).
    async fn run_call(&self, ctx: &Ctx<'_>, model: &str, c: &Call) -> (String, Value, Duration) {
        let started = Instant::now();
        let (ok, decision, output, reason) = match &c.pre {
            Some((ok, d, out)) => (*ok, d.clone(), out.clone(), None),
            None => self.execute(ctx, &c.call_id, &c.name, &c.args).await,
        };
        if c.pre.is_none() && taints(&c.name) {
            ctx.jess_session.lock().unwrap().taint();
            if has_call_markup(&output) {
                ctx.quoted_markup.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
        let waited = if c.asks { started.elapsed() } else { Duration::ZERO };
        // The audit log keeps a bounded copy (an MCP server or command could return megabytes).
        let _ = self.store.audit(Some(ctx.chat_id), Some(model), &c.name, &c.args, &decision, ok, &short(&output, 64 * 1024));
        let cap = self.tool_cap_bytes(ctx);
        let (output, cut) = context::cap_tool_output(&c.name, &output, cap);
        let mut meta = json!({"decision": decision, "ok": ok, "args": c.args});
        if let Some((shown, total)) = cut {
            meta["truncated"] = json!({"shown": shown, "total": total});
        }
        if let Some(r) = &reason {
            meta["reason"] = json!(r);
        }
        ctx.sink.emit(
            ctx.chat_id,
            TurnEvent::ToolResult { call_id: c.call_id.clone(), name: c.name.clone(), ok, decision, output: short(&output, 4000), reason },
        );
        (output, meta, waited)
    }

    /// Largest tool result (bytes) that goes into the context.
    fn tool_cap_bytes(&self, ctx: &Ctx<'_>) -> usize {
        if ctx.n_ctx == 0 {
            return 24_000;
        }
        let share = ctx.settings.harness.context.tool_result_share.clamp(0.05, 0.9);
        ((ctx.n_ctx as f64 * share * self.ratios.get(ctx.chat_id)) as usize).max(2000)
    }

    async fn ask(&self, ctx: &Ctx<'_>, req: ApprovalRequest) -> bool {
        tokio::select! {
            ok = ctx.approver.approve(req) => ok,
            _ = ctx.cancel.cancelled() => false,
        }
    }

    /// The chat's permission mode now: the user can switch it while a reply runs
    /// (say, at an approval dialog), and the switch applies from the next call on,
    /// in either direction. Falls back to the mode the reply started with.
    fn mode(&self, ctx: &Ctx<'_>) -> PermissionMode {
        match (self.store.chat(ctx.chat_id), self.app_settings()) {
            (Ok(Some(chat)), Ok(s)) => permissions::chat_mode(&s.permission_mode, &chat.overrides),
            _ => ctx.permissions,
        }
    }

    /// Will this call stop for the user's approval, in the chat's permission mode?
    /// (A guess before the round runs; `permit` decides when the call runs.)
    async fn needs_approval(&self, ctx: &Ctx<'_>, name: &str, args: &Value) -> bool {
        if !self.would_ask(ctx, name, args).await {
            return false;
        }
        let mode = self.mode(ctx);
        if mode == PermissionMode::Normal {
            return true;
        }
        let exists = name == "write_file"
            && arg_str(args, &["path", "file"]).is_some_and(|p| {
                let p = tools::policy::expand_home(&p, ctx.policy.home());
                ctx.cwd.join(p).exists()
            });
        let action = self.jess_action(ctx, name, args, exists).await;
        permissions::preview(mode, &action, &ctx.jess_env, &ctx.jess_session.lock().unwrap())
    }

    /// The call as jess sees it.
    async fn jess_action(&self, ctx: &Ctx<'_>, name: &str, args: &Value, exists: bool) -> jess::Action {
        let seen = matches!(name, "web_fetch" | "fetch_url") && !self.unlisted_url(ctx, args);
        let mcp = match name.contains("__") {
            true => self.mcp.resolve(name).await.map(|(c, t)| (c.config().name.clone(), t.name.clone(), t.read_only)),
            false => None,
        };
        permissions::action(name, args, seen, mcp.as_ref().map(|(s, t, ro)| (s.as_str(), t.as_str(), *ro)), exists)
    }

    /// A web_fetch URL that wasn't in a search result, a fetched page's links or a user message.
    fn unlisted_url(&self, ctx: &Ctx<'_>, args: &Value) -> bool {
        let url = arg_str(args, &["url", "link"]).unwrap_or_default();
        let url = if url.contains("://") { url } else { format!("https://{url}") };
        !ctx.seen_urls.lock().unwrap().contains(&crate::web::seen_key(&url))
    }

    /// A call that would ask: ask the user, or let the chat's permission mode
    /// answer. `Ok((decision, reason))` = go ahead; `Err((decision, output for
    /// the model))` = it doesn't run. `no` is what the model hears when the user
    /// declines.
    async fn permit(
        &self,
        ctx: &Ctx<'_>,
        action: &jess::Action,
        mut req: ApprovalRequest,
        no: &str,
        forced: bool,
        floor: bool,
    ) -> std::result::Result<(String, Option<String>), (String, String)> {
        // forced: the user answers whatever the mode. floor: the user set this to
        // always ask (web_fetch "always", an MCP server on "ask"): auto mode may
        // refuse it, never allow it.
        let mode = if forced { PermissionMode::Normal } else { self.mode(ctx) };
        let mut outcome = {
            let mut session = ctx.jess_session.lock().unwrap();
            permissions::decide(mode, action, &ctx.jess_env, &mut session)
        };
        if forced {
            outcome = Outcome::Ask { reason: Some("this call was recovered from the model's text, and a web page or MCP result in this chat contains tool-call markup; it may be quoted from that content".into()) };
        } else if floor && mode == PermissionMode::Auto
            && let Outcome::Run { reason, .. } = &outcome
        {
            outcome = Outcome::Ask { reason: Some(format!("{reason}; asking anyway because your settings say to always ask for this")) };
        }
        match outcome {
            Outcome::Run { decision, reason } => Ok((decision.into(), (decision == "allowed").then_some(reason))),
            Outcome::Block { reason } => Err(("blocked".into(), format!("error: auto mode refused this without asking the user: {reason}.{}", prompts::BLOCKED_SUFFIX))),
            Outcome::Ask { reason } => {
                if let Some(r) = &reason {
                    req.details = if req.details.is_empty() { format!("Auto mode asks: {r}") } else { format!("{}\n\nAuto mode asks: {r}", req.details) };
                }
                if self.ask(ctx, req).await { Ok(("approved".into(), reason)) } else { Err(("denied".into(), declined(no))) }
            }
        }
    }

    /// Would this call ask in normal mode (the tool's gate, web_fetch_approval, the MCP server's rule)?
    async fn would_ask(&self, ctx: &Ctx<'_>, name: &str, args: &Value) -> bool {
        match name {
            "web_fetch" | "fetch_url" => match ctx.settings.web_fetch_approval.as_str() {
                "never" => false,
                "always" => true,
                _ => self.unlisted_url(ctx, args),
            },
            _ if tools::gate(name) == Gate::Approve => true,
            _ => match self.mcp.resolve(name).await {
                Some((c, t)) => crate::mcp::needs_approval(c.config(), &t),
                None => false,
            },
        }
    }

    fn approval(ctx: &Ctx<'_>, tool: &str, title: impl Into<String>) -> ApprovalRequest {
        ApprovalRequest {
            id: uuid::Uuid::new_v4().to_string(),
            chat_id: ctx.chat_id,
            tool: tool.into(),
            title: title.into(),
            path: None,
            diff: None,
            command: None,
            details: String::new(),
        }
    }

    /// Run one tool call. Returns (ok, decision, output for the model, why the
    /// permission mode decided as it did).
    async fn execute(&self, ctx: &Ctx<'_>, call_id: &str, name: &str, args: &Value) -> (bool, String, String, Option<String>) {
        let cwd = &ctx.cwd;
        let mut why: Option<String> = None;
        let forced = ctx.forced.lock().unwrap().contains(call_id);
        // The gate for calls that would ask: `gate!(action, request, what the model hears if declined)`
        // returns the decision, or returns from the call when it doesn't run.
        macro_rules! gate {
            ($action:expr, $req:expr, $no:expr) => {
                gate!($action, $req, $no, false)
            };
            ($action:expr, $req:expr, $no:expr, $floor:expr) => {
                match self.permit(ctx, &$action, $req, $no, forced, $floor).await {
                    Ok((decision, reason)) => {
                        why = reason;
                        decision
                    }
                    Err((decision, reason)) => return Ok((decision, reason)),
                }
            };
        }
        let res: Result<(String, String)> = async {
            match name {
                "list_dir" => {
                    let p = arg_str(args, &["path", "dir", "directory"]).unwrap_or_else(|| ".".into());
                    Ok(("auto".into(), tools::fs::list_dir(ctx.policy, &p, cwd)?))
                }
                "read_file" => {
                    let p = arg_str(args, &["path", "file"]).context("missing path")?;
                    let off = arg_i64(args, "offset_line").unwrap_or(1).max(1) as usize;
                    let max = arg_i64(args, "max_lines").unwrap_or(0).max(0) as usize;
                    Ok(("auto".into(), tools::fs::read_file(ctx.policy, &p, cwd, off, max)?))
                }
                "search_files" => {
                    let p = arg_str(args, &["path", "dir", "root"]).unwrap_or_else(|| ".".into());
                    let q = arg_str(args, &["query", "pattern"]).context("missing query")?;
                    let glob = arg_str(args, &["glob"]);
                    Ok(("auto".into(), tools::fs::search_files(ctx.policy, &p, cwd, &q, arg_bool(args, "regex"), glob.as_deref())?))
                }
                "find_files" => {
                    let p = arg_str(args, &["path", "dir", "root"]).unwrap_or_else(|| ".".into());
                    let pat = arg_str(args, &["pattern", "glob", "name", "query"]).context("missing pattern")?;
                    Ok(("auto".into(), tools::find::find_files(ctx.policy, &p, cwd, &pat)?))
                }
                "write_file" | "edit_file" => {
                    let p = arg_str(args, &["path", "file"]).context("missing path")?;
                    let w = if name == "write_file" {
                        let content = arg_str(args, &["content", "text"]).context("missing content")?;
                        tools::fs::prepare_write(ctx.policy, &p, cwd, &content)?
                    } else {
                        let old = arg_str(args, &["old_text", "old_string", "old", "search"]).context("missing old_text")?;
                        let new = arg_str(args, &["new_text", "new_string", "new", "replace"]).context("missing new_text")?;
                        tools::edit::prepare_edit(ctx.policy, &p, cwd, &old, &new, arg_bool(args, "replace_all"))?
                    };
                    let title = match (name, w.existed) {
                        ("edit_file", _) => "Edit this file?",
                        (_, true) => "Overwrite file?",
                        _ => "Create file?",
                    };
                    let req = ApprovalRequest {
                        path: Some(w.path.display().to_string()),
                        diff: Some(w.diff.clone()),
                        details: format!("{} bytes", w.new_content.len()),
                        ..Self::approval(ctx, name, title)
                    };
                    // jess judges where the write really goes (a symlinked name could
                    // otherwise pass for an ordinary file), not the name the model wrote.
                    let mut action = self.jess_action(ctx, name, args, w.existed).await;
                    if let jess::Action::WriteFile { path, .. } | jess::Action::EditFile { path, .. } = &mut action {
                        *path = w.path.display().to_string();
                    }
                    let decision = gate!(action, req, "the user declined this change");
                    let done = tools::fs::commit_write(ctx.policy, &w)?;
                    Ok((decision, write_summary(name, &done, &w.diff)))
                }
                "run_shell" => {
                    let cmd = arg_str(args, &["command", "cmd"]).context("missing command")?;
                    sandbox::check_command(&cmd)?;
                    let s = &ctx.settings.shell;
                    let net = ctx.pentest.active;
                    let files = match &ctx.shell_writable {
                        Some(w) => format!("read-only filesystem except {} (writable)", display_path(w, ctx.policy.home())),
                        None => "read-only filesystem".into(),
                    };
                    let netline = if net { "network ON (pentest)" } else { "no network" };
                    let details = format!(
                        "Sandboxed: {files}; home hidden except toolchains and this folder, denylisted secrets masked, repositories read-only; {netline}, private /tmp ({} MB), {} s limit, output capped at {} KB, in {}",
                        s.tmp_size_mb,
                        s.timeout_secs,
                        s.max_output_bytes / 1024,
                        display_path(cwd, ctx.policy.home())
                    );
                    // Scope gate (pentest, scoping on): a command that names an
                    // out-of-scope host always stops for the user, whatever the
                    // permission mode. In-scope / no target follow the normal path.
                    let decision = match ctx.pentest.check(&cmd) {
                        crate::pentest::Verdict::OutOfScope(hosts) => {
                            let req = ApprovalRequest {
                                command: Some(cmd.clone()),
                                details: format!("Out of scope: {}. Scope is {}.\n\n{details}", hosts.join(", "), ctx.pentest.raw.join(", ")),
                                ..Self::approval(ctx, name, "Run this OUT-OF-SCOPE command?")
                            };
                            why = Some(format!("out of scope: {}", hosts.join(", ")));
                            if self.ask(ctx, req).await {
                                "approved".to_string()
                            } else {
                                return Ok(("denied".into(), declined("the user declined this out-of-scope command")));
                            }
                        }
                        _ => {
                            let req = ApprovalRequest {
                                command: Some(cmd.clone()),
                                details,
                                ..Self::approval(ctx, name, "Run this command?")
                            };
                            gate!(self.jess_action(ctx, name, args, false).await, req, "the user declined to run this command")
                        }
                    };
                    let out = sandbox::run_in_net(&cmd, ctx.policy, s, cwd, ctx.shell_writable.as_deref(), net).await?;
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
                    for w in &out.warnings {
                        text.push_str(&format!("kestrel: {w}\n"));
                        ctx.sink.emit(ctx.chat_id, TurnEvent::Notice { message: format!("Shell: {w}") });
                    }
                    Ok((decision, text))
                }
                "record_finding" => {
                    let severity = arg_str(args, &["severity", "level"]).unwrap_or_else(|| "info".into());
                    let title = arg_str(args, &["title", "name", "summary"]).context("missing title")?;
                    let target = arg_str(args, &["target", "host", "url", "asset"]).unwrap_or_default();
                    let detail = arg_str(args, &["detail", "details", "evidence", "description"]).unwrap_or_default();
                    let recommendation = arg_str(args, &["recommendation", "remediation", "fix"]).unwrap_or_default();
                    let f = self.store.add_finding(ctx.chat_id, &severity, &title, &target, &detail, &recommendation)?;
                    ctx.sink.emit(ctx.chat_id, TurnEvent::Pentest { kind: "finding".into() });
                    Ok(("auto".into(), format!("recorded finding #{} [{}] {}", f.id, f.severity, f.title)))
                }
                "note_host" => {
                    let host = arg_str(args, &["host", "ip", "address", "name"]).context("missing host")?;
                    let label = arg_str(args, &["label", "hostname"]).unwrap_or_default();
                    let os = arg_str(args, &["os", "platform"]).unwrap_or_default();
                    let role = arg_str(args, &["role", "kind", "type"]).unwrap_or_default();
                    let status = arg_str(args, &["status", "state"]).unwrap_or_else(|| "up".into());
                    let services: Vec<crate::pentest::Service> = args
                        .get("services")
                        .cloned()
                        .and_then(|v| serde_json::from_value(v).ok())
                        .unwrap_or_default();
                    let h = self.store.upsert_host(ctx.chat_id, &host, &label, &os, &role, &status, &services)?;
                    ctx.sink.emit(ctx.chat_id, TurnEvent::Pentest { kind: "host".into() });
                    let n = h.services.len();
                    Ok(("auto".into(), format!("mapped host {}{} ({} service{})", h.host, if h.role.is_empty() { String::new() } else { format!(" [{}]", h.role) }, n, if n == 1 { "" } else { "s" })))
                }
                "search_memory" => {
                    let q = arg_str(args, &["query", "q"]).context("missing query")?;
                    let r = tools::memory::search(&self.store, &ctx.embedder, &ctx.settings.embedding_model, &q, 6).await?;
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
                    let n = self.store.note(id)?.with_context(|| format!("no note with id {id}; use search_memory or list_notes to find ids"))?;
                    ctx.sink.emit(
                        ctx.chat_id,
                        TurnEvent::MemoryLookup { call_id: call_id.into(), kind: "read".into(), query: format!("note {id}"), method: "id".into(), hits: json!([{"id": n.id, "title": n.title}]) },
                    );
                    Ok(("auto".into(), format!("# {}\n\n{}", n.title, n.body)))
                }
                "list_notes" => {
                    let limit = arg_i64(args, "limit").unwrap_or(30).clamp(1, 200) as usize;
                    let notes = self.store.notes()?;
                    if notes.is_empty() {
                        return Ok(("auto".into(), "no notes yet".into()));
                    }
                    let mut text: Vec<String> = notes
                        .iter()
                        .take(limit)
                        .map(|n| format!("[note {}] {}{} — {}", n.id, n.title, if n.pinned { " (pinned)" } else { "" }, n.updated_at.get(..10).unwrap_or("")))
                        .collect();
                    if notes.len() > limit {
                        text.push(format!("… {} more; use search_memory to find others", notes.len() - limit));
                    }
                    ctx.sink.emit(
                        ctx.chat_id,
                        TurnEvent::MemoryLookup {
                            call_id: call_id.into(),
                            kind: "list".into(),
                            query: "recent notes".into(),
                            method: "list".into(),
                            hits: json!(notes.iter().take(limit).map(|n| json!({"id": n.id, "title": n.title})).collect::<Vec<_>>()),
                        },
                    );
                    Ok(("auto".into(), text.join("\n")))
                }
                "create_note" | "update_note" | "append_note" => {
                    let (old_title, old_body, id) = if name == "create_note" {
                        (String::new(), String::new(), None)
                    } else {
                        let id = arg_i64(args, "id").context("missing id")?;
                        let n = self.store.note(id)?.with_context(|| format!("no note with id {id}; use search_memory or list_notes to find ids"))?;
                        (n.title, n.body, Some(id))
                    };
                    let body = if name == "append_note" {
                        let text = arg_str(args, &["text", "content", "body"]).context("missing text")?;
                        anyhow::ensure!(!text.trim().is_empty(), "nothing to append");
                        let sep = if old_body.trim().is_empty() { "" } else if old_body.ends_with('\n') { "\n" } else { "\n\n" };
                        format!("{old_body}{sep}{}", text.trim_end())
                    } else {
                        arg_str(args, &["body", "content", "text"]).context("missing body")?
                    };
                    let title = arg_str(args, &["title"]).filter(|_| name != "append_note").unwrap_or_else(|| old_title.clone());
                    anyhow::ensure!(!title.trim().is_empty(), "missing title");
                    let diff = tools::fs::unified_diff(&format!("# {old_title}\n\n{old_body}\n"), &format!("# {title}\n\n{body}\n"), "note");
                    let ask = match name {
                        "create_note" => "Let the model save a note?",
                        "append_note" => "Let the model add to this note?",
                        _ => "Let the model edit this note?",
                    };
                    let req = ApprovalRequest { diff: Some(diff), details: title.clone(), ..Self::approval(ctx, name, ask) };
                    let decision = gate!(self.jess_action(ctx, name, args, false).await, req, "the user declined this note change");
                    match id {
                        Some(id) => {
                            self.store.update_note(id, &title, &body)?;
                            Ok((decision, format!("note {id} ({title}) updated")))
                        }
                        None => {
                            let id = self.store.create_note(&title, &body, "model")?;
                            Ok((decision, format!("saved as note {id} ({title})")))
                        }
                    }
                }
                "update_plan" => {
                    let steps = parse_plan(args)?;
                    let count = |s: &str| steps.iter().filter(|x| x["status"] == s).count();
                    let (done, doing, todo) = (count("done"), count("in_progress"), count("pending"));
                    ctx.sink.emit(ctx.chat_id, TurnEvent::Plan { steps: Value::Array(steps.clone()) });
                    let next = steps.iter().find(|x| x["status"] == "in_progress").or_else(|| steps.iter().find(|x| x["status"] == "pending"));
                    let mut text = format!("plan updated: {done} done, {doing} in progress, {todo} pending");
                    if let Some(n) = next {
                        text.push_str(&format!("; now: {}", n["step"].as_str().unwrap_or("")));
                    }
                    Ok(("auto".into(), text))
                }
                "calculate" => {
                    let e = arg_str(args, &["expression", "expr", "input"]).context("missing expression")?;
                    let r = tools::calc::evaluate(&e)?;
                    Ok(("auto".into(), format!("{e} = {r}")))
                }
                "web_search" => {
                    anyhow::ensure!(ctx.settings.tools_web, "web search is turned off in settings");
                    let search = self.web.get(&ctx.settings.web)?;
                    let q = arg_str(args, &["query", "q"]).context("missing query")?;
                    if forced {
                        let req = ApprovalRequest { details: format!("Search query: {q}"), ..Self::approval(ctx, name, "Let the model search the web?") };
                        gate!(self.jess_action(ctx, name, args, false).await, req, "the user declined this search");
                    }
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
                            seen.insert(crate::web::seen_key(&h.url));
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
                    let mut decision = "auto".to_string();
                    if forced || self.would_ask(ctx, name, args).await {
                        let req = ApprovalRequest {
                            path: Some(url.clone()),
                            details: "This URL wasn't in a search result or one of your messages. Opening a URL the model wrote can send data to that site (in the address itself).".into(),
                            ..Self::approval(ctx, name, "Let the model open this web page?")
                        };
                        let always = ctx.settings.web_fetch_approval == "always";
                        decision = gate!(self.jess_action(ctx, name, args, false).await, req, "the user declined to open this URL", always);
                    }
                    let off = arg_i64(args, "offset").unwrap_or(0).max(0) as usize;
                    let max = arg_i64(args, "max_chars").map(|n| n.max(500) as usize);
                    let focus = arg_str(args, &["query", "prompt"]);
                    let p = search.fetch(&url, off, max, arg_bool(args, "links"), focus.as_deref()).await?;
                    {
                        let mut seen = ctx.seen_urls.lock().unwrap();
                        seen.insert(crate::web::seen_key(&p.url));
                        for (_, l) in &p.links {
                            seen.insert(crate::web::seen_key(l));
                        }
                    }
                    Ok((decision, kestrel_search::format_page(&p)))
                }
                other => {
                    let Some((conn, tool)) = self.mcp.resolve(other).await else {
                        anyhow::bail!("unknown tool {other}; use only the tools listed for this chat")
                    };
                    let mut decision = "auto".to_string();
                    // Pentest scope gate for the recon server (its tools run
                    // unsandboxed with network): a call whose target is out of
                    // scope always asks, like run_shell.
                    let scope_bad = (conn.config().name == crate::pentest::RECON_SERVER && ctx.pentest.gating())
                        .then(|| match ctx.pentest.check_value(args) {
                            crate::pentest::Verdict::OutOfScope(h) => Some(h),
                            _ => None,
                        })
                        .flatten();
                    if let Some(hosts) = scope_bad {
                        let req = ApprovalRequest {
                            command: Some(serde_json::to_string_pretty(args).unwrap_or_default()),
                            details: format!("Out of scope: {}. Scope is {}.", hosts.join(", "), ctx.pentest.raw.join(", ")),
                            ..Self::approval(ctx, other, format!("Run {} OUT OF SCOPE on {}?", tool.name, conn.config().name))
                        };
                        why = Some(format!("out of scope: {}", hosts.join(", ")));
                        if self.ask(ctx, req).await {
                            decision = "approved".into();
                        } else {
                            return Ok(("denied".into(), declined("the user declined this out-of-scope tool call")));
                        }
                    } else {
                        // Auto mode also judges calls the server's rule lets through once
                        // outside content is in the chat (tighten-only: jess may ask or refuse).
                        let asks = crate::mcp::needs_approval(conn.config(), &tool);
                        let tainted = self.mode(ctx) == PermissionMode::Auto && ctx.jess_session.lock().unwrap().tainted();
                        if forced || asks || tainted {
                            let req = ApprovalRequest {
                                command: Some(serde_json::to_string_pretty(args).unwrap_or_default()),
                                details: tool.description.chars().take(300).collect(),
                                ..Self::approval(ctx, other, format!("Run {} on MCP server {}?", tool.name, conn.config().name))
                            };
                            let action = permissions::action(other, args, false, Some((&conn.config().name, &tool.name, tool.read_only)), false);
                            let floor = conn.config().approval != "auto" && conn.config().approval != "read_only";
                            decision = gate!(action, req, "the user declined this tool call", floor);
                        }
                    }
                    let (is_err, text) = tokio::select! {
                        r = conn.call(&tool.name, args) => r?,
                        _ = ctx.cancel.cancelled() => anyhow::bail!("cancelled"),
                    };
                    if is_err {
                        anyhow::bail!("{text}");
                    }
                    Ok((decision, text))
                }
            }
        }
        .await;
        match res {
            Ok((decision, out)) => {
                let ok = decision != "denied" && decision != "blocked";
                (ok, decision, out, why)
            }
            Err(e) => (false, "refused".into(), format!("error: {e:#}"), why),
        }
    }
}

/// Does the answer end by announcing a step it didn't take ("Let's read the
/// file.", "I'll now run the tests.")? The most common small-model failure in
/// tool use: the reply ends there and the user is left waiting.
fn announces_action(content: &str) -> bool {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)^(?:(?:now|next|so|ok(?:ay)?|first|then)[,:]?\s+)*(?:let me|let's|let us|i'll|i will|i'm going to|i am going to|i need to|i should|i'll go ahead and)\s+(?:now\s+|first\s+|next\s+|quickly\s+)?(?:read|check|look|open|run|re-?run|search|fetch|find|edit|fix|update|create|write|list|inspect|examine|test|verify|try|apply|add|call|use|view|correct|change|modify|make)\b",
        )
        .unwrap()
    });
    let t = content.trim_end();
    if t.is_empty() || t.ends_with("```") {
        return false;
    }
    // The last sentence (or line).
    let body = t.trim_end_matches(['.', '!', ':', '…']);
    let last = body.rsplit(['.', '!', '?', '\n']).next().unwrap_or(body).trim();
    !last.to_lowercase().starts_with("let me know") && RE.is_match(last)
}

/// Hermes-style calls (`<tool_call>{"name": …, "arguments": …}</tool_call>`)
/// written as plain text, which the template's parser didn't turn into calls.
/// Returns the calls and the text without them (unparseable blocks are kept).
fn salvage_tool_calls(text: &str) -> (Vec<ToolCall>, String) {
    const OPEN: &str = "<tool_call>";
    let (mut calls, mut rest, mut s) = (Vec::new(), String::new(), text);
    while let Some(i) = s.find(OPEN) {
        rest.push_str(&s[..i]);
        let body = s[i + OPEN.len()..].trim_start();
        let mut it = serde_json::Deserializer::from_str(body).into_iter::<Value>();
        let (Some(Ok(v)), end) = (it.next(), it.byte_offset()) else {
            rest.push_str(&s[i..]);
            s = "";
            break;
        };
        if let Some(name) = v["name"].as_str().filter(|n| !n.is_empty()) {
            let arguments = match v.get("arguments").or_else(|| v.get("parameters")) {
                Some(Value::String(a)) => serde_json::from_str(a).unwrap_or_else(|_| Value::String(a.clone())),
                Some(a) => a.clone(),
                None => json!({}),
            };
            calls.push(ToolCall { id: None, function: crate::ollama::ToolCallFunction { name: name.to_string(), arguments } });
        }
        let tail = body[end..].trim_start();
        s = tail.strip_prefix("</tool_call>").unwrap_or(tail);
    }
    rest.push_str(s);
    (calls, rest.trim().to_string())
}

/// Result text for an applied write. An edit shows its diff, so the model sees
/// exactly what it changed (and notices when it deleted something it meant to
/// keep, a common slip when "adding" code by replacing an anchor).
fn write_summary(tool: &str, done: &str, diff: &str) -> String {
    let body: Vec<&str> = diff.lines().filter(|l| !l.starts_with("--- ") && !l.starts_with("+++ ")).collect();
    let added = body.iter().filter(|l| l.starts_with('+')).count();
    let removed = body.iter().filter(|l| l.starts_with('-')).count();
    if tool != "edit_file" {
        return format!("{done} (+{added} −{removed} lines)");
    }
    let mut hunks = body.join("\n");
    if hunks.len() > 1500 {
        let mut cut = 1500;
        while !hunks.is_char_boundary(cut) {
            cut -= 1;
        }
        hunks.truncate(cut);
        hunks.push_str("\n[…]");
    }
    format!("{done} (+{added} −{removed} lines). The change, as a diff (- removed, + added):\n{hunks}")
}

/// Identity of a call (tool + arguments, key order ignored).
fn call_key(name: &str, args: &Value) -> String {
    format!("{name}\u{0}{}", canonical_json(args))
}

/// Result text for a call the user declined, with the "don't retry" rule next to it.
fn declined(what: &str) -> String {
    format!("{what}.{}", prompts::DECLINED_SUFFIX)
}

/// Tools that only read local data (files under the policy, notes) or compute.
fn local_read(tool: &str) -> bool {
    matches!(tool, "list_dir" | "read_file" | "search_files" | "find_files" | "search_memory" | "read_note" | "list_notes" | "update_plan" | "calculate")
}

/// Results of these tools are content from outside (web pages, MCP servers),
/// which may carry prompt injection; auto mode gets stricter after them.
/// Text that salvage would turn into a tool call if the model quoted it.
fn has_call_markup(text: &str) -> bool {
    text.to_ascii_lowercase().contains("<tool_call")
}

fn taints(tool: &str) -> bool {
    matches!(tool, "web_search" | "web_fetch" | "fetch_url") || tool.contains("__")
}

/// update_plan's steps, normalised: [{step, status}] with status pending |
/// in_progress | done. Accepts plain strings and a few status spellings.
fn parse_plan(args: &Value) -> Result<Vec<Value>> {
    let raw = args.get("steps").or_else(|| args.get("plan")).context("missing steps")?;
    let raw = match raw {
        Value::String(s) => serde_json::from_str(s).unwrap_or_else(|_| Value::Array(s.lines().map(|l| json!(l)).collect())),
        v => v.clone(),
    };
    let items = raw.as_array().context("steps must be a list")?;
    let mut out = Vec::new();
    for it in items.iter().take(30) {
        let (step, status) = match it {
            Value::String(s) => (s.clone(), "pending".to_string()),
            v => (
                arg_str(v, &["step", "text", "title", "description"]).unwrap_or_default(),
                arg_str(v, &["status", "state"]).unwrap_or_else(|| "pending".into()),
            ),
        };
        let step = step.trim().to_string();
        if step.is_empty() {
            continue;
        }
        let status = match status.to_ascii_lowercase().replace(['-', ' '], "_").as_str() {
            "done" | "completed" | "complete" | "finished" => "done",
            "in_progress" | "active" | "doing" | "current" | "started" => "in_progress",
            _ => "pending",
        };
        out.push(json!({"step": step, "status": status}));
    }
    anyhow::ensure!(!out.is_empty(), "the plan has no steps");
    Ok(out)
}

/// Paths as the UI shows them (home as ~).
pub fn display_path(p: &Path, home: &Path) -> String {
    match p.strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => p.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spots_announced_but_untaken_steps() {
        assert!(announces_action("I'll now check the implementation in `stats.py`. Let's read the file."));
        assert!(announces_action("The tests fail.\n\nNow, let me run the tests again:"));
        assert!(announces_action("OK, I'll fix the variance function."));
        assert!(!announces_action("Fixed the bug; all tests pass. Let me know if you need anything else."));
        assert!(!announces_action("Here's how:\n```sh\nlet me run\n```"));
        assert!(!announces_action("The answer is 42."));
        assert!(!announces_action("Let me explain: variance divides by n."));
        assert!(!announces_action(""));
    }

    #[test]
    fn salvages_calls_typed_as_text() {
        let t = "Let me look.\n<tool_call>\n{\"name\": \"read_file\", \"arguments\": {\"path\": \"a.py\"}}\n</tool_call>";
        let (c, rest) = salvage_tool_calls(t);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].function.name, "read_file");
        assert_eq!(c[0].function.arguments, json!({"path": "a.py"}));
        assert_eq!(rest, "Let me look.");
        // Arguments as a JSON string, no closing tag, two calls.
        let (c, _) = salvage_tool_calls("<tool_call>{\"name\":\"a\",\"arguments\":\"{\\\"x\\\":1}\"}</tool_call><tool_call>{\"name\":\"b\"}");
        assert_eq!((c[0].function.arguments.clone(), c[1].function.name.as_str()), (json!({"x": 1}), "b"));
        // Not JSON: nothing salvaged, text kept.
        let (c, rest) = salvage_tool_calls("I would use <tool_call> here");
        assert!(c.is_empty() && rest.contains("<tool_call> here"));
        assert!(salvage_tool_calls("no calls").0.is_empty());
    }

    #[test]
    fn plan_parsing() {
        let p = parse_plan(&json!({"steps": [{"step": "a", "status": "completed"}, {"text": "b", "status": "In Progress"}, "c", {"step": " "}]})).unwrap();
        assert_eq!(p, vec![json!({"step": "a", "status": "done"}), json!({"step": "b", "status": "in_progress"}), json!({"step": "c", "status": "pending"})]);
        let p = parse_plan(&json!({"steps": "[{\"step\":\"x\",\"status\":\"done\"}]"})).unwrap();
        assert_eq!(p[0]["status"], "done");
        assert!(parse_plan(&json!({"steps": []})).is_err());
    }
}
