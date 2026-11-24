//! Tools the model can call. Every call goes through the engine, which applies the
//! approval rules and writes the audit log.

pub mod fs;
pub mod memory;
pub mod policy;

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
        "write_file" | "run_shell" | "create_note" | "update_note" => Gate::Approve,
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
    }
    if s.tools_fs_write {
        t.push(func(
            "write_file",
            "Create or overwrite a text file with the full new content. Only allowed inside directories the user allowlisted, and the user must approve each write after seeing a diff.",
            json!({"path": {"type": "string"}, "content": {"type": "string"}}),
            &["path", "content"],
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
