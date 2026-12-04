//! Sandboxed shell for model-requested commands (bubblewrap).
//!
//! Inside the sandbox:
//! * the whole filesystem is read-only (`--ro-bind / /`), with a small private `/tmp`;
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
}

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
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ShellOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
    pub timed_out: bool,
    pub duration_ms: u64,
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
pub fn bwrap_args(cmd: &str, cwd: &Path, policy: &Policy, cfg: &ShellConfig) -> Vec<String> {
    bwrap_args_in(cmd, cwd, policy, cfg, None)
}

/// [`bwrap_args`] with `writable` (already checked, see [`run_in`]) bound
/// read-write. The bind comes after the read-only `/` and the private tmpfs
/// mounts but before the denylist masks, so secrets inside it stay masked.
pub fn bwrap_args_in(cmd: &str, cwd: &Path, policy: &Policy, cfg: &ShellConfig, writable: Option<&Path>) -> Vec<String> {
    let mut a: Vec<String> = vec![
        "--ro-bind", "/", "/",
        "--dev", "/dev",
        "--proc", "/proc",
        "--size", &(cfg.tmp_size_mb * 1024 * 1024).to_string(), "--tmpfs", "/tmp",
        "--tmpfs", "/run",
        "--tmpfs", "/var/tmp",
        "--unshare-all",
        "--die-with-parent",
        "--new-session",
        "--cap-drop", "ALL",
        "--clearenv",
        "--setenv", "PATH", "/usr/local/bin:/usr/bin:/bin",
        "--setenv", "LANG", "C.UTF-8",
        "--setenv", "TERM", "dumb",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    a.extend(["--setenv".into(), "HOME".into(), policy.home().display().to_string()]);
    if let Some(w) = writable {
        let ws = w.display().to_string();
        a.extend(["--bind".into(), ws.clone(), ws]);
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
        // The repository stays read-only: hooks and config (core.hooksPath,
        // core.fsmonitor) written here would run outside the sandbox the next
        // time the user runs git in this folder.
        let git = w.join(".git");
        if std::fs::symlink_metadata(&git).is_ok_and(|m| !m.file_type().is_symlink()) {
            let g = git.display().to_string();
            a.extend(["--ro-bind".into(), g.clone(), g]);
        }
    }
    for p in policy.deny_literals() {
        match std::fs::symlink_metadata(p) {
            Ok(md) if md.is_dir() => a.extend(["--tmpfs".into(), p.display().to_string()]),
            Ok(_) => a.extend(["--ro-bind".into(), "/dev/null".into(), p.display().to_string()]),
            Err(_) => {}
        }
    }
    // Glob-denied files (.env, keys) under the working directory and the
    // writable directory, bounded scans.
    let mut masked = denied_files_under(cwd, policy, 20_000);
    if let Some(w) = writable
        && !w.starts_with(cwd)
    {
        masked.extend(denied_files_under(w, policy, 20_000));
    }
    masked.sort();
    masked.dedup();
    for f in masked {
        a.extend(["--ro-bind".into(), "/dev/null".into(), f.display().to_string()]);
    }
    a.extend(["--chdir".into(), cwd.display().to_string(), "--".into(), "/bin/sh".into(), "-c".into(), cmd.into()]);
    a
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

fn denied_files_under(root: &Path, policy: &Policy, max_entries: usize) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(false)
        .ignore(false)
        .follow_links(false)
        .max_depth(Some(6))
        .build();
    for (i, e) in walker.flatten().enumerate() {
        if i >= max_entries {
            break;
        }
        if e.file_type().is_some_and(|t| t.is_file()) && policy.is_hidden(e.path()) {
            out.push(e.path().to_path_buf());
        }
    }
    out
}

/// Like [`run`], in `cwd` instead of the configured directory, and with
/// `writable` (a directory inside the write allowlist) bound read-write.
/// Denylisted files inside it stay masked (unreadable and unwritable).
pub async fn run_in(cmd: &str, policy: &Policy, cfg: &ShellConfig, cwd: &Path, writable: Option<&Path>) -> Result<ShellOutput> {
    check_command(cmd)?;
    let cwd = checked_cwd(policy, cwd)?;
    let writable = writable.map(|w| checked_writable(policy, w, &cwd)).transpose()?;
    let args = bwrap_args_in(cmd, &cwd, policy, cfg, writable.as_deref());
    spawn(&args, cfg).await
}

pub async fn run(cmd: &str, policy: &Policy, cfg: &ShellConfig) -> Result<ShellOutput> {
    check_command(cmd)?;
    let cwd = checked_cwd(policy, Path::new(&cfg.cwd))?;
    let args = bwrap_args(cmd, &cwd, policy, cfg);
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
        let a = bwrap_args_in("true", &home.join("elsewhere"), &p, &cfg, Some(&ws));
        let pos = |seq: &[&str]| a.windows(seq.len()).position(|w| w.iter().zip(seq).all(|(x, y)| x == y));
        let wsd = ws.display().to_string();
        let root = pos(&["--ro-bind", "/", "/"]).unwrap();
        let tmp = pos(&["--tmpfs", "/tmp"]).unwrap();
        let bind = pos(&["--bind", &wsd, &wsd]).unwrap();
        let env = pos(&["--ro-bind", "/dev/null", &ws.join(".env").display().to_string()]).unwrap();
        let ssh = pos(&["--tmpfs", &home.join(".ssh").display().to_string()]).unwrap();
        assert!(root < tmp && tmp < bind && bind < env && bind < ssh, "{a:?}");
        assert!(a.contains(&"--unshare-all".to_string()) && !a.contains(&"--share-net".to_string()));
        assert!(!bwrap_args("true", &home, &p, &cfg).contains(&"--bind".to_string()));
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
        assert!(out.stdout.contains("BLOCKED") && !home.join("outside.txt").exists(), "{out:?}");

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
}
