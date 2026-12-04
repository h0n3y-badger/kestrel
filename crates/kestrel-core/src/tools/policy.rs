//! Path policy for model tools: a read denylist and a write allowlist.
//!
//! Every path is resolved to its canonical form (symlinks followed) before it is
//! checked, and checked again in its as-given absolute form, so a symlink can't
//! be used to get from an allowed place into a denied one.

use anyhow::{Result, anyhow, bail};
use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

/// Secrets denied by default. `~` is the home directory. A pattern without glob
/// characters covers that path and everything below it.
pub const DEFAULT_DENY: &[&str] = &[
    "~/.ssh",
    "~/.config/age",
    "~/.gnupg",
    "~/notes",
    "**/.env",
    "**/.env.*",
    "**/*.env",
    // browser profiles
    "~/.mozilla",
    "~/.librewolf",
    "~/.floorp",
    "~/.waterfox",
    "~/.zen",
    "~/.thunderbird",
    "~/.cache/mozilla",
    "~/.cache/librewolf",
    "~/.cache/floorp",
    "~/.config/chromium",
    "~/.config/google-chrome",
    "~/.config/BraveSoftware",
    "~/.config/vivaldi",
    "~/.config/microsoft-edge",
    "~/.local/share/torbrowser",
    "~/.var/app/*/.mozilla",
    "~/.var/app/*/.librewolf",
    "~/.var/app/*/config/chromium",
    "~/.var/app/*/config/google-chrome",
    // credentials and tokens
    "~/.password-store",
    "~/.local/share/keyrings",
    "~/.netrc",
    "~/.git-credentials",
    "~/.config/gh",
    "~/.aws",
    "~/.kube",
    "~/.docker/config.json",
    "~/.claude",
    "~/.config/legcord",
    "~/.config/discord",
    "~/.config/Signal",
    "~/.local/share/kestrel",
    "~/.cache/huggingface",
    "**/id_rsa*",
    "**/id_ed25519*",
    "**/id_ecdsa*",
    "**/*.key",
    "/etc/shadow",
    "/etc/gshadow",
    "/etc/doas.conf",
];

/// Denied even when the user's list leaves them out (saved lists predate them):
/// Kestrel's data dir (HF token, database) and the Hugging Face home (CLI token,
/// stored_tokens). Directories, so the shell sandbox masks them with a tmpfs.
/// The actual locations (XDG/HF env overrides) are added by `hf_auth::protected_paths`.
pub const ALWAYS_DENY: &[&str] = &["~/.local/share/kestrel", "~/.cache/huggingface"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PolicyConfig {
    pub read_deny: Vec<String>,
    pub write_allow: Vec<String>,
}

impl Default for PolicyConfig {
    fn default() -> Self {
        Self { read_deny: DEFAULT_DENY.iter().map(|s| s.to_string()).collect(), write_allow: Vec::new() }
    }
}

pub struct Policy {
    home: PathBuf,
    deny_patterns: Vec<String>,
    deny: GlobSet,
    /// Literal (non-glob) deny entries, expanded; masked in the shell sandbox.
    deny_literals: Vec<PathBuf>,
    write_allow: Vec<PathBuf>,
}

fn has_glob(s: &str) -> bool {
    s.contains(['*', '?', '[', '{'])
}

pub fn expand_home(p: &str, home: &Path) -> PathBuf {
    if p == "~" {
        home.to_path_buf()
    } else if let Some(rest) = p.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(p)
    }
}

/// Make absolute and remove `.`/`..` without touching the filesystem.
pub fn lexical_normalize(p: &Path, cwd: &Path) -> PathBuf {
    let abs = if p.is_absolute() { p.to_path_buf() } else { cwd.join(p) };
    let mut out = PathBuf::new();
    for c in abs.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Canonical path of `p`; for a path that doesn't exist yet, canonicalize the
/// deepest existing ancestor and append the rest.
pub fn resolve(p: &Path) -> Result<PathBuf> {
    if let Ok(c) = p.canonicalize() {
        return Ok(c);
    }
    let mut existing = p.to_path_buf();
    let mut tail = Vec::new();
    while !existing.exists() {
        let name = existing.file_name().ok_or_else(|| anyhow!("bad path {}", p.display()))?.to_owned();
        tail.push(name);
        if !existing.pop() {
            bail!("bad path {}", p.display());
        }
    }
    let mut c = existing.canonicalize()?;
    for t in tail.iter().rev() {
        c.push(t);
    }
    Ok(c)
}

impl Policy {
    pub fn new(cfg: &PolicyConfig) -> Result<Self> {
        let home = dirs::home_dir().ok_or_else(|| anyhow!("no home directory"))?;
        Self::with_home(cfg, home)
    }

    pub fn with_home(cfg: &PolicyConfig, home: PathBuf) -> Result<Self> {
        let mut b = GlobSetBuilder::new();
        let mut deny_literals = Vec::new();
        for pat in cfg.read_deny.iter().map(String::as_str).chain(ALWAYS_DENY.iter().copied()) {
            let pat = pat.trim();
            if pat.is_empty() {
                continue;
            }
            let expanded = expand_home(pat, &home).to_string_lossy().into_owned();
            if !has_glob(pat) {
                deny_literals.push(PathBuf::from(&expanded));
            }
            b.add(Glob::new(&expanded)?);
            b.add(Glob::new(&format!("{}/**", expanded.trim_end_matches('/')))?);
        }
        // Real locations of the token stores (absolute; escaped, matched literally).
        let protected = crate::hf_auth::protected_paths(&home);
        for p in &protected {
            let s = globset::escape(&p.to_string_lossy());
            b.add(Glob::new(&s)?);
            b.add(Glob::new(&format!("{}/**", s.trim_end_matches('/')))?);
            deny_literals.push(p.clone());
        }
        let mut write_allow = Vec::new();
        for d in &cfg.write_allow {
            let d = d.trim();
            if d.is_empty() {
                continue;
            }
            // Allowlisted dirs that don't exist yet are kept lexically; resolve() at use.
            let p = expand_home(d, &home);
            write_allow.push(resolve(&p).unwrap_or(p));
        }
        // Same order as the globs above (two per entry), for `denied_by`.
        let deny_patterns = cfg
            .read_deny
            .iter()
            .cloned()
            .chain(ALWAYS_DENY.iter().map(|s| s.to_string()))
            .chain(protected.iter().map(|p| p.display().to_string()))
            .collect();
        Ok(Self { home, deny_patterns, deny: b.build()?, deny_literals, write_allow })
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn deny_literals(&self) -> &[PathBuf] {
        &self.deny_literals
    }

    fn denied_by(&self, p: &Path) -> Option<String> {
        let matches = self.deny.matches(p);
        // Each pattern was added twice (itself and /**).
        matches.first().map(|i| self.deny_patterns.iter().filter(|s| !s.trim().is_empty()).nth(i / 2).cloned().unwrap_or_default())
    }

    /// Check a path for reading. Returns the canonical path to use.
    pub fn check_read(&self, raw: &str, cwd: &Path) -> Result<PathBuf> {
        let given = lexical_normalize(&expand_home(raw, &self.home), cwd);
        if let Some(pat) = self.denied_by(&given) {
            bail!("access denied: {} matches denylist entry {pat}", given.display());
        }
        let canon = resolve(&given)?;
        if let Some(pat) = self.denied_by(&canon) {
            bail!("access denied: {} (resolves to {}) matches denylist entry {pat}", given.display(), canon.display());
        }
        Ok(canon)
    }

    /// True if a path met while listing or searching should be hidden.
    pub fn is_hidden(&self, p: &Path) -> bool {
        self.denied_by(p).is_some() || p.canonicalize().map(|c| self.denied_by(&c).is_some()).unwrap_or(false)
    }

    /// Check a path for writing: must resolve inside an allowlisted directory and not
    /// be denied. Returns the canonical target path.
    pub fn check_write(&self, raw: &str, cwd: &Path) -> Result<PathBuf> {
        let canon = self.check_read(raw, cwd)?;
        if canon.is_dir() {
            bail!("{} is a directory", canon.display());
        }
        let inside = self.write_allow.iter().any(|dir| {
            let dir = resolve(dir).unwrap_or_else(|_| dir.clone());
            canon.starts_with(&dir) && canon != dir
        });
        if !inside {
            if self.write_allow.is_empty() {
                bail!("write refused: no write directories are allowlisted (Settings → Tools)");
            }
            bail!(
                "write refused: {} is outside the write allowlist ({})",
                canon.display(),
                self.write_allow.iter().map(|d| d.display().to_string()).collect::<Vec<_>>().join(", ")
            );
        }
        Ok(canon)
    }

    /// Check a directory that files may be written in (a workspace): it must
    /// exist, not be denied, and be an allowlisted directory or inside one.
    /// Returns the canonical path.
    pub fn check_write_dir(&self, raw: &str, cwd: &Path) -> Result<PathBuf> {
        let canon = self.check_read(raw, cwd)?;
        if !canon.is_dir() {
            bail!("{} is not a directory", canon.display());
        }
        let inside = self.write_allow.iter().any(|dir| {
            let dir = resolve(dir).unwrap_or_else(|_| dir.clone());
            canon.starts_with(&dir)
        });
        if !inside {
            bail!("{} is outside the write allowlist", canon.display());
        }
        Ok(canon)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(home: &Path, allow: &[&str]) -> Policy {
        let cfg = PolicyConfig {
            read_deny: DEFAULT_DENY.iter().map(|s| s.to_string()).collect(),
            write_allow: allow.iter().map(|s| s.to_string()).collect(),
        };
        Policy::with_home(&cfg, home.to_path_buf()).unwrap()
    }

    #[test]
    fn hf_tokens_denied_even_with_an_empty_list() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        std::fs::create_dir_all(h.join(".cache/huggingface")).unwrap();
        std::fs::create_dir_all(h.join(".local/share/kestrel")).unwrap();
        std::fs::write(h.join(".cache/huggingface/token"), "hf_x").unwrap();
        std::fs::write(h.join(".local/share/kestrel/hf_token"), "hf_x").unwrap();
        let p = Policy::with_home(&PolicyConfig { read_deny: vec![], write_allow: vec![] }, h.to_path_buf()).unwrap();
        assert!(p.check_read("~/.cache/huggingface/token", h).is_err());
        assert!(p.check_read(".local/share/kestrel/hf_token", h).is_err());
        assert!(p.check_read("~/.cache/huggingface/stored_tokens", h).is_err());
        assert!(p.check_read(".local/share/kestrel/.hf_token.AbC123", h).is_err());
        // Whole directories, so the shell sandbox masks them with a tmpfs.
        assert!(p.deny_literals().iter().any(|l| l == &h.join(".cache/huggingface")));
        assert!(p.deny_literals().iter().any(|l| l == &h.join(".local/share/kestrel")));
        for real in crate::hf_auth::protected_paths(h) {
            assert!(p.deny_literals().contains(&real), "{}", real.display());
        }
    }

    #[test]
    fn denies_secrets_and_symlinks_into_them() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().canonicalize().unwrap();
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::write(home.join(".ssh/id_ed25519"), "secret").unwrap();
        std::fs::create_dir_all(home.join("proj")).unwrap();
        std::fs::write(home.join("proj/.env"), "TOKEN=1").unwrap();
        std::fs::write(home.join("proj/main.rs"), "fn main(){}").unwrap();
        std::os::unix::fs::symlink(home.join(".ssh"), home.join("proj/keys")).unwrap();
        let p = policy(&home, &[]);
        assert!(p.check_read("~/.ssh/id_ed25519", &home).is_err());
        assert!(p.check_read("proj/.env", &home).is_err());
        assert!(p.check_read("proj/keys/id_ed25519", &home).is_err(), "symlink into ~/.ssh must be denied");
        assert!(p.check_read("proj/../.ssh/id_ed25519", &home).is_err());
        assert!(p.check_read("~/notes/x.md", &home).is_err());
        assert!(p.check_read("proj/main.rs", &home).is_ok());
    }

    #[test]
    fn writes_only_inside_allowlist() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().canonicalize().unwrap();
        std::fs::create_dir_all(home.join("work")).unwrap();
        std::fs::create_dir_all(home.join("other")).unwrap();
        std::os::unix::fs::symlink(home.join("other"), home.join("work/escape")).unwrap();
        let p = policy(&home, &["~/work"]);
        assert!(p.check_write("~/work/a.txt", &home).is_ok());
        assert!(p.check_write("~/work/new/dir/a.txt", &home).is_ok());
        let e = p.check_write("~/other/a.txt", &home).unwrap_err().to_string();
        assert!(e.contains("outside the write allowlist"), "{e}");
        assert!(p.check_write("~/work/escape/a.txt", &home).is_err(), "symlink out of allowlist");
        assert!(p.check_write("~/work/../other/a.txt", &home).is_err());
        assert!(p.check_write("~/work/.env", &home).is_err(), "denylist wins inside allowlist");
        assert!(p.check_write("~/work", &home).is_err());
        let none = policy(&home, &[]);
        assert!(none.check_write("~/work/a.txt", &home).is_err());
    }
}
