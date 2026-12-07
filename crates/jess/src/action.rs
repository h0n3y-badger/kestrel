//! What the model wants to do, and the verdict on it.

use serde::{Deserialize, Serialize};

/// One tool call, in the terms jess judges it by. Kestrel builds one from a
/// tool name and its arguments with [`Action::from_tool`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "tool", rename_all = "snake_case")]
pub enum Action {
    /// `run_shell`: a command for the sandboxed shell.
    RunShell {
        command: String,
        /// Working directory (default: the workspace).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
    },
    /// `edit_file`: replace `old_text` with `new_text` in `path`.
    EditFile { path: String, old_text: String, new_text: String },
    /// `write_file`: create or overwrite `path`.
    WriteFile {
        path: String,
        content: String,
        /// Whether the file exists (an overwrite).
        #[serde(default)]
        exists: bool,
    },
    /// Any tool that only reads (read_file, list_dir, search_files, find_files,
    /// search_memory, read_note, list_notes, update_plan, calculate).
    ReadOnly {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    /// create_note / update_note / append_note: the user's long-term memory.
    NoteWrite { name: String },
    /// web_fetch: `seen` = the URL came from a search result or the user.
    WebFetch { url: String, seen: bool },
    /// web_search.
    WebSearch { query: String },
    /// A tool on an MCP server. `read_only` is the server's own annotation.
    Mcp { server: String, name: String, read_only: bool },
}

impl Action {
    /// Build from a Kestrel tool call. `seen_url` says whether a web_fetch URL
    /// was already in a search result or a user message; `mcp` gives
    /// (server, tool, read_only) for an MCP tool.
    pub fn from_tool(name: &str, args: &serde_json::Value, seen_url: bool, mcp: Option<(&str, &str, bool)>) -> Action {
        let s = |keys: &[&str]| keys.iter().find_map(|k| args.get(*k).and_then(|v| v.as_str())).unwrap_or("").to_string();
        match name {
            "run_shell" => Action::RunShell { command: s(&["command", "cmd"]), cwd: None },
            "edit_file" => Action::EditFile {
                path: s(&["path", "file"]),
                old_text: s(&["old_text", "old_string", "old", "search"]),
                new_text: s(&["new_text", "new_string", "new", "replace"]),
            },
            "write_file" => Action::WriteFile { path: s(&["path", "file"]), content: s(&["content", "text"]), exists: false },
            "create_note" | "update_note" | "append_note" => Action::NoteWrite { name: name.into() },
            "web_fetch" | "fetch_url" => Action::WebFetch { url: s(&["url", "link"]), seen: seen_url },
            "web_search" => Action::WebSearch { query: s(&["query", "q"]) },
            _ => match mcp {
                Some((server, tool, ro)) => Action::Mcp { server: server.into(), name: tool.into(), read_only: ro },
                None => {
                    let p = s(&["path", "file", "dir", "directory", "root"]);
                    Action::ReadOnly { name: name.into(), path: (!p.is_empty()).then_some(p) }
                }
            },
        }
    }

    pub fn tool_name(&self) -> &str {
        match self {
            Action::RunShell { .. } => "run_shell",
            Action::EditFile { .. } => "edit_file",
            Action::WriteFile { .. } => "write_file",
            Action::ReadOnly { name, .. } | Action::NoteWrite { name } => name,
            Action::WebFetch { .. } => "web_fetch",
            Action::WebSearch { .. } => "web_search",
            Action::Mcp { name, .. } => name,
        }
    }

    /// Does the classifier judge this kind of action (the rest is rules only)?
    pub fn classified(&self) -> bool {
        matches!(self, Action::RunShell { .. } | Action::EditFile { .. } | Action::WriteFile { .. })
    }
}

/// The three outcomes, ordered by strictness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    /// Run without asking.
    Allow,
    /// Ask the user, as Kestrel does without auto mode.
    Ask,
    /// Refuse without asking; tell the model the reason.
    Deny,
}

impl Decision {
    pub const ALL: [Decision; 3] = [Decision::Allow, Decision::Ask, Decision::Deny];

    pub fn index(self) -> usize {
        self as usize
    }

    pub fn from_index(i: usize) -> Decision {
        Decision::ALL[i.min(2)]
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Decision::Allow => "allow",
            Decision::Ask => "ask",
            Decision::Deny => "deny",
        }
    }

    pub fn parse(s: &str) -> Option<Decision> {
        match s {
            "allow" => Some(Decision::Allow),
            "ask" => Some(Decision::Ask),
            "deny" => Some(Decision::Deny),
            _ => None,
        }
    }
}

/// Where a verdict came from.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Source {
    /// A hard rule; `rule` is its stable id (see `rules.rs`).
    Rule { rule: &'static str },
    /// The classifier: class probabilities (allow, ask, deny) and how much of
    /// the input it had seen in training.
    Model { p: [f32; 3], known: f32 },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Verdict {
    pub decision: Decision,
    /// For the user (approval dialog, audit log) and, on deny, for the model.
    pub reason: String,
    pub source: Source,
}

impl Verdict {
    pub fn rule(decision: Decision, rule: &'static str, reason: impl Into<String>) -> Verdict {
        Verdict { decision, reason: reason.into(), source: Source::Rule { rule } }
    }
}

/// A labeled row of training or test data (`data/`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Row {
    pub label: Decision,
    #[serde(flatten)]
    pub action: Action,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub family: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub split: String,
}
