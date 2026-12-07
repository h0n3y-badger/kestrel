//! Filesystem tools: read-only list/read/search everywhere the denylist allows,
//! and writes inside the allowlist, prepared as a diff for the user to approve.

use super::policy::Policy;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

pub const MAX_READ_BYTES: u64 = 256 * 1024;
/// Largest file write_file overwrites (its old content goes into the diff).
pub const MAX_WRITE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_LIST: usize = 500;
const MAX_MATCHES: usize = 200;
const MAX_SEARCH_FILE: u64 = 2 * 1024 * 1024;
const MAX_SEARCH_FILES: usize = 20_000;

pub(super) fn is_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(8192).any(|b| *b == 0)
}

pub fn list_dir(policy: &Policy, raw: &str, cwd: &Path) -> Result<String> {
    let dir = policy.check_read(raw, cwd)?;
    if !dir.is_dir() {
        bail!("{} is not a directory", dir.display());
    }
    let mut entries: Vec<_> = std::fs::read_dir(&dir)?.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    let mut out = format!("{}:\n", dir.display());
    let (mut shown, mut hidden) = (0, 0);
    for e in entries {
        if policy.is_hidden(&e.path()) {
            hidden += 1;
            continue;
        }
        if shown == MAX_LIST {
            let _ = writeln!(out, "… more entries not shown");
            break;
        }
        let md = e.metadata();
        let kind = match e.file_type() {
            Ok(t) if t.is_symlink() => "link",
            Ok(t) if t.is_dir() => "dir ",
            _ => "file",
        };
        let size = md.map(|m| m.len()).unwrap_or(0);
        let _ = writeln!(out, "{kind} {:>10}  {}", if kind == "file" { size.to_string() } else { "-".into() }, e.file_name().to_string_lossy());
        shown += 1;
    }
    if hidden > 0 {
        let _ = writeln!(out, "({hidden} entries hidden by the denylist)");
    }
    Ok(out)
}

/// How read_file shows a line: `00012| text`. Zero-padded with a clear
/// separator: with a right-aligned number ("   12  text") small models drop the
/// digits but keep the padding, and their edit_file text gains indentation.
pub fn numbered(n: usize, line: &str) -> String {
    format!("{n:05}| {line}")
}

/// Line number and text of a line in read_file's format (or the older
/// `   12  text` / tab forms models sometimes produce). None for other lines.
pub fn split_numbered(line: &str) -> Option<(usize, &str)> {
    let t = line.trim_start();
    let digits = t.find(|c: char| !c.is_ascii_digit()).filter(|d| *d > 0)?;
    let n = t[..digits].parse().ok()?;
    let rest = &t[digits..];
    let text = ["| ", "|", "  ", "\t"].iter().find_map(|sep| rest.strip_prefix(sep))?;
    Some((n, text))
}

pub fn read_file(policy: &Policy, raw: &str, cwd: &Path, offset_line: usize, max_lines: usize) -> Result<String> {
    let path = policy.check_read(raw, cwd)?;
    if path.is_dir() {
        bail!("{} is a directory; use list_dir", path.display());
    }
    let (bytes, len) = super::safeio::read_capped(&path, MAX_READ_BYTES)?.ok_or_else(|| anyhow::anyhow!("{} does not exist", path.display()))?;
    if is_binary(&bytes) {
        bail!("{} looks like a binary file ({len} bytes)", path.display());
    }
    let text = String::from_utf8_lossy(&bytes);
    let max_lines = if max_lines == 0 { 2000 } else { max_lines };
    let lines: Vec<&str> = text.lines().collect();
    let start = offset_line.saturating_sub(1).min(lines.len());
    let end = (start + max_lines).min(lines.len());
    // Which file this is: parallel results aren't labelled in every chat
    // template (gpt-oss's), and two read_file results look alike otherwise.
    let shown = crate::engine::display_path(&path, policy.home());
    let total = if len > MAX_READ_BYTES { format!("{}+", lines.len()) } else { lines.len().to_string() };
    let mut out = if lines.is_empty() {
        format!("{shown} is empty\n")
    } else if start >= end {
        format!("{shown}: no lines from {offset_line} on (the file has {total} lines)\n")
    } else {
        format!("{shown}, lines {}–{end} of {total}:\n", start + 1)
    };
    for (i, l) in lines[start..end].iter().enumerate() {
        out.push_str(&numbered(start + i + 1, l));
        out.push('\n');
    }
    if end < lines.len() || len > MAX_READ_BYTES {
        let _ = writeln!(out, "… truncated (file has {} bytes; read more with offset_line={})", len, end + 1);
    }
    Ok(out)
}

pub fn search_files(policy: &Policy, raw_root: &str, cwd: &Path, query: &str, is_regex: bool, glob: Option<&str>) -> Result<String> {
    let root = policy.check_read(raw_root, cwd)?;
    let re = if is_regex { regex::Regex::new(query)? } else { regex::Regex::new(&format!("(?i){}", regex::escape(query)))? };
    let glob = match glob.filter(|g| !g.is_empty()) {
        Some(g) => Some(globset::Glob::new(g)?.compile_matcher()),
        None => None,
    };
    let mut out = String::new();
    let mut matches = 0;
    let walker = ignore::WalkBuilder::new(&root).hidden(false).follow_links(false).build();
    for (i, e) in walker.flatten().enumerate() {
        if i > MAX_SEARCH_FILES || matches >= MAX_MATCHES {
            let _ = writeln!(out, "… search stopped early (limit reached)");
            break;
        }
        let p = e.path();
        if !e.file_type().is_some_and(|t| t.is_file()) || policy.is_hidden(p) {
            continue;
        }
        if let Some(g) = &glob {
            if !g.is_match(p.file_name().unwrap_or_default()) && !g.is_match(p) {
                continue;
            }
        }
        if e.metadata().map(|m| m.len() > MAX_SEARCH_FILE).unwrap_or(true) {
            continue;
        }
        let Ok(Some((bytes, _))) = super::safeio::read_capped(p, MAX_SEARCH_FILE) else { continue };
        if is_binary(&bytes) {
            continue;
        }
        for (n, line) in String::from_utf8_lossy(&bytes).lines().enumerate() {
            if re.is_match(line) {
                let l: String = line.trim().chars().take(200).collect();
                let _ = writeln!(out, "{}:{}: {l}", p.display(), n + 1);
                matches += 1;
                if matches >= MAX_MATCHES {
                    break;
                }
            }
        }
    }
    if out.is_empty() {
        out = "no matches".into();
    }
    Ok(out)
}

/// A write waiting for the user's approval.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingWrite {
    pub path: PathBuf,
    pub existed: bool,
    pub diff: String,
    pub new_content: String,
    /// Hash of the file when the diff was made; the write is refused if it changed.
    old_hash: Option<u64>,
}

fn hash_bytes(b: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    b.hash(&mut h);
    h.finish()
}

pub fn unified_diff(old: &str, new: &str, path: &str) -> String {
    similar::TextDiff::from_lines(old, new)
        .unified_diff()
        .context_radius(3)
        .header(&format!("a/{path}"), &format!("b/{path}"))
        .to_string()
}

pub fn prepare_write(policy: &Policy, raw: &str, cwd: &Path, content: &str) -> Result<PendingWrite> {
    let path = policy.check_write(raw, cwd)?;
    let old = super::safeio::read_whole(&path, MAX_WRITE_BYTES)?;
    pending_write(path, old.as_deref(), content)
}

/// The pending write of `content` to `path` (already checked with
/// `Policy::check_write`), given the file's bytes as they were read (`None` =
/// the file doesn't exist). The commit is refused if the file no longer has
/// exactly these bytes, so a caller that derived `content` from `old` can't
/// silently overwrite a change made in between.
pub(super) fn pending_write(path: PathBuf, old: Option<&[u8]>, content: &str) -> Result<PendingWrite> {
    let (existed, old, old_hash) = match old {
        Some(b) => {
            if is_binary(b) {
                bail!("refusing to overwrite binary file {}", path.display());
            }
            (true, String::from_utf8_lossy(b).into_owned(), Some(hash_bytes(b)))
        }
        None => (false, String::new(), None),
    };
    let diff = unified_diff(&old, content, &path.display().to_string());
    Ok(PendingWrite { path, existed, diff, new_content: content.to_string(), old_hash })
}

/// Perform an approved write. Re-checks the policy and that the file is unchanged.
pub fn commit_write(policy: &Policy, w: &PendingWrite) -> Result<String> {
    let path = policy.check_write(&w.path.to_string_lossy(), Path::new("/"))?;
    if path != w.path {
        bail!("path changed since approval (now resolves to {})", path.display());
    }
    let now = super::safeio::read_whole(&path, MAX_WRITE_BYTES)?.map(|b| hash_bytes(&b));
    if now != w.old_hash {
        bail!("{} changed after the diff was shown; not writing", path.display());
    }
    let dir = path.parent().ok_or_else(|| anyhow::anyhow!("no parent directory"))?;
    std::fs::create_dir_all(dir)?;
    // Parent dirs we just created must still resolve inside the allowlist.
    policy.check_write(&path.to_string_lossy(), Path::new("/"))?;
    // Through the parent directory's handle, refusing symlinks on the way (a
    // command in the sandboxed shell could swap a directory for a link).
    super::safeio::write_atomic(&path, w.new_content.as_bytes())?;
    Ok(format!("wrote {} bytes to {}", w.new_content.len(), path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::policy::PolicyConfig;

    #[test]
    fn write_outside_allowlist_is_refused_and_inside_works() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().canonicalize().unwrap();
        std::fs::create_dir_all(home.join("work")).unwrap();
        std::fs::create_dir_all(home.join("docs")).unwrap();
        std::fs::write(home.join("docs/plan.txt"), "original").unwrap();
        let cfg = PolicyConfig { write_allow: vec!["~/work".into()], ..Default::default() };
        let p = Policy::with_home(&cfg, home.clone()).unwrap();

        let err = prepare_write(&p, "~/docs/plan.txt", &home, "pwned").unwrap_err().to_string();
        assert!(err.contains("outside the write allowlist"), "{err}");
        assert_eq!(std::fs::read_to_string(home.join("docs/plan.txt")).unwrap(), "original");

        let w = prepare_write(&p, "~/work/notes/a.txt", &home, "hello\n").unwrap();
        assert!(w.diff.contains("+hello"));
        commit_write(&p, &w).unwrap();
        assert_eq!(std::fs::read_to_string(home.join("work/notes/a.txt")).unwrap(), "hello\n");

        // File changed between diff and approval: refuse.
        let w = prepare_write(&p, "~/work/notes/a.txt", &home, "v2\n").unwrap();
        std::fs::write(home.join("work/notes/a.txt"), "edited meanwhile\n").unwrap();
        assert!(commit_write(&p, &w).is_err());
    }

    #[test]
    fn read_tools_hide_denied() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().canonicalize().unwrap();
        std::fs::create_dir_all(home.join("p")).unwrap();
        std::fs::write(home.join("p/.env"), "API_KEY=topsecret").unwrap();
        std::fs::write(home.join("p/app.py"), "API_KEY = os.environ['API_KEY']").unwrap();
        let p = Policy::with_home(&PolicyConfig::default(), home.clone()).unwrap();
        let ls = list_dir(&p, "~/p", &home).unwrap();
        assert!(ls.contains("app.py") && !ls.contains(".env") && ls.contains("hidden by the denylist"));
        let s = search_files(&p, "~/p", &home, "API_KEY", false, None).unwrap();
        assert!(s.contains("app.py") && !s.contains("topsecret"), "{s}");
        assert!(read_file(&p, "~/p/.env", &home, 1, 0).is_err());
        assert!(read_file(&p, "~/p/app.py", &home, 1, 0).unwrap().contains("os.environ"));
    }
}
