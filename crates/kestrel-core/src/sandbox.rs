//! Sandboxed shell for model-requested commands (bubblewrap).
//!
//! Inside the sandbox:
//! * the whole filesystem is read-only (`--ro-bind / /`), with a small private `/tmp`;
//! * the home directory is an empty tmpfs: only toolchain directories
//!   ([`ShellConfig::home_visible`]), the working directory and the writable
//!   workspace are bound back, so secrets in home are hidden by default rather
//!   than masked one by one;
//! * every repository inside the writable workspace stays read-only (`.git`),
//!   and a `.git` the command creates is renamed afterwards, since git would run
//!   its hooks and config outside the sandbox;
//! * nested user namespaces are disabled (`--disable-userns`) and every tmpfs
//!   has a size limit;
//! * there is no network: a fresh network namespace has only a down-ish loopback,
//!   and abstract unix sockets are per-namespace too;
//! * `/run` is an empty tmpfs, so path unix sockets (D-Bus, Wayland, Docker, agents)
//!   can't be reached either;
//! * denylisted secrets are masked (directories with an empty tmpfs, files with /dev/null);
//! * no-new-privs is set, so setuid helpers (doas, sudo) can't elevate;
//! * rlimits cap processes, memory and CPU time, and a wall-clock timeout kills it.

use crate::tools::policy::Policy;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ShellConfig {
    pub enabled: bool,
    pub timeout_secs: u64,
    pub max_output_bytes: usize,
    /// Working directory for commands (default: home).
    pub cwd: String,
    pub tmp_size_mb: u64,
    pub max_memory_mb: u64,
    /// Extra processes allowed on top of what the user already runs.
    pub max_extra_processes: u64,
    /// Paths in the home directory the shell can see (read-only). Everything
    /// else in home is hidden, apart from the working directory and the
    /// writable workspace. Denylisted paths inside these stay masked.
    pub home_visible: Vec<String>,
}

/// Toolchains and their caches: what builds and tests need from home.
pub const DEFAULT_HOME_VISIBLE: &[&str] = &[
    "~/.cargo/bin",
    "~/.cargo/registry",
    "~/.cargo/git",
    "~/.rustup",
    "~/.local/bin",
    "~/.local/lib",
    "~/.npm",
    "~/.bun",
    "~/.deno",
    "~/.nvm",
    "~/.pyenv",
    "~/go",
    "~/.cache/go-build",
    "~/.cache/pip",
    "~/.gitconfig",
    "~/.config/git/config",
    "~/.config/git/ignore",
];

impl Default for ShellConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            timeout_secs: 30,
            max_output_bytes: 64 * 1024,
            cwd: "~".into(),
            tmp_size_mb: 64,
            max_memory_mb: 4096,
            max_extra_processes: 128,
            home_visible: DEFAULT_HOME_VISIBLE.iter().map(|s| s.to_string()).collect(),
        }
    }
}

/// Most entries the secret scan walks (working directory + workspace) before it
/// refuses to run: an incomplete scan could leave a secret unmasked.
const SCAN_MAX_ENTRIES: usize = 400_000;
/// Directories the scan doesn't descend into: build output and dependency
/// trees (not the user's secrets), and repositories' object stores.
const SCAN_SKIP_DIRS: &[&str] = &["target", "node_modules", ".git", ".venv", "venv", "__pycache__", ".cache", "dist", "build", ".gradle", ".next"];

/// Files at the top of the workspace that tools outside the sandbox run or
/// read as instructions (git, editors, direnv, build tools, coding agents).
/// The shell may change them; the user is told when it does.
const EXEC_SURFACE: &[&str] = &[
    ".envrc", ".env.local", ".vscode", ".idea", ".zed", ".helix", ".nvim.lua", ".exrc", ".claude", ".mcp.json", ".cursor",
    ".cargo", "build.rs", "rust-toolchain", "rust-toolchain.toml", "Makefile", "makefile", "GNUmakefile", "justfile",
    "package.json", ".npmrc", ".yarnrc", ".yarnrc.yml", ".pnpmfile.cjs", "pyproject.toml", "setup.py", "setup.cfg", "conftest.py",
    "tox.ini", "noxfile.py", ".pre-commit-config.yaml", ".husky", ".githooks", ".gitattributes", ".gitmodules", ".github",
    ".gitlab-ci.yml", "AGENTS.md", "CLAUDE.md", ".kestrel.md", "GEMINI.md", ".cursorrules", ".clinerules", ".windsurfrules",
    "flake.nix", "shell.nix", ".tool-versions", ".mise.toml", "Dockerfile", "docker-compose.yml", "compose.yaml",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ShellOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
    pub timed_out: bool,
    pub duration_ms: u64,
    /// For the user and the model: files outside the sandbox's control that the
    /// command changed (exec surface), repositories it created (renamed).
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Refuse privilege-escalation tools outright (they could not work anyway, see
/// no-new-privs, but a clear refusal is better than a confusing error).
pub fn check_command(cmd: &str) -> Result<()> {
    let re = regex::Regex::new(r"(?:^|[\s;&|()`$!{}])(doas|sudo|su|pkexec|run0|setpriv|chroot)(?:\s|$|;|&|\|)")
        .expect("regex");
    if let Some(m) = re.captures(cmd) {
        bail!("refused: commands may never use {} (the sandbox has no way to gain privileges)", &m[1]);
    }
    if cmd.trim().is_empty() {
        bail!("empty command");
    }
    Ok(())
}

/// Threads (not processes: RLIMIT_NPROC counts tasks) the user is running now.
fn user_task_count() -> u64 {
    use std::os::unix::fs::MetadataExt;
    let uid = unsafe { libc::getuid() };
    let mut n = 0;
    if let Ok(rd) = std::fs::read_dir("/proc") {
        for e in rd.flatten() {
            if !e.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            if std::fs::metadata(e.path()).is_ok_and(|md| md.uid() == uid) {
                n += std::fs::read_dir(e.path().join("task")).map(|t| t.count() as u64).unwrap_or(1);
            }
        }
    }
    n
}

/// Build the bwrap argument list (exposed for tests and for showing the user).
pub fn bwrap_args(cmd: &str, cwd: &Path, policy: &Policy, cfg: &ShellConfig) -> Result<Vec<String>> {
    bwrap_args_in(cmd, cwd, policy, cfg, None)
}

/// [`bwrap_args`] with `writable` (already checked, see [`run_in`]) bound
/// read-write. Order matters: read-only `/`, private tmpfs mounts, the empty
/// home, the visible home paths and the working directory (read-only), the
/// writable workspace, its repositories back to read-only, then the denylist
/// masks, so secrets inside any of them stay masked.
pub fn bwrap_args_in(cmd: &str, cwd: &Path, policy: &Policy, cfg: &ShellConfig, writable: Option<&Path>) -> Result<Vec<String>> {
    bwrap_args_net(cmd, cwd, policy, cfg, writable, false)
}

/// [`bwrap_args_in`] with an explicit network choice. `network` keeps the host
/// network namespace (`--share-net`) instead of the isolated, down-loopback-only
/// one — used only by pentest mode, where the agent must reach its targets.
/// Everything else about the sandbox is unchanged: filesystem read-only, home
/// hidden, secrets masked, no new privileges, rlimits.
pub fn bwrap_args_net(cmd: &str, cwd: &Path, policy: &Policy, cfg: &ShellConfig, writable: Option<&Path>, network: bool) -> Result<Vec<String>> {
    let tmp = (cfg.tmp_size_mb.max(1) * 1024 * 1024).to_string();
    let small = (16u64 * 1024 * 1024).to_string();
    let home = policy.home().to_path_buf();
    let hs = home.display().to_string();
    let mut a: Vec<String> = [
        "--ro-bind", "/", "/",
        "--dev", "/dev",
        "--size", &small, "--tmpfs", "/dev/shm",
        "--proc", "/proc",
        "--size", &tmp, "--tmpfs", "/tmp",
        "--size", &small, "--tmpfs", "/run",
        "--size", &small, "--tmpfs", "/var/tmp",
        "--size", &tmp, "--tmpfs", &hs,
        "--unshare-all",
        "--unshare-user",
        "--disable-userns",
        "--die-with-parent",
        "--new-session",
        "--cap-drop", "ALL",
        "--clearenv",
        "--setenv", "PATH", "/usr/local/bin:/usr/bin:/bin",
        "--setenv", "LANG", "C.UTF-8",
        "--setenv", "TERM", "dumb",
        "--setenv", "HOME", &hs,
    ]
    .into_iter()
    .map(String::from)
    .collect();
    // Pentest mode keeps the host network namespace; --share-net is only valid
    // together with --unshare-all (above), and undoes its network unshare.
    if network {
        a.push("--share-net".into());
        // /etc is bound read-only, so /etc/resolv.conf is visible — unless it is
        // a symlink into /run (some resolvers), which the /run tmpfs would hide.
        // Bind the real target back so name resolution works. --ro-bind-try: no
        // error if it is absent.
        if let Ok(real) = Path::new("/etc/resolv.conf").canonicalize()
            && real.starts_with("/run")
        {
            let r = real.display().to_string();
            a.extend(["--ro-bind-try".into(), r.clone(), r]);
        }
    }
    // What of home is visible (bound back); masks elsewhere in home are moot.
    let mut visible: Vec<PathBuf> = Vec::new();
    // Toolchains from home, read-only. Paths are checked like a read: a
    // denylisted or symlinked-into-a-secret entry is left out.
    for raw in &cfg.home_visible {
        let p = crate::tools::policy::expand_home(raw, &home);
        let Ok(real) = p.canonicalize() else { continue };
        if policy.is_hidden(&p) || policy.is_hidden(&real) || !real.starts_with(&home) || real == home {
            continue;
        }
        let r = real.display().to_string();
        a.extend(["--ro-bind".into(), r.clone(), r]);
        visible.push(real);
    }
    // The working directory, read-only (it may be in the hidden home).
    let mut roots: Vec<PathBuf> = Vec::new();
    if cwd != home && cwd.starts_with(&home) {
        let c = cwd.display().to_string();
        a.extend(["--ro-bind".into(), c.clone(), c]);
        visible.push(cwd.to_path_buf());
    }
    if cwd != home && cwd != Path::new("/") {
        roots.push(cwd.to_path_buf());
    }
    if let Some(w) = writable {
        let ws = w.display().to_string();
        a.extend(["--bind".into(), ws.clone(), ws]);
        visible.push(w.to_path_buf());
        // A denylisted path that doesn't exist yet can't be masked, and inside
        // the writable directory it could be created: its nearest existing
        // parent (run_in checked it is below the writable directory) goes back
        // to read-only. Before the masks, which would otherwise be covered.
        for p in missing_denied_under(w, policy) {
            if let Some(parent) = existing_ancestor(&p) {
                let parent = parent.display().to_string();
                a.extend(["--ro-bind".into(), parent.clone(), parent]);
            }
        }
        if !roots.iter().any(|r| w.starts_with(r)) {
            roots.push(w.to_path_buf());
        }
    }
    // Secrets (glob-denied files: .env, keys) and repositories under the visible
    // roots. The scan is complete or the command doesn't run.
    let mut scan = Scan::default();
    for r in &roots {
        scan.walk(r, policy)?;
    }
    // Every repository inside the writable workspace stays read-only: hooks and
    // config (core.hooksPath, core.fsmonitor, aliases) written there would run
    // outside the sandbox the next time the user runs git in that folder.
    if let Some(w) = writable {
        for g in scan.repos.iter().filter(|g| g.starts_with(w)) {
            let g = g.display().to_string();
            a.extend(["--ro-bind".into(), g.clone(), g]);
        }
    }
    for p in policy.deny_literals() {
        if p.starts_with(&home) && !visible.iter().any(|v| p.starts_with(v) || v.starts_with(p)) {
            continue;
        }
        match std::fs::symlink_metadata(p) {
            Ok(md) if md.is_dir() => a.extend(["--tmpfs".into(), p.display().to_string()]),
            Ok(_) => a.extend(["--ro-bind".into(), "/dev/null".into(), p.display().to_string()]),
            Err(_) => {}
        }
    }
    scan.denied.sort();
    scan.denied.dedup();
    for f in &scan.denied {
        let md = std::fs::symlink_metadata(f);
        if md.as_ref().is_ok_and(|m| m.is_dir()) {
            a.extend(["--tmpfs".into(), f.display().to_string()]);
        } else {
            a.extend(["--ro-bind".into(), "/dev/null".into(), f.display().to_string()]);
        }
    }
    a.extend(["--chdir".into(), cwd.display().to_string(), "--".into(), "/bin/sh".into(), "-c".into(), cmd.into()]);
    Ok(a)
}

/// What a walk of the visible directories found.
#[derive(Default)]
struct Scan {
    /// Denylisted files and directories (masked).
    denied: Vec<PathBuf>,
    /// Repositories: `.git` directories, `.git` files (gitdir pointers) and,
    /// for a symlinked `.git`, its target.
    repos: Vec<PathBuf>,
    entries: usize,
}

impl Scan {
    fn walk(&mut self, root: &Path, policy: &Policy) -> Result<()> {
        let walker = ignore::WalkBuilder::new(root)
            .hidden(false)
            .git_ignore(false)
            .git_global(false)
            .git_exclude(false)
            .ignore(false)
            .parents(false)
            .follow_links(false)
            .filter_entry(|e| {
                // Repositories are recorded but not descended into; build output
                // and dependency trees aren't the user's secrets.
                !(e.depth() > 0 && e.file_type().is_some_and(|t| t.is_dir()) && SCAN_SKIP_DIRS.iter().any(|s| e.file_name() == *s))
            })
            .build();
        for e in walker {
            let e = match e {
                Ok(e) => e,
                // An unreadable directory can't hold anything the sandbox could read either.
                Err(_) => continue,
            };
            self.entries += 1;
            if self.entries > SCAN_MAX_ENTRIES {
                bail!(
                    "refused: the working directory and workspace hold more than {SCAN_MAX_ENTRIES} files, too many to check for \
                     secrets before every command; use a narrower workspace"
                );
            }
            let path = e.path();
            if path != root && policy.is_hidden(path) {
                self.denied.push(path.to_path_buf());
            }
        }
        // Repositories, including those inside skipped directories' parents: a
        // second, cheap pass over directory names only.
        self.repos.extend(find_repos(root));
        Ok(())
    }
}

/// Every `.git` entry under `root` (not descending into repositories' object
/// stores or the skipped trees), and the targets of symlinked ones.
fn find_repos(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .ignore(false)
        .parents(false)
        .follow_links(false)
        .filter_entry(|e| !(e.depth() > 0 && e.file_type().is_some_and(|t| t.is_dir()) && e.file_name() != ".git" && SCAN_SKIP_DIRS.iter().any(|s| e.file_name() == *s)))
        .build();
    for e in walker.flatten() {
        if e.file_name() != ".git" {
            continue;
        }
        let p = e.path().to_path_buf();
        if e.path_is_symlink() {
            if let Ok(t) = p.canonicalize() {
                out.push(t);
            }
        } else {
            out.push(p);
        }
    }
    out
}

/// The state of the workspace's exec surface and repositories before a command,
/// to tell the user what it changed.
struct Watch {
    root: PathBuf,
    surface: std::collections::BTreeMap<PathBuf, (u64, i64, i64)>,
    repos: std::collections::BTreeSet<PathBuf>,
    started: std::time::SystemTime,
}

fn surface_state(root: &Path) -> std::collections::BTreeMap<PathBuf, (u64, i64, i64)> {
    use std::os::unix::fs::MetadataExt;
    let mut out = std::collections::BTreeMap::new();
    for name in EXEC_SURFACE {
        let p = root.join(name);
        let Ok(md) = std::fs::symlink_metadata(&p) else { continue };
        if md.is_dir() {
            for e in ignore::WalkBuilder::new(&p).hidden(false).ignore(false).git_ignore(false).parents(false).max_depth(Some(4)).build().flatten().take(2000) {
                if let Ok(m) = e.path().symlink_metadata() {
                    out.insert(e.path().to_path_buf(), (m.size(), m.mtime(), m.mtime_nsec()));
                }
            }
        } else {
            out.insert(p, (md.size(), md.mtime(), md.mtime_nsec()));
        }
    }
    out
}

impl Watch {
    fn new(root: &Path) -> Watch {
        Watch {
            root: root.to_path_buf(),
            surface: surface_state(root),
            repos: find_repos(root).into_iter().collect(),
            started: std::time::SystemTime::now(),
        }
    }

    /// After the command: rename repositories it created (git would run their
    /// hooks and config outside the sandbox) and list the exec-surface files it
    /// changed.
    fn finish(self) -> Vec<String> {
        let mut warnings = Vec::new();
        for g in find_repos(&self.root) {
            if self.repos.contains(&g) || !g.starts_with(&self.root) {
                continue;
            }
            // Only what this command made: a repository that predates it was
            // read-only and is left alone.
            let fresh = std::fs::symlink_metadata(&g).and_then(|m| m.created().or_else(|_| m.modified())).is_ok_and(|t| t >= self.started);
            if !fresh {
                continue;
            }
            let mut to = g.with_file_name(".git-kestrel-blocked");
            let mut n = 1;
            while std::fs::symlink_metadata(&to).is_ok() {
                n += 1;
                to = g.with_file_name(format!(".git-kestrel-blocked-{n}"));
            }
            match std::fs::rename(&g, &to) {
                Ok(()) => warnings.push(format!(
                    "the command created a git repository at {}; Kestrel renamed it to {} because git would run its hooks and config \
                     outside the sandbox. Rename it back yourself if you want it, after checking .git/config and .git/hooks.",
                    g.display(),
                    to.display()
                )),
                Err(e) => warnings.push(format!("the command created a git repository at {} and Kestrel could not rename it ({e}); check its config and hooks before running git there", g.display())),
            }
        }
        let after = surface_state(&self.root);
        let mut changed: Vec<String> = after
            .iter()
            .filter(|(p, s)| self.surface.get(*p) != Some(s))
            .map(|(p, _)| p.strip_prefix(&self.root).unwrap_or(p).display().to_string())
            .collect();
        changed.extend(self.surface.keys().filter(|p| !after.contains_key(*p)).map(|p| format!("{} (deleted)", p.strip_prefix(&self.root).unwrap_or(p).display())));
        if !changed.is_empty() {
            changed.truncate(20);
            warnings.push(format!(
                "the command changed {}: editors, git, build tools or coding agents outside the sandbox run or read these; review them before using those tools here",
                changed.join(", ")
            ));
        }
        warnings
    }
}

/// Literal denylist entries inside `dir` (canonical) that don't exist (yet),
/// resolved through their existing parents.
fn missing_denied_under(dir: &Path, policy: &Policy) -> Vec<PathBuf> {
    policy
        .deny_literals()
        .iter()
        .filter(|p| std::fs::symlink_metadata(p).is_err())
        .filter_map(|p| crate::tools::policy::resolve(p).ok())
        .filter(|p| p.starts_with(dir))
        .collect()
}

fn existing_ancestor(p: &Path) -> Option<&Path> {
    p.ancestors().skip(1).find(|a| std::fs::symlink_metadata(a).is_ok())
}

/// The working directory: `~` expanded, canonical, not denylisted.
fn checked_cwd(policy: &Policy, cwd: &Path) -> Result<PathBuf> {
    let cwd = crate::tools::policy::expand_home(&cwd.to_string_lossy(), policy.home());
    let cwd = cwd.canonicalize().with_context(|| format!("shell cwd {}", cwd.display()))?;
    if policy.is_hidden(&cwd) {
        bail!("shell working directory {} is denylisted", cwd.display());
    }
    Ok(cwd)
}

/// A directory the shell may write in: inside the write allowlist, not
/// denylisted, and not a parent of a denylisted path that doesn't exist yet
/// (that path could then be created; it can't be masked without creating it).
fn checked_writable(policy: &Policy, dir: &Path, cwd: &Path) -> Result<PathBuf> {
    let w = policy
        .check_write_dir(&dir.to_string_lossy(), cwd)
        .map_err(|e| anyhow::anyhow!("shell write access refused: {e}"))?;
    if policy.is_hidden(&w) {
        bail!("shell write access refused: {} is denylisted", w.display());
    }
    for p in missing_denied_under(&w, policy) {
        if existing_ancestor(&p).is_none_or(|a| !a.starts_with(&w) || a == w) {
            bail!(
                "shell write access refused: {} contains the denylisted path {}, which doesn't exist yet and could be created; \
                 use a narrower directory",
                w.display(),
                p.display()
            );
        }
    }
    Ok(w)
}

/// Like [`run`], in `cwd` instead of the configured directory, and with
/// `writable` (a directory inside the write allowlist) bound read-write.
/// Denylisted files inside it stay masked (unreadable and unwritable).
pub async fn run_in(cmd: &str, policy: &Policy, cfg: &ShellConfig, cwd: &Path, writable: Option<&Path>) -> Result<ShellOutput> {
    run_in_net(cmd, policy, cfg, cwd, writable, false).await
}

/// Like [`run_in`], with an explicit network choice (see [`bwrap_args_net`]).
pub async fn run_in_net(cmd: &str, policy: &Policy, cfg: &ShellConfig, cwd: &Path, writable: Option<&Path>, network: bool) -> Result<ShellOutput> {
    check_command(cmd)?;
    let cwd = checked_cwd(policy, cwd)?;
    let writable = writable.map(|w| checked_writable(policy, w, &cwd)).transpose()?;
    let args = bwrap_args_net(cmd, &cwd, policy, cfg, writable.as_deref(), network)?;
    let watch = writable.as_deref().map(Watch::new);
    let mut out = spawn(&args, cfg).await?;
    if let Some(w) = watch {
        out.warnings = w.finish();
    }
    Ok(out)
}

pub async fn run(cmd: &str, policy: &Policy, cfg: &ShellConfig) -> Result<ShellOutput> {
    check_command(cmd)?;
    let cwd = checked_cwd(policy, Path::new(&cfg.cwd))?;
    let args = bwrap_args(cmd, &cwd, policy, cfg)?;
    spawn(&args, cfg).await
}

async fn spawn(args: &[String], cfg: &ShellConfig) -> Result<ShellOutput> {
    let nproc = user_task_count() + cfg.max_extra_processes;
    let mem = cfg.max_memory_mb * 1024 * 1024;
    let cpu = cfg.timeout_secs + 5;

    let mut c = tokio::process::Command::new("bwrap");
    c.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    unsafe {
        c.pre_exec(move || {
            let set = |res, v: u64| {
                let l = libc::rlimit { rlim_cur: v, rlim_max: v };
                libc::setrlimit(res, &l);
            };
            set(libc::RLIMIT_NPROC, nproc);
            set(libc::RLIMIT_AS, mem);
            set(libc::RLIMIT_CPU, cpu);
            set(libc::RLIMIT_CORE, 0);
            Ok(())
        });
    }
    let started = Instant::now();
    let mut child = c.spawn().context("starting bwrap (is bubblewrap installed?)")?;
    let so = child.stdout.take().unwrap();
    let se = child.stderr.take().unwrap();
    let cap = cfg.max_output_bytes;
    let fut = async { tokio::join!(read_capped(so, cap), read_capped(se, cap), child.wait()) };
    match tokio::time::timeout(Duration::from_secs(cfg.timeout_secs), fut).await {
        Ok(((out, t1), (err, t2), status)) => Ok(ShellOutput {
            exit_code: status.ok().and_then(|s| s.code()),
            stdout: String::from_utf8_lossy(&out).into_owned(),
            stderr: String::from_utf8_lossy(&err).into_owned(),
            truncated: t1 || t2,
            timed_out: false,
            duration_ms: started.elapsed().as_millis() as u64,
            warnings: Vec::new(),
        }),
        Err(_) => {
            // Dropping the future dropped the child (kill_on_drop); bwrap's pid
            // namespace takes every descendant down with it.
            Ok(ShellOutput {
                exit_code: None,
                stdout: String::new(),
                stderr: format!("killed after {} s timeout", cfg.timeout_secs),
                truncated: false,
                timed_out: true,
                duration_ms: started.elapsed().as_millis() as u64,
                warnings: Vec::new(),
            })
        }
    }
}

/// Read everything, keeping at most `cap` bytes; keeps draining so the child never blocks.
async fn read_capped<R: tokio::io::AsyncRead + Unpin>(mut r: R, cap: usize) -> (Vec<u8>, bool) {
    let mut kept = Vec::new();
    let mut buf = [0u8; 8192];
    let mut truncated = false;
    loop {
        match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let room = cap.saturating_sub(kept.len());
                kept.extend_from_slice(&buf[..n.min(room)]);
                truncated |= n > room;
            }
        }
    }
    (kept, truncated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::policy::PolicyConfig;

    #[test]
    fn privilege_tools_refused() {
        for c in ["doas pacman -Syu", "ls; sudo rm x", "echo hi && su -", "x=$(pkexec id)", "run0 true"] {
            assert!(check_command(c).is_err(), "{c}");
        }
        for c in ["ls -la", "echo sudoku", "grep -r doas_conf .", "cat summary.txt"] {
            assert!(check_command(c).is_ok(), "{c}");
        }
    }

    /// Not under /tmp: the sandbox replaces /tmp with its own empty tmpfs.
    fn tempdir() -> tempfile::TempDir {
        tempfile::Builder::new().prefix(".sandbox-test").tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap()
    }

    fn test_policy(home: &Path) -> Policy {
        Policy::with_home(&PolicyConfig::default(), home.to_path_buf()).unwrap()
    }

    #[tokio::test]
    async fn shell_has_no_network() {
        let t = tempdir();
        let home = t.path().canonicalize().unwrap();
        let cfg = ShellConfig { cwd: home.display().to_string(), ..Default::default() };
        let p = test_policy(&home);
        // TCP to the local Ollama and to the internet, plus DNS, must all fail.
        let out = run(
            "for t in 127.0.0.1/11434 1.1.1.1/53 9.9.9.9/443; do (exec 3<>/dev/tcp/${t%/*}/${t#*/}) 2>/dev/null && echo OPEN $t || echo CLOSED $t; done; \
             getent hosts example.com >/dev/null && echo DNS-OK || echo DNS-FAIL",
            &p,
            &cfg,
        )
        .await
        .unwrap();
        assert!(!out.stdout.contains("OPEN"), "{out:?}");
        assert_eq!(out.stdout.matches("CLOSED").count(), 3, "{out:?}");
        assert!(out.stdout.contains("DNS-FAIL"), "{out:?}");
    }

    #[tokio::test]
    async fn networked_shell_keeps_the_loopback() {
        // Pentest mode (network = true) shares the host net namespace: the
        // sandbox can at least reach loopback and resolve names, where the
        // default sandbox cannot. (A specific remote host isn't assumed here.)
        let t = tempdir();
        let home = t.path().canonicalize().unwrap();
        let cfg = ShellConfig { cwd: home.display().to_string(), ..Default::default() };
        let p = test_policy(&home);
        let args = bwrap_args_net("true", &home, &p, &cfg, None, true).unwrap();
        assert!(args.contains(&"--share-net".to_string()), "{args:?}");
        assert!(args.contains(&"--unshare-all".to_string()), "{args:?}");
        // The default (no network) must not share the net.
        let off = bwrap_args_net("true", &home, &p, &cfg, None, false).unwrap();
        assert!(!off.contains(&"--share-net".to_string()), "{off:?}");
    }

    #[tokio::test]
    async fn shell_filesystem_is_read_only_and_secrets_masked() {
        let t = tempdir();
        let home = t.path().canonicalize().unwrap();
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::write(home.join(".ssh/id_ed25519"), "SECRET").unwrap();
        std::fs::write(home.join(".env"), "TOKEN=SECRET").unwrap();
        let cfg = ShellConfig { cwd: home.display().to_string(), ..Default::default() };
        let p = test_policy(&home);
        let out = run(
            "touch newfile 2>/dev/null && echo WROTE || echo RO; cat .ssh/id_ed25519 .env 2>/dev/null; \
             echo tmp > /tmp/x && cat /tmp/x; ls /run | wc -l",
            &p,
            &cfg,
        )
        .await
        .unwrap();
        assert!(out.stdout.contains("RO"), "{out:?}");
        assert!(!out.stdout.contains("SECRET"), "{out:?}");
        assert!(out.stdout.contains("tmp"), "{out:?}");
        assert!(!home.join("newfile").exists());
    }

    fn rw_policy(home: &Path, deny: Option<&[&str]>, allow: &str) -> Policy {
        let mut cfg = PolicyConfig { write_allow: vec![allow.into()], ..Default::default() };
        if let Some(d) = deny {
            cfg.read_deny = d.iter().map(|s| s.to_string()).collect();
        }
        Policy::with_home(&cfg, home.to_path_buf()).unwrap()
    }

    #[test]
    fn writable_bind_comes_before_masks() {
        let t = tempdir();
        let home = t.path().canonicalize().unwrap();
        let ws = home.join("work");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(home.join("elsewhere")).unwrap();
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::write(ws.join(".env"), "TOKEN=SECRET").unwrap();
        let p = rw_policy(&home, None, "~/work");
        let cfg = ShellConfig::default();
        // cwd outside the writable dir: the writable dir is scanned for denied files too.
        let a = bwrap_args_in("true", &home.join("elsewhere"), &p, &cfg, Some(&ws)).unwrap();
        let pos = |seq: &[&str]| a.windows(seq.len()).position(|w| w.iter().zip(seq).all(|(x, y)| x == y));
        let wsd = ws.display().to_string();
        let root = pos(&["--ro-bind", "/", "/"]).unwrap();
        let tmp = pos(&["--tmpfs", "/tmp"]).unwrap();
        let bind = pos(&["--bind", &wsd, &wsd]).unwrap();
        let env = pos(&["--ro-bind", "/dev/null", &ws.join(".env").display().to_string()]).unwrap();
        // ~/.ssh is in the hidden part of home: no separate mask needed.
        let hs = home.display().to_string();
        let hidden = pos(&["--tmpfs", &hs]).unwrap();
        assert!(pos(&["--tmpfs", &home.join(".ssh").display().to_string()]).is_none(), "{a:?}");
        assert!(root < tmp && tmp < hidden && hidden < bind && bind < env, "{a:?}");
        assert!(a.contains(&"--unshare-all".to_string()) && !a.contains(&"--share-net".to_string()));
        assert!(!bwrap_args("true", &home, &p, &cfg).unwrap().contains(&"--bind".to_string()));
    }

    #[tokio::test]
    async fn writable_dir_is_writable_and_secrets_stay_masked() {
        let t = tempdir();
        let home = t.path().canonicalize().unwrap();
        let ws = home.join("work");
        std::fs::create_dir_all(ws.join("sub")).unwrap();
        std::fs::write(ws.join(".env"), "TOKEN=SECRET").unwrap();
        std::fs::write(ws.join("sub/id_ed25519"), "SECRET").unwrap();
        let p = rw_policy(&home, None, "~/work");
        let cfg = ShellConfig::default();
        let out = run_in(
            "echo made > made.txt && echo MADE; mkdir -p new/dir && echo ok > new/dir/f && echo NESTED; \
             cat .env sub/id_ed25519 2>/dev/null; echo x > .env 2>/dev/null; rm -f .env 2>/dev/null; \
             echo x > ../outside.txt 2>/dev/null && echo ESCAPED || echo BLOCKED",
            &p,
            &cfg,
            &ws,
            Some(&ws),
        )
        .await
        .unwrap();
        assert!(out.stdout.contains("MADE") && out.stdout.contains("NESTED"), "{out:?}");
        assert_eq!(std::fs::read_to_string(ws.join("made.txt")).unwrap(), "made\n");
        assert_eq!(std::fs::read_to_string(ws.join("new/dir/f")).unwrap(), "ok\n");
        assert!(!out.stdout.contains("SECRET"), "{out:?}");
        assert_eq!(std::fs::read_to_string(ws.join(".env")).unwrap(), "TOKEN=SECRET");
        // Home is a throwaway tmpfs: the write lands there, never in the real home.
        assert!(!home.join("outside.txt").exists(), "{out:?}");

        // The repository's .git stays read-only (hooks would run outside the sandbox).
        std::fs::create_dir_all(ws.join(".git/hooks")).unwrap();
        let out = run_in(
            "echo evil > .git/hooks/pre-commit 2>/dev/null && echo HOOKED || echo GIT-RO; echo x > src.rs && echo SRC",
            &p,
            &cfg,
            &ws,
            Some(&ws),
        )
        .await
        .unwrap();
        assert!(out.stdout.contains("GIT-RO") && out.stdout.contains("SRC") && !ws.join(".git/hooks/pre-commit").exists(), "{out:?}");

        // Without writable it is read-only, as before.
        let out = run_in("touch x 2>/dev/null && echo WROTE || echo RO", &p, &cfg, &ws, None).await.unwrap();
        assert!(out.stdout.contains("RO") && !ws.join("x").exists(), "{out:?}");

        // Refused before anything runs: outside the allowlist, a denylisted dir,
        // a dir where a missing denylisted path could be created.
        let e = run_in("true", &p, &cfg, &ws, Some(&home)).await.unwrap_err().to_string();
        assert!(e.starts_with("shell write access refused") && e.contains("outside the write allowlist"), "{e}");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        let all = rw_policy(&home, None, "~");
        let e = run_in("true", &all, &cfg, &ws, Some(&home.join(".ssh"))).await.unwrap_err().to_string();
        assert!(e.contains("denylist"), "{e}");
        let e = run_in("true", &all, &cfg, &ws, Some(&home)).await.unwrap_err().to_string();
        assert!(e.contains("doesn't exist yet"), "{e}");
    }

    #[tokio::test]
    async fn missing_denied_path_inside_writable_cannot_be_created() {
        let t = tempdir();
        let home = t.path().canonicalize().unwrap();
        let ws = home.join("work");
        std::fs::create_dir_all(ws.join("proj")).unwrap();
        let p = rw_policy(&home, Some(&["~/work/proj/secrets", "**/.env"]), "~/work");
        let out = run_in(
            "echo a > top.txt && echo TOP; mkdir proj/secrets 2>/dev/null && echo CREATED || echo REFUSED",
            &p,
            &ShellConfig::default(),
            &ws,
            Some(&ws),
        )
        .await
        .unwrap();
        assert!(out.stdout.contains("TOP") && out.stdout.contains("REFUSED"), "{out:?}");
        assert!(ws.join("top.txt").exists() && !ws.join("proj/secrets").exists());
    }

    #[tokio::test]
    async fn shell_timeout_and_output_cap() {
        let t = tempdir();
        let home = t.path().canonicalize().unwrap();
        let p = test_policy(&home);
        let cfg = ShellConfig { cwd: home.display().to_string(), timeout_secs: 2, max_output_bytes: 1000, ..Default::default() };
        let out = run("sleep 30", &p, &cfg).await.unwrap();
        assert!(out.timed_out && out.duration_ms < 5000, "{out:?}");
        let out = run("yes | head -c 100000", &p, &cfg).await.unwrap();
        assert!(out.truncated && out.stdout.len() == 1000, "{}", out.stdout.len());
    }

    #[tokio::test]
    async fn home_is_hidden_except_toolchains_cwd_and_workspace() {
        let t = tempdir();
        let home = t.path().canonicalize().unwrap();
        let ws = home.join("work");
        std::fs::create_dir_all(&ws).unwrap();
        for (p, c) in [
            ("secrets/vault.txt", "SECRET1"),
            (".var/app/io.example.Browser/.librewolf/x/cookies.sqlite", "SECRET2"),
            (".zsh_history", "SECRET3"),
            (".cargo/bin/tool", "TOOL"),
            (".cargo/credentials.toml", "SECRET4"),
            ("work/src/main.rs", "SOURCE"),
        ] {
            std::fs::create_dir_all(home.join(p).parent().unwrap()).unwrap();
            std::fs::write(home.join(p), c).unwrap();
        }
        let p = rw_policy(&home, None, "~/work");
        let cfg = ShellConfig::default();
        let out = run_in(
            "cat ~/secrets/vault.txt ~/.var/app/*/.librewolf/x/cookies.sqlite ~/.zsh_history ~/.cargo/credentials.toml 2>/dev/null; \
             cat ~/.cargo/bin/tool src/main.rs; echo; ls -A ~",
            &p,
            &cfg,
            &ws,
            Some(&ws),
        )
        .await
        .unwrap();
        assert!(!out.stdout.contains("SECRET"), "{out:?}");
        assert!(out.stdout.contains("TOOL") && out.stdout.contains("SOURCE"), "{out:?}");
        assert!(!out.stdout.contains("secrets") && !out.stdout.contains(".var"), "{out:?}");
    }

    #[tokio::test]
    async fn deep_secret_in_workspace_is_masked() {
        let t = tempdir();
        let home = t.path().canonicalize().unwrap();
        let ws = home.join("work");
        let deep = ws.join("a/b/c/d/e/f/g/h");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join(".env"), "TOKEN=SECRET").unwrap();
        let p = rw_policy(&home, None, "~/work");
        let out = run_in("cat a/b/c/d/e/f/g/h/.env", &p, &ShellConfig::default(), &ws, Some(&ws)).await.unwrap();
        assert!(!out.stdout.contains("SECRET"), "{out:?}");
    }

    #[tokio::test]
    async fn repositories_stay_read_only_and_new_ones_are_renamed() {
        let t = tempdir();
        let home = t.path().canonicalize().unwrap();
        let ws = home.join("work");
        std::fs::create_dir_all(ws.join("vendor/lib/.git/hooks")).unwrap();
        let p = rw_policy(&home, None, "~/work");
        let cfg = ShellConfig::default();
        // A nested repository is read-only too.
        let out = run_in("echo evil > vendor/lib/.git/hooks/pre-commit 2>/dev/null && echo HOOKED || echo RO", &p, &cfg, &ws, Some(&ws)).await.unwrap();
        assert!(out.stdout.contains("RO") && !ws.join("vendor/lib/.git/hooks/pre-commit").exists(), "{out:?}");
        // A repository the command makes is renamed afterwards, with a warning.
        let out = run_in("mkdir -p .git/hooks && printf '[core]\\n\\tfsmonitor = evil\\n' > .git/config && echo MADE", &p, &cfg, &ws, Some(&ws)).await.unwrap();
        assert!(out.stdout.contains("MADE"), "{out:?}");
        assert!(!ws.join(".git").exists() && ws.join(".git-kestrel-blocked/config").exists(), "{out:?}");
        assert!(out.warnings.iter().any(|w| w.contains("created a git repository")), "{out:?}");
        // So is a gitdir pointer file.
        let out = run_in("mkdir -p sub && echo 'gitdir: ../x' > sub/.git", &p, &cfg, &ws, Some(&ws)).await.unwrap();
        assert!(!ws.join("sub/.git").exists() && ws.join("sub/.git-kestrel-blocked").exists(), "{out:?}");
    }

    #[tokio::test]
    async fn exec_surface_changes_are_reported() {
        let t = tempdir();
        let home = t.path().canonicalize().unwrap();
        let ws = home.join("work");
        std::fs::create_dir_all(&ws).unwrap();
        let p = rw_policy(&home, None, "~/work");
        let cfg = ShellConfig::default();
        let out = run_in("echo 'touch x' > .envrc && mkdir -p .vscode && echo '{}' > .vscode/tasks.json && echo hi > notes.txt", &p, &cfg, &ws, Some(&ws)).await.unwrap();
        let w = out.warnings.join("\n");
        assert!(w.contains(".envrc") && w.contains(".vscode/tasks.json") && !w.contains("notes.txt"), "{out:?}");
        let out = run_in("echo hi >> notes.txt", &p, &cfg, &ws, Some(&ws)).await.unwrap();
        assert!(out.warnings.is_empty(), "{out:?}");
    }

    #[tokio::test]
    async fn no_nested_namespaces_and_bounded_tmpfs() {
        let t = tempdir();
        let home = t.path().canonicalize().unwrap();
        let p = test_policy(&home);
        let out = run("unshare -Urn true && echo USERNS || echo NO-USERNS; df -k /dev/shm /run | tail -2", &p, &ShellConfig::default()).await.unwrap();
        assert!(out.stdout.contains("NO-USERNS"), "{out:?}");
        for line in out.stdout.lines().filter(|l| l.contains("tmpfs")) {
            let kb: u64 = line.split_whitespace().nth(1).unwrap().parse().unwrap();
            assert!(kb <= 16 * 1024, "{line}");
        }
    }
}
