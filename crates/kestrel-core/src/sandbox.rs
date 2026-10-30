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
    for p in policy.deny_literals() {
        match std::fs::symlink_metadata(p) {
            Ok(md) if md.is_dir() => a.extend(["--tmpfs".into(), p.display().to_string()]),
            Ok(_) => a.extend(["--ro-bind".into(), "/dev/null".into(), p.display().to_string()]),
            Err(_) => {}
        }
    }
    // Glob-denied files (.env, keys) under the working directory, bounded scan.
    for f in denied_files_under(cwd, policy, 20_000) {
        a.extend(["--ro-bind".into(), "/dev/null".into(), f.display().to_string()]);
    }
    a.extend(["--chdir".into(), cwd.display().to_string(), "--".into(), "/bin/sh".into(), "-c".into(), cmd.into()]);
    a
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

pub async fn run(cmd: &str, policy: &Policy, cfg: &ShellConfig) -> Result<ShellOutput> {
    check_command(cmd)?;
    let cwd = crate::tools::policy::expand_home(&cfg.cwd, policy.home());
    let cwd = cwd.canonicalize().with_context(|| format!("shell cwd {}", cwd.display()))?;
    if policy.is_hidden(&cwd) {
        bail!("shell working directory {} is denylisted", cwd.display());
    }
    let args = bwrap_args(cmd, &cwd, policy, cfg);
    let nproc = user_task_count() + cfg.max_extra_processes;
    let mem = cfg.max_memory_mb * 1024 * 1024;
    let cpu = cfg.timeout_secs + 5;

    let mut c = tokio::process::Command::new("bwrap");
    c.args(&args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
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
