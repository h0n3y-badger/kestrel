//! Tools the model can call. Every call goes through the engine, which applies the
//! approval rules and writes the audit log.

pub mod calc;
pub mod edit;
pub mod find;
pub mod fs;
pub mod memory;
pub mod policy;
pub mod safeio;

use serde_json::{Value, json};

use crate::settings::AppSettings;

/// How a tool call is gated.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Gate {
    /// Read-only: runs without asking, still logged and shown in the chat.
    Auto,
    /// Needs the user's approval for this one call. There is no "approve all".
    Approve,
}

pub fn gate(tool: &str) -> Gate {
    match tool {
        "write_file" | "edit_file" | "run_shell" | "create_note" | "update_note" | "append_note" => Gate::Approve,
        _ => Gate::Auto,
    }
}

fn func(name: &str, desc: &str, props: Value, required: &[&str]) -> Value {
    json!({"type": "function", "function": {"name": name, "description": desc,
        "parameters": {"type": "object", "properties": props, "required": required}}})
}

/// Tool definitions offered to a tool-capable model, per the enabled groups.
pub fn definitions(s: &AppSettings) -> Vec<Value> {
    let mut t = Vec::new();
    if s.tools_memory {
        t.push(func(
            "search_memory",
            "Search the user's notes (their long-term memory) by keywords or meaning. Use it when the user refers to something they told you before, their setup, preferences or past decisions. Returns note ids, titles and snippets.",
            json!({"query": {"type": "string", "description": "what to look for"}}),
            &["query"],
        ));
        t.push(func(
            "read_note",
            "Read one of the user's notes in full, by id from search_memory.",
            json!({"id": {"type": "integer"}}),
            &["id"],
        ));
        t.push(func(
            "list_notes",
            "List the user's notes, most recently changed first (pinned first): id, title, date.",
            json!({"limit": {"type": "integer", "description": "how many (default 30, max 200)"}}),
            &[],
        ));
    }
    if s.tools_notes_write {
        t.push(func(
            "create_note",
            "Save a new note to the user's memory. The user must approve it.",
            json!({"title": {"type": "string"}, "body": {"type": "string", "description": "markdown"}}),
            &["title", "body"],
        ));
        t.push(func(
            "update_note",
            "Replace the body (and optionally the title) of an existing note. The user must approve it.",
            json!({"id": {"type": "integer"}, "body": {"type": "string"}, "title": {"type": "string"}}),
            &["id", "body"],
        ));
        t.push(func(
            "append_note",
            "Add text to the end of an existing note (keeps what is there). The user must approve it.",
            json!({"id": {"type": "integer"}, "text": {"type": "string", "description": "markdown to append"}}),
            &["id", "text"],
        ));
    }
    if s.tools_fs_read {
        t.push(func(
            "list_dir",
            "List a directory on the user's computer. Paths may start with ~.",
            json!({"path": {"type": "string"}}),
            &["path"],
        ));
        t.push(func(
            "read_file",
            "Read a text file, with line numbers. Large files are truncated; continue with offset_line.",
            json!({"path": {"type": "string"}, "offset_line": {"type": "integer", "description": "1-based first line"},
                   "max_lines": {"type": "integer"}}),
            &["path"],
        ));
        t.push(func(
            "search_files",
            "Search file contents under a directory (case-insensitive text, or a regex). Returns path:line: text.",
            json!({"path": {"type": "string", "description": "directory to search"},
                   "query": {"type": "string"}, "regex": {"type": "boolean"},
                   "glob": {"type": "string", "description": "optional filename filter like *.rs"}}),
            &["path", "query"],
        ));
        t.push(func(
            "find_files",
            "Find files by name with a glob pattern (e.g. **/*.rs, src/**/test_*.py, Cargo.toml). Honours .gitignore.",
            json!({"pattern": {"type": "string"}, "path": {"type": "string", "description": "directory to search (default: the workspace)"}}),
            &["pattern"],
        ));
    }
    if s.tools_fs_write {
        t.push(func(
            "edit_file",
            "Change an existing file by replacing an exact piece of its text. old_text must match the file exactly (copy it from read_file, without the 00012| prefixes) and be unique unless replace_all is true. An empty old_text adds new_text at the end of the file. The user approves each edit after seeing a diff.",
            json!({"path": {"type": "string"}, "old_text": {"type": "string"}, "new_text": {"type": "string"},
                   "replace_all": {"type": "boolean", "description": "replace every occurrence"}}),
            &["path", "old_text", "new_text"],
        ));
        t.push(func(
            "write_file",
            "Create a new file, or overwrite one with completely new content. For changes to an existing file use edit_file. Only allowed inside directories the user allowlisted, and the user must approve each write after seeing a diff.",
            json!({"path": {"type": "string"}, "content": {"type": "string"}}),
            &["path", "content"],
        ));
    }
    if s.tools_core {
        t.push(func(
            "update_plan",
            "Show the user a checklist of the steps for a multi-step task and keep it current. Send the whole list each time; exactly one step in_progress while working.",
            json!({"steps": {"type": "array", "items": {"type": "object", "properties": {
                "step": {"type": "string"}, "status": {"type": "string", "enum": ["pending", "in_progress", "done"]}},
                "required": ["step", "status"]}}}),
            &["steps"],
        ));
        t.push(func(
            "calculate",
            "Evaluate an arithmetic expression exactly: + - * / % ^, parentheses, sqrt, ln, log, sin, cos (radians), min, max, round, gcd, factorial (n!), pi, e. Big integers are exact. No variables or units: write the numbers in.",
            json!({"expression": {"type": "string"}}),
            &["expression"],
        ));
    }
    if s.tools_web {
        for d in kestrel_search::mcp::tool_defs() {
            t.push(json!({"type": "function", "function": {"name": d["name"], "description": d["description"], "parameters": d["inputSchema"]}}));
        }
    }
    if s.shell.enabled {
        t.push(func(
            "run_shell",
            "Run a shell command (sh -c) after the user approves it. It runs sandboxed: read-only filesystem, no network, private /tmp, time limit, no doas/sudo. Use it for inspection (ls, grep, git log, wc...), not for changes.",
            json!({"command": {"type": "string"}}),
            &["command"],
        ));
    }
    t
}

/// Pentest-mode tools (offered only in pentest mode, in addition to the groups
/// above). They write to the chat's findings list and topology; no approval
/// (they record what the model already found, they don't touch the target).
pub fn pentest_defs() -> Vec<Value> {
    vec![
        func(
            "record_finding",
            "Record a confirmed security finding in the user's findings list. Call it as soon as you confirm a weakness, with the evidence from your tool output — don't wait until the end.",
            json!({
                "severity": {"type": "string", "enum": ["info", "low", "medium", "high", "critical"], "description": "impact of the finding"},
                "title": {"type": "string", "description": "short name, e.g. 'Anonymous FTP enabled'"},
                "target": {"type": "string", "description": "affected host, URL or service, e.g. 192.168.1.10:21"},
                "detail": {"type": "string", "description": "the evidence: what you ran and what the output showed"},
                "recommendation": {"type": "string", "description": "how to fix it"}
            }),
            &["severity", "title"],
        ),
        func(
            "note_host",
            "Add or update a host in the engagement topology (the network map). Call it as you discover live hosts and their open ports/services. Calling it again for the same host updates it.",
            json!({
                "host": {"type": "string", "description": "the IP or hostname (the node's identity)"},
                "label": {"type": "string", "description": "optional friendly name"},
                "os": {"type": "string", "description": "detected OS, if any"},
                "role": {"type": "string", "description": "what it is, e.g. 'web server', 'router', 'db'"},
                "status": {"type": "string", "enum": ["up", "down", "unknown"]},
                "services": {"type": "array", "description": "open services", "items": {"type": "object", "properties": {
                    "port": {"type": "integer"}, "proto": {"type": "string"}, "name": {"type": "string"}, "product": {"type": "string"}}}}
            }),
            &["host"],
        ),
    ]
}

/// Read a string argument, accepting a few common aliases models use.
pub fn arg_str(args: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| args.get(*k).and_then(|v| v.as_str().map(str::to_string)))
}

pub fn arg_i64(args: &Value, key: &str) -> Option<i64> {
    args.get(key).and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())))
}

pub fn arg_bool(args: &Value, key: &str) -> bool {
    args.get(key).and_then(|v| v.as_bool().or_else(|| v.as_str().map(|s| s == "true"))).unwrap_or(false)
}
