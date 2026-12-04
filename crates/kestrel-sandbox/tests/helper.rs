//! The helper run for real (Landlock is enforced on the host too). Outside a
//! pid namespace of its own it only kills the command's process group.

use kestrel_sandbox::{Access, Spec};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn tempdir() -> tempfile::TempDir {
    tempfile::Builder::new().prefix(".sandbox-test").tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap()
}

fn start(spec: &Spec, cwd: &Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_kestrel-sandbox"))
        .arg(serde_json::to_string(spec).unwrap())
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// Run to completion with stdin held open; (exit code, stdout, stderr).
fn run(spec: &Spec, cwd: &Path) -> (i32, String, String) {
    let mut child = start(spec, cwd);
    // wait_with_output closes stdin first, which means "stop": hold it until the end.
    let stdin = child.stdin.take();
    let out = child.wait_with_output().unwrap();
    drop(stdin);
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
}

fn spec(cmd: &str, paths: Vec<(PathBuf, Access)>) -> Spec {
    Spec { cmd: cmd.into(), paths, require_landlock: true, ..Default::default() }
}

#[test]
fn masks_hide_secrets_and_writes_stay_in_rw_folders() {
    let t = tempdir();
    let root = t.path().canonicalize().unwrap();
    let ws = root.join("ws");
    let ro = root.join("ro");
    std::fs::create_dir_all(ws.join("certs")).unwrap();
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::create_dir_all(&ro).unwrap();
    std::fs::write(ws.join("certs/server.key"), "SECRET").unwrap();
    std::fs::write(ws.join("certs/ca.pem"), "PUBLIC").unwrap();
    std::fs::write(ro.join("notes.txt"), "NOTES").unwrap();
    let s = spec(
        "cat certs/server.key 2>/dev/null || echo MASKED; cat certs/ca.pem; \
         echo w > src/new.txt && echo WROTE-SUB; echo w > certs/new.txt 2>/dev/null || echo SPLIT-NOCREATE; \
         echo x > ../ro/new.txt 2>/dev/null || echo RO-REFUSED; cat ../ro/notes.txt; \
         echo t > /tmp/kestrel-sandbox-probe && echo TMP-OK; rm -f /tmp/kestrel-sandbox-probe; \
         ls certs",
        vec![(ws.clone(), Access::Rw), (ro.clone(), Access::Ro), (ws.join("certs/server.key"), Access::None)],
    );
    let (code, out, err) = run(&s, &ws);
    assert_eq!(code, 0, "{out}\n{err}");
    assert!(out.contains("MASKED") && !out.contains("SECRET"), "{out}");
    assert!(out.contains("PUBLIC") && out.contains("NOTES"), "{out}");
    assert!(out.contains("WROTE-SUB") && out.contains("RO-REFUSED") && out.contains("TMP-OK"), "{out}");
    // A folder holding a masked path is split: listing only, no new files directly in it.
    assert!(out.contains("SPLIT-NOCREATE") && !ws.join("certs/new.txt").exists(), "{out}");
    assert!(!ro.join("new.txt").exists());
    // Listing a split folder still shows the masked file's name (not its contents).
    assert!(out.contains("server.key"), "{out}");
}

#[test]
fn home_and_other_paths_are_read_only() {
    let t = tempdir();
    let root = t.path().canonicalize().unwrap();
    let ws = root.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    // The crate dir is outside every listed path: readable, not writable.
    let (code, out, _) = run(&spec(&format!("cat {m}/Cargo.toml >/dev/null && echo READ; touch {m}/x 2>/dev/null || echo NOWRITE", m = env!("CARGO_MANIFEST_DIR")), vec![(ws.clone(), Access::Rw)]), &ws);
    assert_eq!(code, 0);
    assert!(out.contains("READ") && out.contains("NOWRITE"), "{out}");
}

#[test]
fn exit_code_is_passed_through() {
    let t = tempdir();
    let (code, _, _) = run(&spec("exit 7", vec![]), t.path());
    assert_eq!(code, 7);
}

#[test]
fn closing_stdin_kills_the_command() {
    let t = tempdir();
    let mut child = start(&spec("sleep 30", vec![]), t.path());
    std::thread::sleep(Duration::from_millis(300));
    drop(child.stdin.take());
    let started = Instant::now();
    let status = child.wait().unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(status.code(), Some(137));
}

#[test]
fn background_jobs_die_with_the_command() {
    let t = tempdir();
    let dir = t.path().canonicalize().unwrap();
    let s = spec("(sleep 2; echo late > late.txt) & echo started", vec![(dir.clone(), Access::Rw)]);
    let mut child = start(&s, &dir);
    let mut stdin = child.stdin.take().unwrap();
    let _ = stdin.write_all(b"");
    let out = child.wait_with_output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("started"));
    drop(stdin);
    std::thread::sleep(Duration::from_secs(3));
    assert!(!dir.join("late.txt").exists(), "background job outlived the command");
}

#[test]
fn limits_apply() {
    let t = tempdir();
    let s = Spec { max_tasks: 77, max_memory_bytes: 512 << 20, max_cpu_secs: 9, ..spec("ulimit -u; ulimit -v; ulimit -t; ulimit -c", vec![]) };
    let (code, out, err) = run(&s, t.path());
    assert_eq!(code, 0, "{err}");
    assert_eq!(out.split_whitespace().collect::<Vec<_>>(), ["77", "524288", "9", "0"], "{out}");
}
