//! The harness: what Kestrel wraps around the model on every reply. Modes
//! (prompt section + tool defaults + budgets), the assembled system prompt, and
//! the per-chat workspace. Context fitting lives in `context.rs`.
//!
//! The system prompt is built to stay byte-identical between the rounds and
//! replies of a chat, so llama.cpp's prompt cache keeps working: it holds the
//! date but no clock, and only changes when the user changes something that
//! goes into it (mode, tools, pinned notes, workspace) or the chat is compacted.

use crate::guard::{BudgetOverrides, Budgets};
use crate::settings::{AppSettings, ChatTools};
use crate::store::{Compaction, Note};
use crate::tools::policy::{Policy, expand_home};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub mod prompts;

// ---------- settings ----------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct HarnessConfig {
    /// Off = no harness prompt, no modes (the user's system prompt only, as before).
    pub enabled: bool,
    pub default_mode: String,
    /// "" = the built-in base prompt.
    pub base_prompt: String,
    /// User-edited and custom modes. An entry with a built-in's id replaces it.
    pub modes: Vec<ModeConfig>,
    /// Date, OS and home directory in the prompt.
    pub environment: bool,
    /// Pinned notes in the prompt.
    pub pinned_notes: bool,
    pub pinned_max_chars: usize,
    /// AGENTS.md / CLAUDE.md / .kestrel.md from the chat's workspace.
    pub project_files: bool,
    /// Run consecutive calls that need no approval concurrently.
    pub parallel_tools: bool,
    pub context: ContextConfig,
}

impl Default for HarnessConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            default_mode: "chat".into(),
            base_prompt: String::new(),
            modes: Vec::new(),
            environment: true,
            pinned_notes: true,
            pinned_max_chars: 6000,
            project_files: true,
            parallel_tools: true,
            context: ContextConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ContextConfig {
    /// Summarise older messages when the conversation outgrows the context.
    pub auto_compact: bool,
    /// With `auto_compact`: summarise once the next request would fill this
    /// share of the context (also inside one long reply).
    pub compact_at: f64,
    /// Summarise a transcript too big for one request in parts, then merge.
    pub split_summaries: bool,
    /// Largest share of the context one tool result may take.
    pub tool_result_share: f64,
}

impl Default for ContextConfig {
    fn default() -> Self {
        Self { auto_compact: true, compact_at: 0.75, split_summaries: true, tool_result_share: 0.2 }
    }
}

impl ContextConfig {
    /// `compact_at` within sensible bounds.
    pub fn compact_share(&self) -> f64 {
        if self.compact_at.is_finite() { self.compact_at.clamp(0.3, 0.95) } else { 0.75 }
    }
}

/// A mode's budgets (`None` = the app's Safeguards).
pub type ModeBudgets = BudgetOverrides;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct ModeConfig {
    pub id: String,
    pub name: String,
    pub description: String,
    pub prompt: String,
    /// Tool-group defaults for chats in this mode (None = app setting).
    pub tools: ChatTools,
    pub budgets: ModeBudgets,
    /// run_shell may write inside the chat's workspace (if it is in the write allowlist).
    pub shell_writable: bool,
    /// Before a final answer: if the web was searched but no page read, or the
    /// answer cites without URLs, ask the model (once) to read / list sources.
    pub verify_sources: bool,
}

/// A mode as the UI lists it.
#[derive(Debug, Clone, Serialize)]
pub struct ModeView {
    #[serde(flatten)]
    pub mode: ModeConfig,
    pub builtin: bool,
    /// A built-in the user changed (Reset removes the edit).
    pub edited: bool,
}

pub const PLAIN: &str = "plain";
pub const PENTEST: &str = "pentest";

/// A mode's tool set: (fs_read, fs_write, memory, notes_write, web, shell, core).
fn set(fs_read: bool, fs_write: bool, memory: bool, notes_write: bool, web: bool, shell: bool, core: bool) -> ChatTools {
    ChatTools {
        fs_read: Some(fs_read),
        fs_write: Some(fs_write),
        memory: Some(memory),
        notes_write: Some(notes_write),
        web: Some(web),
        shell: Some(shell),
        core: Some(core),
        mcp: Default::default(),
    }
}

/// Factory modes. Each picks a focused tool set (fewer tool definitions =
/// fewer tokens and fewer wrong calls from small models).
pub fn builtin_modes() -> Vec<ModeConfig> {
    vec![
        ModeConfig {
            id: "chat".into(),
            name: "Chat".into(),
            description: prompts::CHAT_DESC.into(),
            prompt: prompts::CHAT.into(),
            tools: set(false, false, true, true, true, false, true),
            budgets: ModeBudgets::default(), // the app's Safeguards budgets
            shell_writable: false,
            verify_sources: false,
        },
        ModeConfig {
            id: "research".into(),
            name: "Research".into(),
            description: prompts::RESEARCH_DESC.into(),
            prompt: prompts::RESEARCH.into(),
            tools: set(false, false, true, true, true, false, true),
            budgets: ModeBudgets { tool_calls: Some(40), total_tokens: Some(49152), wall_seconds: Some(1800), ..Default::default() },
            shell_writable: false,
            verify_sources: true,
        },
        ModeConfig {
            id: "code".into(),
            name: "Code".into(),
            description: prompts::CODE_DESC.into(),
            prompt: prompts::CODE.into(),
            tools: set(true, true, true, false, true, true, true),
            budgets: ModeBudgets { tool_calls: Some(60), total_tokens: Some(65536), wall_seconds: Some(1800), ..Default::default() },
            shell_writable: true,
            verify_sources: false,
        },
        ModeConfig {
            id: PENTEST.into(),
            name: "Pentest".into(),
            description: prompts::PENTEST_DESC.into(),
            prompt: prompts::PENTEST.into(),
            // Networked shell + read/write files (reports, loot) + web (CVE/OSINT)
            // + planning. Notes-write off: findings go to the pentest panel.
            tools: set(true, true, true, false, true, true, true),
            budgets: ModeBudgets { tool_calls: Some(80), total_tokens: Some(98304), wall_seconds: Some(3600), ..Default::default() },
            shell_writable: true,
            verify_sources: false,
        },
        ModeConfig {
            id: "notes".into(),
            name: "Notes".into(),
            description: prompts::NOTES_DESC.into(),
            prompt: prompts::NOTES.into(),
            tools: set(false, false, true, true, false, false, true),
            budgets: ModeBudgets { tool_calls: Some(24), ..Default::default() },
            shell_writable: false,
            verify_sources: false,
        },
        ModeConfig {
            id: PLAIN.into(),
            name: "Plain".into(),
            description: prompts::PLAIN_DESC.into(),
            prompt: String::new(),
            tools: ChatTools::default(),
            budgets: ModeBudgets::default(),
            shell_writable: false,
            verify_sources: false,
        },
    ]
}

/// Built-ins (with the user's edits) first, then custom modes.
pub fn modes(cfg: &HarnessConfig) -> Vec<ModeView> {
    let mut out: Vec<ModeView> = builtin_modes()
        .into_iter()
        .map(|b| match cfg.modes.iter().find(|m| m.id == b.id) {
            Some(m) => ModeView { mode: m.clone(), builtin: true, edited: *m != b },
            None => ModeView { mode: b, builtin: true, edited: false },
        })
        .collect();
    for m in &cfg.modes {
        if !out.iter().any(|v| v.mode.id == m.id) && !m.id.trim().is_empty() {
            out.push(ModeView { mode: m.clone(), builtin: false, edited: false });
        }
    }
    out
}

/// The mode a chat runs in (`overrides.mode`, else the default; unknown ids fall back to chat).
pub fn chat_mode(s: &AppSettings, overrides: &Value) -> ModeConfig {
    let plain = || builtin_modes().into_iter().find(|m| m.id == PLAIN).unwrap();
    if !s.harness.enabled {
        return plain();
    }
    let id = overrides.get("mode").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(&s.harness.default_mode);
    let all = modes(&s.harness);
    all.iter()
        .find(|v| v.mode.id == id)
        .or_else(|| all.iter().find(|v| v.mode.id == "chat"))
        .map(|v| v.mode.clone())
        .unwrap_or_else(plain)
}

/// Mode budgets over the app's.
pub fn budgets(app: &Budgets, mode: &ModeConfig) -> Budgets {
    app.overridden(&mode.budgets)
}

/// One tool group's switch for a chat. The app setting is the ceiling for
/// modes (a mode never turns on what the user turned off app-wide); within it
/// the mode picks (None = on); the chat's own switch, set deliberately on the
/// chat screen, wins either way.
pub fn pick(app: bool, mode: Option<bool>, chat: Option<bool>) -> bool {
    chat.unwrap_or(app && mode.unwrap_or(true))
}

/// Settings as they apply to one chat: tool groups per [`pick`], the mode's
/// budgets, and the chat's MCP switches over the mode's.
pub fn chat_settings(app: &AppSettings, overrides: &Value) -> (AppSettings, ChatTools, ModeConfig) {
    let mode = chat_mode(app, overrides);
    let chat = ChatTools::from_overrides(overrides);
    let m = &mode.tools;
    let mut s = app.clone();
    s.tools_fs_read = pick(app.tools_fs_read, m.fs_read, chat.fs_read);
    s.tools_fs_write = pick(app.tools_fs_write, m.fs_write, chat.fs_write);
    s.tools_memory = pick(app.tools_memory, m.memory, chat.memory);
    s.tools_notes_write = pick(app.tools_notes_write, m.notes_write, chat.notes_write);
    s.tools_web = pick(app.tools_web, m.web, chat.web);
    s.shell.enabled = pick(app.shell.enabled, m.shell, chat.shell);
    s.tools_core = pick(app.tools_core, m.core, chat.core);
    s.budgets = budgets(&app.budgets, &mode);
    (s, m.layered(&chat), mode)
}

// ---------- workspace ----------

#[derive(Debug, Clone, Serialize)]
pub struct Workspace {
    pub path: PathBuf,
    /// `~/…` form.
    pub display: String,
    /// Inside the write allowlist.
    pub writable: bool,
    /// (file name, content capped) of the first project file found.
    #[serde(skip)]
    pub project_file: Option<(String, String)>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceCheck {
    pub path: String,
    pub exists: bool,
    pub writable: bool,
    pub project_file: Option<String>,
    pub error: Option<String>,
}

pub const PROJECT_FILES: &[&str] = &["AGENTS.md", "CLAUDE.md", ".kestrel.md"];
const PROJECT_FILE_MAX: usize = 4000;

pub fn display_path(p: &Path, home: &Path) -> String {
    crate::engine::display_path(p, home)
}

/// Resolve a workspace path: it must exist, be a directory and readable under the policy.
pub fn workspace(policy: &Policy, raw: &str) -> anyhow::Result<Workspace> {
    let raw = raw.trim();
    anyhow::ensure!(!raw.is_empty(), "no workspace set");
    let home = policy.home().to_path_buf();
    let path = policy.check_read(raw, &home)?;
    anyhow::ensure!(path.is_dir(), "{} is not a directory", path.display());
    let writable = policy.check_write_dir(&path.to_string_lossy(), &home).is_ok();
    let project_file = PROJECT_FILES.iter().find_map(|f| {
        let p = path.join(f);
        let p = policy.check_read(&p.to_string_lossy(), &home).ok()?;
        // Capped, regular files only: a symlink to /dev/zero or a FIFO named
        // AGENTS.md would otherwise hang or exhaust memory on every turn.
        let (bytes, _) = crate::tools::safeio::read_capped(&p, (PROJECT_FILE_MAX * 4) as u64).ok()??;
        let text = String::from_utf8_lossy(&bytes);
        let text = text.trim();
        (!text.is_empty()).then(|| (f.to_string(), cap_chars(text, PROJECT_FILE_MAX)))
    });
    Ok(Workspace { display: display_path(&path, &home), path, writable, project_file })
}

pub fn check_workspace(policy: &Policy, raw: &str) -> WorkspaceCheck {
    match workspace(policy, raw) {
        Ok(w) => WorkspaceCheck { path: w.display, exists: true, writable: w.writable, project_file: w.project_file.map(|f| f.0), error: None },
        Err(e) => {
            let p = expand_home(raw.trim(), policy.home());
            WorkspaceCheck { path: display_path(&p, policy.home()), exists: p.exists(), writable: false, project_file: None, error: Some(format!("{e:#}")) }
        }
    }
}

/// The chat's workspace, if one is set and usable.
pub fn chat_workspace(policy: &Policy, overrides: &Value) -> Option<Workspace> {
    let raw = overrides.get("workspace").and_then(Value::as_str)?;
    workspace(policy, raw).ok()
}

// ---------- system prompt ----------

#[derive(Debug, Clone, Serialize)]
pub struct Section {
    pub name: String,
    pub text: String,
    pub chars: usize,
}

pub struct PromptInputs<'a> {
    /// Chat-applied settings (tool groups final).
    pub settings: &'a AppSettings,
    pub mode: &'a ModeConfig,
    /// Names of the tools actually offered this turn (empty = none / no tool support).
    pub tools: &'a [String],
    pub workspace: Option<&'a Workspace>,
    pub pinned: &'a [Note],
    pub compaction: Option<&'a Compaction>,
    /// The user's own system prompt (chat → preset → model).
    pub user_prompt: &'a str,
    pub today: chrono::NaiveDate,
    pub home: &'a Path,
    /// The chat's engagement scope (pentest mode); `None` elsewhere.
    pub scope: Option<&'a crate::pentest::Scope>,
}

fn cap_chars(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(n).collect();
        t.push_str("\n[… cut]");
        t
    }
}

fn os_name() -> String {
    let pretty = std::fs::read_to_string("/etc/os-release").ok().and_then(|t| {
        t.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=").map(|v| v.trim_matches('"').to_string()))
    });
    pretty.unwrap_or_else(|| std::env::consts::OS.to_string())
}

/// Tool-guidance blocks for the groups whose tools are offered.
fn guidance(tools: &[String], mode_id: &str) -> Vec<(&'static str, &'static str)> {
    let has = |names: &[&str]| tools.iter().any(|t| names.contains(&t.as_str()));
    let pentest = mode_id == PENTEST;
    let mut g = Vec::new();
    if has(&["web_search", "web_fetch"]) {
        g.push(("Tools: web", prompts::TOOLS_WEB));
    }
    if has(&["read_file", "list_dir", "search_files", "find_files"]) {
        g.push(("Tools: files (read)", prompts::TOOLS_FS_READ));
    }
    if has(&["edit_file", "write_file"]) {
        g.push(("Tools: files (write)", prompts::TOOLS_FS_WRITE));
    }
    if has(&["run_shell"]) {
        g.push(("Tools: shell", if pentest { prompts::TOOLS_SHELL_PENTEST } else { prompts::TOOLS_SHELL }));
    }
    if has(&["record_finding", "note_host"]) {
        g.push(("Tools: pentest", prompts::TOOLS_PENTEST));
    }
    if has(&["search_memory", "read_note", "list_notes"]) {
        g.push(("Tools: memory", prompts::TOOLS_MEMORY));
    }
    if has(&["create_note", "update_note", "append_note"]) {
        g.push(("Tools: notes", prompts::TOOLS_NOTES_WRITE));
    }
    if has(&["update_plan", "calculate"]) {
        g.push(("Tools: plan & calculator", prompts::TOOLS_CORE));
    }
    if tools.iter().any(|t| t.contains("__")) {
        g.push(("Tools: MCP", prompts::TOOLS_MCP));
    }
    g
}

/// The system prompt, section by section (empty sections left out).
pub fn assemble(inp: &PromptInputs) -> Vec<Section> {
    let h = &inp.settings.harness;
    let mut out: Vec<(String, String)> = Vec::new();
    let plain = inp.mode.id == PLAIN || !h.enabled;
    if !plain {
        let base = if h.base_prompt.trim().is_empty() { prompts::BASE } else { h.base_prompt.trim() };
        out.push(("Base".into(), base.to_string()));
        if h.environment {
            let env = prompts::ENVIRONMENT
                .replace("{date}", &inp.today.format("%A, %Y-%m-%d").to_string())
                .replace("{os}", &os_name())
                .replace("{home}", &inp.home.display().to_string());
            out.push(("Environment".into(), env));
        }
        for (name, text) in guidance(inp.tools, &inp.mode.id) {
            out.push((name.into(), text.into()));
        }
        if !inp.mode.prompt.trim().is_empty() {
            out.push((format!("Mode: {}", inp.mode.name), inp.mode.prompt.trim().to_string()));
        }
        // Pentest: the engagement scope, right after the mode prompt.
        if inp.mode.id == PENTEST {
            let text = match inp.scope {
                Some(s) if s.unscoped => prompts::PENTEST_SCOPE_OFF.to_string(),
                Some(s) if !s.raw.is_empty() => prompts::PENTEST_SCOPE.replace("{targets}", &s.raw.join(", ")),
                _ => prompts::PENTEST_SCOPE_UNSET.to_string(),
            };
            out.push(("Scope".into(), text));
        }
        if let Some(w) = inp.workspace {
            let mut t = prompts::WORKSPACE.replace("{path}", &w.display);
            if inp.tools.iter().any(|t| t == "run_shell") {
                t.push(' ');
                t.push_str(if inp.mode.shell_writable && w.writable { prompts::WORKSPACE_SHELL_RW } else { prompts::WORKSPACE_SHELL_RO });
            }
            if h.project_files
                && let Some((name, body)) = &w.project_file
            {
                t.push_str(&format!("\n\n{} ({name}):\n\n{body}", prompts::PROJECT_FILE_HEADING));
            }
            out.push(("Workspace".into(), t));
        }
        if h.pinned_notes && !inp.pinned.is_empty() {
            let mut t = String::from(prompts::PINNED_HEADING);
            let mut left = h.pinned_max_chars.max(200);
            for n in inp.pinned {
                if left < 80 {
                    t.push_str("\n\n[more pinned notes left out for length; use search_memory]");
                    break;
                }
                let block = cap_chars(&format!("### {} (note {})\n{}", n.title, n.id, n.body.trim()), left);
                left = left.saturating_sub(block.chars().count());
                t.push_str("\n\n");
                t.push_str(&block);
            }
            out.push(("Pinned notes".into(), t));
        }
    }
    if let Some(c) = inp.compaction {
        out.push(("Earlier conversation (summary)".into(), format!("{}\n\n{}", prompts::SUMMARY_HEADING, c.summary.trim())));
    }
    let user = inp.user_prompt.trim();
    if !user.is_empty() {
        let text = if out.is_empty() { user.to_string() } else { format!("{}\n\n{user}", prompts::USER_PROMPT_HEADING) };
        out.push(("Your system prompt".into(), text));
    }
    out.into_iter().map(|(name, text)| Section { chars: text.chars().count(), name, text }).collect()
}

pub fn join(sections: &[Section]) -> String {
    sections.iter().map(|s| s.text.as_str()).collect::<Vec<_>>().join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn inputs<'a>(s: &'a AppSettings, mode: &'a ModeConfig, tools: &'a [String], pinned: &'a [Note], user: &'a str) -> PromptInputs<'a> {
        PromptInputs {
            settings: s,
            mode,
            tools,
            workspace: None,
            pinned,
            compaction: None,
            user_prompt: user,
            today: chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(),
            home: Path::new("/home/u"),
            scope: None,
        }
    }

    #[test]
    fn mode_resolution_and_layering() {
        let s = AppSettings::default();
        // Code mode: files + shell, no notes; the chat can still turn the shell off.
        let (cs, _, m) = chat_settings(&s, &json!({"mode": "code"}));
        assert_eq!(m.id, "code");
        assert!(cs.shell.enabled && cs.tools_fs_write && !cs.tools_notes_write);
        assert_eq!(cs.budgets.tool_calls, 60);
        let (cs, _, _) = chat_settings(&s, &json!({"mode": "code", "tools": {"shell": false}}));
        assert!(!cs.shell.enabled);
        // Chat mode leaves files and shell out.
        let (cs, _, _) = chat_settings(&s, &json!({}));
        assert!(!cs.shell.enabled && !cs.tools_fs_read && cs.tools_web && cs.tools_memory);
        // Off app-wide: a mode can't turn it on, the chat's own switch can.
        let no_web = AppSettings { tools_web: false, ..Default::default() };
        assert!(!chat_settings(&no_web, &json!({"mode": "research"})).0.tools_web);
        assert!(chat_settings(&no_web, &json!({"mode": "research", "tools": {"web": true}})).0.tools_web);
        let s = AppSettings { shell: crate::sandbox::ShellConfig { enabled: false, ..Default::default() }, ..Default::default() };
        // Default mode, unknown mode, harness off.
        assert_eq!(chat_mode(&s, &json!({})).id, "chat");
        assert_eq!(chat_mode(&s, &json!({"mode": "nope"})).id, "chat");
        let off = AppSettings { harness: HarnessConfig { enabled: false, ..Default::default() }, ..Default::default() };
        assert_eq!(chat_mode(&off, &json!({"mode": "code"})).id, PLAIN);
        // Plain mode inherits app settings and budgets.
        let (cs, _, _) = chat_settings(&s, &json!({"mode": "plain"}));
        assert!(!cs.shell.enabled);
        assert_eq!(cs.budgets, s.budgets);
    }

    #[test]
    fn edited_and_custom_modes() {
        let mut cfg = HarnessConfig::default();
        let mut r = builtin_modes().into_iter().find(|m| m.id == "research").unwrap();
        r.prompt = "Be thorough.".into();
        cfg.modes.push(r);
        cfg.modes.push(ModeConfig { id: "tutor".into(), name: "Tutor".into(), prompt: "Teach.".into(), ..Default::default() });
        let all = modes(&cfg);
        let r = all.iter().find(|v| v.mode.id == "research").unwrap();
        assert!(r.builtin && r.edited && r.mode.prompt == "Be thorough.");
        let t = all.last().unwrap();
        assert!(!t.builtin && t.mode.id == "tutor");
        assert!(!all.iter().find(|v| v.mode.id == "chat").unwrap().edited);
    }

    #[test]
    fn prompt_sections() {
        let s = AppSettings::default();
        let modes = builtin_modes();
        let research = modes.iter().find(|m| m.id == "research").unwrap();
        let tools: Vec<String> = ["web_search", "web_fetch", "update_plan", "gh__search"].iter().map(|s| s.to_string()).collect();
        let pinned = vec![Note { id: 7, title: "Me".into(), body: "Prefers metric units.".into(), author: "user".into(), created_at: String::new(), updated_at: String::new(), pinned: true }];
        let secs = assemble(&inputs(&s, research, &tools, &pinned, "Answer in German."));
        let names: Vec<&str> = secs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Base", "Environment", "Tools: web", "Tools: plan & calculator", "Tools: MCP", "Mode: Research", "Pinned notes", "Your system prompt"]);
        let text = join(&secs);
        assert!(text.contains("2026-12-01") && text.contains("Tuesday"));
        assert!(!text.contains("Tools: files"));
        assert!(text.contains("Prefers metric units.") && text.ends_with("Answer in German."));
        // Plain: only the user's prompt, verbatim.
        let plain = modes.iter().find(|m| m.id == PLAIN).unwrap();
        let secs = assemble(&inputs(&s, plain, &tools, &pinned, "Answer in German."));
        assert_eq!(join(&secs), "Answer in German.");
        // Same inputs, same bytes (prompt cache).
        let a = join(&assemble(&inputs(&s, research, &tools, &pinned, "")));
        let b = join(&assemble(&inputs(&s, research, &tools, &pinned, "")));
        assert_eq!(a, b);
    }

    #[test]
    fn workspace_reads_project_file_and_respects_policy() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().canonicalize().unwrap();
        std::fs::create_dir_all(home.join("proj")).unwrap();
        std::fs::write(home.join("proj/AGENTS.md"), "Run cargo test before finishing.").unwrap();
        let cfg = crate::tools::policy::PolicyConfig { write_allow: vec!["~/proj".into()], ..Default::default() };
        let p = Policy::with_home(&cfg, home.clone()).unwrap();
        let w = workspace(&p, "~/proj").unwrap();
        assert!(w.writable && w.display == "~/proj");
        assert_eq!(w.project_file.as_ref().unwrap().0, "AGENTS.md");
        let c = check_workspace(&p, "~/missing");
        assert!(!c.exists && c.error.is_some());
        let ro = Policy::with_home(&Default::default(), home.clone()).unwrap();
        assert!(!workspace(&ro, "~/proj").unwrap().writable);
        assert!(workspace(&ro, "~/.ssh").is_err());
    }
}
