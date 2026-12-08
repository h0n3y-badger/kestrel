//! SQLite persistence: app settings, per-model settings, presets, chats, notes
//! (with an FTS5 index and optional embeddings) and the tool audit log.

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::path::Path;
use std::sync::Mutex;

pub struct Store {
    db: Mutex<Connection>,
}

const SCHEMA: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;
CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS model_settings (model TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS presets (
    id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS chats (
    id INTEGER PRIMARY KEY, title TEXT NOT NULL, model TEXT NOT NULL,
    preset_id INTEGER REFERENCES presets(id) ON DELETE SET NULL,
    overrides TEXT NOT NULL DEFAULT '{}', system_prompt TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS messages (
    id INTEGER PRIMARY KEY, chat_id INTEGER NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
    role TEXT NOT NULL, content TEXT NOT NULL DEFAULT '', thinking TEXT,
    tool_calls TEXT, tool_name TEXT, meta TEXT NOT NULL DEFAULT '{}', created_at TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS messages_chat ON messages(chat_id, id);
CREATE TABLE IF NOT EXISTS notes (
    id INTEGER PRIMARY KEY, title TEXT NOT NULL, body TEXT NOT NULL,
    author TEXT NOT NULL DEFAULT 'user', created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
CREATE VIRTUAL TABLE IF NOT EXISTS notes_fts USING fts5(
    title, body, content='notes', content_rowid='id', tokenize='porter unicode61');
CREATE TRIGGER IF NOT EXISTS notes_ai AFTER INSERT ON notes BEGIN
    INSERT INTO notes_fts(rowid, title, body) VALUES (new.id, new.title, new.body); END;
CREATE TRIGGER IF NOT EXISTS notes_ad AFTER DELETE ON notes BEGIN
    INSERT INTO notes_fts(notes_fts, rowid, title, body) VALUES ('delete', old.id, old.title, old.body); END;
CREATE TRIGGER IF NOT EXISTS notes_au AFTER UPDATE ON notes BEGIN
    INSERT INTO notes_fts(notes_fts, rowid, title, body) VALUES ('delete', old.id, old.title, old.body);
    INSERT INTO notes_fts(rowid, title, body) VALUES (new.id, new.title, new.body); END;
CREATE TABLE IF NOT EXISTS note_embeddings (
    note_id INTEGER PRIMARY KEY REFERENCES notes(id) ON DELETE CASCADE,
    model TEXT NOT NULL, vec BLOB NOT NULL, updated_at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS audit (
    id INTEGER PRIMARY KEY, ts TEXT NOT NULL, chat_id INTEGER, model TEXT, tool TEXT NOT NULL,
    args TEXT NOT NULL, decision TEXT NOT NULL, ok INTEGER NOT NULL, result TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS audit_ts ON audit(ts);
CREATE TABLE IF NOT EXISTS compactions (
    id INTEGER PRIMARY KEY, chat_id INTEGER NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
    upto_message_id INTEGER NOT NULL, summary TEXT NOT NULL, messages_covered INTEGER NOT NULL,
    created_at TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS compactions_chat ON compactions(chat_id, id);
CREATE TABLE IF NOT EXISTS findings (
    id INTEGER PRIMARY KEY, chat_id INTEGER NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
    severity TEXT NOT NULL DEFAULT 'info', title TEXT NOT NULL, target TEXT NOT NULL DEFAULT '',
    detail TEXT NOT NULL DEFAULT '', recommendation TEXT NOT NULL DEFAULT '', created_at TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS findings_chat ON findings(chat_id, id);
CREATE TABLE IF NOT EXISTS pentest_hosts (
    id INTEGER PRIMARY KEY, chat_id INTEGER NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
    host TEXT NOT NULL, label TEXT NOT NULL DEFAULT '', os TEXT NOT NULL DEFAULT '',
    role TEXT NOT NULL DEFAULT '', status TEXT NOT NULL DEFAULT 'up', services TEXT NOT NULL DEFAULT '[]',
    created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
    UNIQUE(chat_id, host));
CREATE INDEX IF NOT EXISTS pentest_hosts_chat ON pentest_hosts(chat_id, id);
"#;

fn now() -> String {
    chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, false)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Chat {
    pub id: i64,
    pub title: String,
    pub model: String,
    pub preset_id: Option<i64>,
    pub overrides: Value,
    pub system_prompt: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StoredMessage {
    pub id: i64,
    pub chat_id: i64,
    pub role: String,
    pub content: String,
    pub thinking: Option<String>,
    pub tool_calls: Option<Value>,
    pub tool_name: Option<String>,
    /// Stats, stop reason, tool-call cards, memory lookups: whatever the UI shows.
    pub meta: Value,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Note {
    pub id: i64,
    pub title: String,
    pub body: String,
    pub author: String,
    pub created_at: String,
    pub updated_at: String,
    /// Pinned notes go into every chat's system prompt.
    #[serde(default)]
    pub pinned: bool,
}

/// The model-written summary that stands in for a chat's older messages.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Compaction {
    /// Messages with id <= this are replaced by the summary in the model's context.
    pub upto_message_id: i64,
    pub summary: String,
    pub messages_covered: i64,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NoteHit {
    pub id: i64,
    pub title: String,
    pub snippet: String,
    pub score: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AuditEntry {
    pub id: i64,
    pub ts: String,
    pub chat_id: Option<i64>,
    pub model: Option<String>,
    pub tool: String,
    pub args: Value,
    /// auto (read-only tool) | approved | denied | refused (policy/safeguard)
    pub decision: String,
    pub ok: bool,
    pub result: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Preset {
    pub id: i64,
    pub name: String,
    pub value: Value,
}

fn chat_row(r: &rusqlite::Row) -> rusqlite::Result<Chat> {
    Ok(Chat {
        id: r.get(0)?,
        title: r.get(1)?,
        model: r.get(2)?,
        preset_id: r.get(3)?,
        overrides: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or(Value::Null),
        system_prompt: r.get(5)?,
        created_at: r.get(6)?,
        updated_at: r.get(7)?,
    })
}

fn note_row(r: &rusqlite::Row) -> rusqlite::Result<Note> {
    Ok(Note {
        id: r.get(0)?,
        title: r.get(1)?,
        body: r.get(2)?,
        author: r.get(3)?,
        created_at: r.get(4)?,
        updated_at: r.get(5)?,
        pinned: r.get::<_, i64>(6)? != 0,
    })
}

fn finding_row(r: &rusqlite::Row) -> rusqlite::Result<crate::pentest::Finding> {
    Ok(crate::pentest::Finding {
        id: r.get(0)?,
        chat_id: r.get(1)?,
        severity: r.get(2)?,
        title: r.get(3)?,
        target: r.get(4)?,
        detail: r.get(5)?,
        recommendation: r.get(6)?,
        created_at: r.get(7)?,
    })
}

fn host_row(r: &rusqlite::Row) -> rusqlite::Result<crate::pentest::Host> {
    let svc: String = r.get(7)?;
    Ok(crate::pentest::Host {
        id: r.get(0)?,
        chat_id: r.get(1)?,
        host: r.get(2)?,
        label: r.get(3)?,
        os: r.get(4)?,
        role: r.get(5)?,
        status: r.get(6)?,
        services: serde_json::from_str(&svc).unwrap_or_default(),
        created_at: r.get(8)?,
        updated_at: r.get(9)?,
    })
}

const CHAT_COLS: &str = "id, title, model, preset_id, overrides, system_prompt, created_at, updated_at";

/// Schema changes for databases created by older versions.
fn migrate(c: &Connection) -> rusqlite::Result<()> {
    let has_pinned: bool = c
        .prepare("SELECT 1 FROM pragma_table_info('notes') WHERE name='pinned'")?
        .exists([])?;
    if !has_pinned {
        c.execute_batch("ALTER TABLE notes ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0;")?;
    }
    Ok(())
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        use std::os::unix::fs::PermissionsExt;
        // The database holds every chat and the audit log (commands, written
        // files, what the model read): the user's alone, whatever the umask.
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        let c = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        c.execute_batch(SCHEMA)?;
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let mut p = path.as_os_str().to_owned();
            p.push(suffix);
            let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
        }
        migrate(&c)?;
        Ok(Self { db: Mutex::new(c) })
    }

    pub fn open_in_memory() -> Result<Self> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(SCHEMA)?;
        migrate(&c)?;
        Ok(Self { db: Mutex::new(c) })
    }

    fn with<T>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T> {
        let c = self.db.lock().unwrap();
        Ok(f(&c)?)
    }

    // ---- key/value settings ----

    pub fn get_setting<T: DeserializeOwned + Default>(&self, key: &str) -> Result<T> {
        let v: Option<String> =
            self.with(|c| c.query_row("SELECT value FROM settings WHERE key=?1", [key], |r| r.get(0)).optional())?;
        Ok(match v {
            Some(s) => serde_json::from_str(&s).unwrap_or_default(),
            None => T::default(),
        })
    }

    pub fn set_setting<T: Serialize>(&self, key: &str, value: &T) -> Result<()> {
        let s = serde_json::to_string(value)?;
        self.with(|c| c.execute("INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=?2", params![key, s]))?;
        Ok(())
    }

    // ---- per-model settings ----

    pub fn model_settings(&self, model: &str) -> Result<Option<Value>> {
        let v: Option<String> = self.with(|c| {
            c.query_row("SELECT value FROM model_settings WHERE model=?1", [model], |r| r.get(0)).optional()
        })?;
        Ok(v.and_then(|s| serde_json::from_str(&s).ok()))
    }

    pub fn set_model_settings(&self, model: &str, v: &Value) -> Result<()> {
        let s = serde_json::to_string(v)?;
        self.with(|c| {
            c.execute("INSERT INTO model_settings(model,value) VALUES(?1,?2) ON CONFLICT(model) DO UPDATE SET value=?2", params![model, s])
        })?;
        Ok(())
    }

    pub fn delete_model_settings(&self, model: &str) -> Result<()> {
        self.with(|c| c.execute("DELETE FROM model_settings WHERE model=?1", [model]))?;
        Ok(())
    }

    // ---- presets ----

    pub fn presets(&self) -> Result<Vec<Preset>> {
        self.with(|c| {
            let mut st = c.prepare("SELECT id, name, value FROM presets ORDER BY name")?;
            st.query_map([], |r| {
                Ok(Preset { id: r.get(0)?, name: r.get(1)?, value: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or(Value::Null) })
            })?
            .collect()
        })
    }

    pub fn save_preset(&self, id: Option<i64>, name: &str, value: &Value) -> Result<i64> {
        let s = serde_json::to_string(value)?;
        self.with(|c| match id {
            Some(id) => {
                c.execute("UPDATE presets SET name=?2, value=?3 WHERE id=?1", params![id, name, s])?;
                Ok(id)
            }
            None => {
                c.execute("INSERT INTO presets(name, value) VALUES(?1,?2)", params![name, s])?;
                Ok(c.last_insert_rowid())
            }
        })
    }

    pub fn delete_preset(&self, id: i64) -> Result<()> {
        self.with(|c| c.execute("DELETE FROM presets WHERE id=?1", [id]))?;
        Ok(())
    }

    pub fn preset(&self, id: i64) -> Result<Option<Preset>> {
        Ok(self.presets()?.into_iter().find(|p| p.id == id))
    }

    // ---- chats and messages ----

    pub fn create_chat(&self, title: &str, model: &str, system_prompt: &str) -> Result<Chat> {
        let t = now();
        let id = self.with(|c| {
            c.execute(
                "INSERT INTO chats(title, model, system_prompt, created_at, updated_at) VALUES(?1,?2,?3,?4,?4)",
                params![title, model, system_prompt, t],
            )?;
            Ok(c.last_insert_rowid())
        })?;
        self.chat(id)?.context("chat vanished")
    }

    pub fn chat(&self, id: i64) -> Result<Option<Chat>> {
        self.with(|c| c.query_row(&format!("SELECT {CHAT_COLS} FROM chats WHERE id=?1"), [id], chat_row).optional())
    }

    pub fn chats(&self) -> Result<Vec<Chat>> {
        self.with(|c| {
            let mut st = c.prepare(&format!("SELECT {CHAT_COLS} FROM chats ORDER BY updated_at DESC"))?;
            st.query_map([], chat_row)?.collect()
        })
    }

    pub fn update_chat(&self, chat: &Chat) -> Result<()> {
        let o = serde_json::to_string(&chat.overrides)?;
        self.with(|c| {
            c.execute(
                "UPDATE chats SET title=?2, model=?3, preset_id=?4, overrides=?5, system_prompt=?6, updated_at=?7 WHERE id=?1",
                params![chat.id, chat.title, chat.model, chat.preset_id, o, chat.system_prompt, now()],
            )
        })?;
        Ok(())
    }

    pub fn touch_chat(&self, id: i64) -> Result<()> {
        self.with(|c| c.execute("UPDATE chats SET updated_at=?2 WHERE id=?1", params![id, now()]))?;
        Ok(())
    }

    pub fn delete_chat(&self, id: i64) -> Result<()> {
        self.with(|c| c.execute("DELETE FROM chats WHERE id=?1", [id]))?;
        Ok(())
    }

    pub fn add_message(
        &self,
        chat_id: i64,
        role: &str,
        content: &str,
        thinking: Option<&str>,
        tool_calls: Option<&Value>,
        tool_name: Option<&str>,
        meta: &Value,
    ) -> Result<i64> {
        let tc = tool_calls.map(serde_json::to_string).transpose()?;
        let m = serde_json::to_string(meta)?;
        self.with(|c| {
            c.execute(
                "INSERT INTO messages(chat_id, role, content, thinking, tool_calls, tool_name, meta, created_at)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
                params![chat_id, role, content, thinking, tc, tool_name, m, now()],
            )?;
            Ok(c.last_insert_rowid())
        })
    }

    pub fn messages(&self, chat_id: i64) -> Result<Vec<StoredMessage>> {
        self.with(|c| {
            let mut st = c.prepare(
                "SELECT id, chat_id, role, content, thinking, tool_calls, tool_name, meta, created_at
                 FROM messages WHERE chat_id=?1 ORDER BY id",
            )?;
            st.query_map([chat_id], |r| {
                Ok(StoredMessage {
                    id: r.get(0)?,
                    chat_id: r.get(1)?,
                    role: r.get(2)?,
                    content: r.get(3)?,
                    thinking: r.get(4)?,
                    tool_calls: r.get::<_, Option<String>>(5)?.and_then(|s| serde_json::from_str(&s).ok()),
                    tool_name: r.get(6)?,
                    meta: serde_json::from_str(&r.get::<_, String>(7)?).unwrap_or(Value::Null),
                    created_at: r.get(8)?,
                })
            })?
            .collect()
        })
    }

    /// Merge keys into a message's meta object.
    pub fn merge_message_meta(&self, id: i64, patch: &Value) -> Result<()> {
        let c = self.db.lock().unwrap();
        let cur: String = c.query_row("SELECT meta FROM messages WHERE id=?1", [id], |r| r.get(0))?;
        let mut meta: Value = serde_json::from_str(&cur).unwrap_or_else(|_| serde_json::json!({}));
        if let (Some(m), Some(p)) = (meta.as_object_mut(), patch.as_object()) {
            for (k, v) in p {
                m.insert(k.clone(), v.clone());
            }
        }
        c.execute("UPDATE messages SET meta=?2 WHERE id=?1", params![id, serde_json::to_string(&meta)?])?;
        Ok(())
    }

    /// Remove a message and everything after it (edit / regenerate).
    pub fn truncate_chat_from(&self, chat_id: i64, message_id: i64) -> Result<()> {
        self.with(|c| {
            c.execute("DELETE FROM messages WHERE chat_id=?1 AND id>=?2", params![chat_id, message_id])?;
            // A summary that covered a removed message no longer matches the chat.
            c.execute("DELETE FROM compactions WHERE chat_id=?1 AND upto_message_id>=?2", params![chat_id, message_id])
        })?;
        Ok(())
    }

    // ---- compactions ----

    /// The chat's current summary of older messages, if any.
    pub fn compaction(&self, chat_id: i64) -> Result<Option<Compaction>> {
        self.with(|c| {
            c.query_row(
                "SELECT upto_message_id, summary, messages_covered, created_at FROM compactions
                 WHERE chat_id=?1 ORDER BY id DESC LIMIT 1",
                [chat_id],
                |r| Ok(Compaction { upto_message_id: r.get(0)?, summary: r.get(1)?, messages_covered: r.get(2)?, created_at: r.get(3)? }),
            )
            .optional()
        })
    }

    pub fn set_compaction(&self, chat_id: i64, upto_message_id: i64, summary: &str, messages_covered: i64) -> Result<Compaction> {
        let t = now();
        self.with(|c| {
            c.execute(
                "INSERT INTO compactions(chat_id, upto_message_id, summary, messages_covered, created_at) VALUES(?1,?2,?3,?4,?5)",
                params![chat_id, upto_message_id, summary, messages_covered, t],
            )
        })?;
        Ok(Compaction { upto_message_id, summary: summary.to_string(), messages_covered, created_at: t })
    }

    pub fn clear_compaction(&self, chat_id: i64) -> Result<()> {
        self.with(|c| c.execute("DELETE FROM compactions WHERE chat_id=?1", [chat_id]))?;
        Ok(())
    }

    // ---- notes ----

    pub fn notes(&self) -> Result<Vec<Note>> {
        self.with(|c| {
            let mut st = c.prepare("SELECT id, title, body, author, created_at, updated_at, pinned FROM notes ORDER BY pinned DESC, updated_at DESC")?;
            st.query_map([], note_row)?.collect()
        })
    }

    pub fn note(&self, id: i64) -> Result<Option<Note>> {
        self.with(|c| {
            c.query_row("SELECT id, title, body, author, created_at, updated_at, pinned FROM notes WHERE id=?1", [id], note_row)
                .optional()
        })
    }

    pub fn create_note(&self, title: &str, body: &str, author: &str) -> Result<i64> {
        let t = now();
        self.with(|c| {
            c.execute(
                "INSERT INTO notes(title, body, author, created_at, updated_at) VALUES(?1,?2,?3,?4,?4)",
                params![title, body, author, t],
            )?;
            Ok(c.last_insert_rowid())
        })
    }

    pub fn update_note(&self, id: i64, title: &str, body: &str) -> Result<()> {
        let n = self.with(|c| c.execute("UPDATE notes SET title=?2, body=?3, updated_at=?4 WHERE id=?1", params![id, title, body, now()]))?;
        anyhow::ensure!(n == 1, "no note with id {id}");
        Ok(())
    }

    pub fn set_note_pinned(&self, id: i64, pinned: bool) -> Result<()> {
        // Not an edit: updated_at (and the embedding) stay as they are.
        let n = self.with(|c| c.execute("UPDATE notes SET pinned=?2 WHERE id=?1", params![id, pinned as i64]))?;
        anyhow::ensure!(n == 1, "no note with id {id}");
        Ok(())
    }

    pub fn pinned_notes(&self) -> Result<Vec<Note>> {
        Ok(self.notes()?.into_iter().filter(|n| n.pinned).collect())
    }

    // ---- pentest: findings & topology hosts (per chat) ----

    pub fn add_finding(
        &self,
        chat_id: i64,
        severity: &str,
        title: &str,
        target: &str,
        detail: &str,
        recommendation: &str,
    ) -> Result<crate::pentest::Finding> {
        let t = now();
        let id = self.with(|c| {
            c.execute(
                "INSERT INTO findings(chat_id, severity, title, target, detail, recommendation, created_at)
                 VALUES(?1,?2,?3,?4,?5,?6,?7)",
                params![chat_id, severity, title, target, detail, recommendation, t],
            )?;
            Ok(c.last_insert_rowid())
        })?;
        Ok(crate::pentest::Finding {
            id,
            chat_id,
            severity: severity.to_string(),
            title: title.to_string(),
            target: target.to_string(),
            detail: detail.to_string(),
            recommendation: recommendation.to_string(),
            created_at: t,
        })
    }

    pub fn findings(&self, chat_id: i64) -> Result<Vec<crate::pentest::Finding>> {
        self.with(|c| {
            let mut st = c.prepare(
                "SELECT id, chat_id, severity, title, target, detail, recommendation, created_at
                 FROM findings WHERE chat_id=?1 ORDER BY id",
            )?;
            st.query_map([chat_id], finding_row)?.collect()
        })
    }

    pub fn delete_finding(&self, id: i64) -> Result<()> {
        self.with(|c| c.execute("DELETE FROM findings WHERE id=?1", [id]))?;
        Ok(())
    }

    pub fn clear_findings(&self, chat_id: i64) -> Result<()> {
        self.with(|c| c.execute("DELETE FROM findings WHERE chat_id=?1", [chat_id]))?;
        Ok(())
    }

    pub fn upsert_host(
        &self,
        chat_id: i64,
        host: &str,
        label: &str,
        os: &str,
        role: &str,
        status: &str,
        services: &[crate::pentest::Service],
    ) -> Result<crate::pentest::Host> {
        let t = now();
        let svc = serde_json::to_string(services).unwrap_or_else(|_| "[]".into());
        self.with(|c| {
            c.execute(
                "INSERT INTO pentest_hosts(chat_id, host, label, os, role, status, services, created_at, updated_at)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?8)
                 ON CONFLICT(chat_id, host) DO UPDATE SET
                   label=?3, os=?4, role=?5, status=?6, services=?7, updated_at=?8",
                params![chat_id, host, label, os, role, status, svc, t],
            )
        })?;
        let hosts = self.hosts(chat_id)?;
        hosts
            .into_iter()
            .find(|h| h.host == host)
            .context("host vanished after upsert")
    }

    pub fn hosts(&self, chat_id: i64) -> Result<Vec<crate::pentest::Host>> {
        self.with(|c| {
            let mut st = c.prepare(
                "SELECT id, chat_id, host, label, os, role, status, services, created_at, updated_at
                 FROM pentest_hosts WHERE chat_id=?1 ORDER BY id",
            )?;
            st.query_map([chat_id], host_row)?.collect()
        })
    }

    pub fn clear_hosts(&self, chat_id: i64) -> Result<()> {
        self.with(|c| c.execute("DELETE FROM pentest_hosts WHERE chat_id=?1", [chat_id]))?;
        Ok(())
    }

    pub fn delete_note(&self, id: i64) -> Result<()> {
        self.with(|c| c.execute("DELETE FROM notes WHERE id=?1", [id]))?;
        Ok(())
    }

    /// Full-text search (BM25). The query is turned into an OR of quoted terms so
    /// model-written queries can't produce FTS5 syntax errors.
    pub fn search_notes(&self, query: &str, limit: usize) -> Result<Vec<NoteHit>> {
        let terms: Vec<String> = query
            .split(|c: char| !c.is_alphanumeric())
            .filter(|t| t.len() > 1)
            .map(|t| format!("\"{}\"", t.to_lowercase()))
            .collect();
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        let q = terms.join(" OR ");
        self.with(|c| {
            let mut st = c.prepare(
                "SELECT n.id, n.title, snippet(notes_fts, 1, '[', ']', '…', 24), bm25(notes_fts, 4.0, 1.0)
                 FROM notes_fts JOIN notes n ON n.id = notes_fts.rowid
                 WHERE notes_fts MATCH ?1 ORDER BY 4 LIMIT ?2",
            )?;
            st.query_map(params![q, limit as i64], |r| {
                Ok(NoteHit { id: r.get(0)?, title: r.get(1)?, snippet: r.get(2)?, score: -r.get::<_, f64>(3)? })
            })?
            .collect()
        })
    }

    pub fn set_note_embedding(&self, note_id: i64, model: &str, vec: &[f32]) -> Result<()> {
        let blob: Vec<u8> = vec.iter().flat_map(|f| f.to_le_bytes()).collect();
        self.with(|c| {
            c.execute(
                "INSERT INTO note_embeddings(note_id, model, vec, updated_at) VALUES(?1,?2,?3,?4)
                 ON CONFLICT(note_id) DO UPDATE SET model=?2, vec=?3, updated_at=?4",
                params![note_id, model, blob, now()],
            )
        })?;
        Ok(())
    }

    /// (note_id, vector) for notes embedded with `model` and not edited since.
    pub fn note_embeddings(&self, model: &str) -> Result<Vec<(i64, Vec<f32>)>> {
        self.with(|c| {
            let mut st = c.prepare(
                "SELECT e.note_id, e.vec FROM note_embeddings e JOIN notes n ON n.id=e.note_id
                 WHERE e.model=?1 AND e.updated_at >= n.updated_at",
            )?;
            st.query_map([model], |r| {
                let b: Vec<u8> = r.get(1)?;
                Ok((r.get(0)?, b.chunks_exact(4).map(|x| f32::from_le_bytes([x[0], x[1], x[2], x[3]])).collect()))
            })?
            .collect()
        })
    }

    /// Notes whose embedding is missing or stale for `model`.
    pub fn notes_needing_embedding(&self, model: &str) -> Result<Vec<Note>> {
        self.with(|c| {
            let mut st = c.prepare(
                "SELECT n.id, n.title, n.body, n.author, n.created_at, n.updated_at, n.pinned FROM notes n
                 LEFT JOIN note_embeddings e ON e.note_id=n.id AND e.model=?1
                 WHERE e.note_id IS NULL OR e.updated_at < n.updated_at",
            )?;
            st.query_map([model], note_row)?.collect()
        })
    }

    // ---- audit log ----

    pub fn audit(&self, chat_id: Option<i64>, model: Option<&str>, tool: &str, args: &Value, decision: &str, ok: bool, result: &str) -> Result<()> {
        let a = serde_json::to_string(args)?;
        // Keep the log readable: results are stored capped.
        let r: String = result.chars().take(4000).collect();
        self.with(|c| {
            c.execute(
                "INSERT INTO audit(ts, chat_id, model, tool, args, decision, ok, result) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
                params![now(), chat_id, model, tool, a, decision, ok, r],
            )
        })?;
        Ok(())
    }

    pub fn audit_entries(&self, limit: usize, filter: Option<&str>) -> Result<Vec<AuditEntry>> {
        let like = format!("%{}%", filter.unwrap_or(""));
        self.with(|c| {
            let mut st = c.prepare(
                "SELECT id, ts, chat_id, model, tool, args, decision, ok, result FROM audit
                 WHERE tool LIKE ?1 OR args LIKE ?1 OR result LIKE ?1 OR decision LIKE ?1
                 ORDER BY id DESC LIMIT ?2",
            )?;
            st.query_map(params![like, limit as i64], |r| {
                Ok(AuditEntry {
                    id: r.get(0)?,
                    ts: r.get(1)?,
                    chat_id: r.get(2)?,
                    model: r.get(3)?,
                    tool: r.get(4)?,
                    args: serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or(Value::Null),
                    decision: r.get(6)?,
                    ok: r.get(7)?,
                    result: r.get(8)?,
                })
            })?
            .collect()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_fts_and_embeddings() {
        let s = Store::open_in_memory().unwrap();
        let a = s.create_note("Garden watering", "The garden uses a drip line on a timer called aqua.", "user").unwrap();
        s.create_note("Shopping", "eggs, milk", "user").unwrap();
        let hits = s.search_notes("how does the garden get watered?", 5).unwrap();
        assert_eq!(hits.first().map(|h| h.id), Some(a));
        assert!(s.search_notes("\"; DROP TABLE notes; --", 5).is_ok());
        s.set_note_embedding(a, "emb", &[0.5, -1.0]).unwrap();
        assert_eq!(s.note_embeddings("emb").unwrap(), vec![(a, vec![0.5, -1.0])]);
        assert_eq!(s.notes_needing_embedding("emb").unwrap().len(), 1);
        s.update_note(a, "Garden watering", "now aqua-two").unwrap();
        assert!(s.search_notes("aqua-two", 5).unwrap().iter().any(|h| h.id == a));
    }

    #[test]
    fn chats_messages_audit() {
        let s = Store::open_in_memory().unwrap();
        let c = s.create_chat("t", "qwen3:8b", "").unwrap();
        let m1 = s.add_message(c.id, "user", "hi", None, None, None, &serde_json::json!({})).unwrap();
        s.add_message(c.id, "assistant", "hello", Some("thinking"), None, None, &serde_json::json!({"x": 1})).unwrap();
        assert_eq!(s.messages(c.id).unwrap().len(), 2);
        s.truncate_chat_from(c.id, m1).unwrap();
        assert!(s.messages(c.id).unwrap().is_empty());
        s.audit(Some(c.id), Some("m"), "read_file", &serde_json::json!({"path": "/x"}), "auto", true, "ok").unwrap();
        assert_eq!(s.audit_entries(10, Some("read")).unwrap().len(), 1);
    }
}
