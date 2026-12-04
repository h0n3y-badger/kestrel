//! `kestrel-sandbox '<spec json>'`: run one shell-tool command inside Kestrel's
//! Flatpak sub-sandbox (see the library docs). Stdin must stay open while the
//! command runs: end of stdin means "stop", and kills the command.

use kestrel_sandbox::{Enforced, Spec, plan, restrict};
use std::io::Read;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, Stdio, exit};

fn main() {
    let Some(arg) = std::env::args().nth(1) else {
        eprintln!("usage: kestrel-sandbox SPEC-JSON");
        exit(2);
    };
    let spec: Spec = match serde_json::from_str(&arg) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("kestrel-sandbox: bad spec: {e}");
            exit(2);
        }
    };
    // Alone in a fresh pid namespace, right under the sandbox's init? Only then
    // is "kill every process I can see" (kill(-1)) the sandbox and nothing else.
    let own_pid_ns = unsafe { libc::getppid() } == 1 && std::process::id() <= 3;

    unsafe {
        libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0);
    }
    match restrict(&plan(&spec.paths)) {
        Ok(Enforced::Fully | Enforced::Partially) => {}
        Ok(Enforced::Not) if spec.require_landlock => {
            eprintln!("refused: this kernel has no Landlock, so protected files in this folder can't be hidden; use a folder without them");
            exit(126);
        }
        Err(e) if spec.require_landlock => {
            eprintln!("refused: could not set up the file masks: {e}");
            exit(126);
        }
        _ => {}
    }

    let (tasks, mem, cpu) = (spec.max_tasks, spec.max_memory_bytes, spec.max_cpu_secs);
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg(&spec.cmd).stdin(Stdio::null()).process_group(0);
    unsafe {
        cmd.pre_exec(move || {
            let set = |res, v: u64| {
                if v > 0 {
                    let l = libc::rlimit { rlim_cur: v, rlim_max: v };
                    libc::setrlimit(res, &l);
                }
            };
            set(libc::RLIMIT_NPROC, tasks);
            set(libc::RLIMIT_AS, mem);
            set(libc::RLIMIT_CPU, cpu);
            libc::setrlimit(libc::RLIMIT_CORE, &libc::rlimit { rlim_cur: 0, rlim_max: 0 });
            Ok(())
        });
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("kestrel-sandbox: could not start /bin/sh: {e}");
            exit(127);
        }
    };
    let pgid = child.id() as i32;

    std::thread::spawn(move || {
        let mut buf = [0u8; 256];
        let mut stdin = std::io::stdin();
        loop {
            match stdin.read(&mut buf) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        kill_all(pgid, own_pid_ns);
        exit(137);
    });

    let status = child.wait();
    kill_all(pgid, own_pid_ns);
    exit(match status {
        Ok(s) => s.code().unwrap_or_else(|| 128 + s.signal().unwrap_or(9)),
        Err(_) => 125,
    });
}

/// The command's process group, and with a pid namespace of our own, every
/// other process in it too (daemons that left the group).
fn kill_all(pgid: i32, own_pid_ns: bool) {
    unsafe {
        libc::kill(-pgid, libc::SIGKILL);
        if own_pid_ns {
            libc::kill(-1, libc::SIGKILL);
        }
    }
}
