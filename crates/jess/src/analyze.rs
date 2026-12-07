//! From a parsed command to what it does: the programs that actually run
//! (wrappers like `env`, `timeout`, `xargs`, `find -exec`, `bash -c` and
//! `eval` unwrapped), inline interpreter code, and the effects that can be
//! read off the arguments: writes, deletes and the paths it touches.

use crate::paths::{PathClass, PathEnv, classify, looks_like_path};
use crate::shell::{self, Redir, RedirOp, Script, Word};
use std::path::PathBuf;

#[derive(Debug, Clone, Default)]
pub struct Exec {
    /// Program basename, lowercased; `$dyn` when built from an expansion.
    pub prog: String,
    /// The program word as written (`./gradlew`, `/tmp/x`).
    pub argv0: String,
    pub args: Vec<Word>,
    /// Wrappers it ran under, outermost first (`sudo`, `env`, `timeout`, `xargs`, `find-exec`, `sh-c`, `eval`...).
    pub via: Vec<String>,
    /// Environment variables set for it (`FOO=1 cmd`, `env FOO=1 cmd`).
    pub env: Vec<String>,
    pub depth: u8,
    /// The program whose output is piped in.
    pub pipe_from: Option<String>,
    pub pipe_out: bool,
    pub background: bool,
    pub redirs: Vec<Redir>,
    /// Inline code for an interpreter: (language, code).
    pub code: Option<(&'static str, String)>,
    /// Where it runs, when known.
    pub cwd: Option<PathBuf>,
    /// Only assignments, no program (`c=cu`).
    pub assign_only: bool,
    /// Inside a command substitution at its own script level (a `cd` there
    /// does not move the commands after it).
    pub in_subst: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Effects {
    /// Paths written or created (redirections, cp/mv targets, sed -i, touch...).
    pub writes: Vec<(PathClass, String)>,
    /// Paths deleted: (class, path, recursive or many).
    pub deletes: Vec<(PathClass, String, bool)>,
    /// Every path-like argument and redirection source, by class.
    pub touches: Vec<(PathClass, String)>,
    /// Discards uncommitted work (git checkout -- / restore / reset --hard / clean -f).
    pub git_discard: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Analysis {
    pub script: Script,
    pub execs: Vec<Exec>,
    pub effects: Effects,
}

const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "mksh", "fish", "ash", "busybox"];

/// Interpreter → (language, flags that take inline code).
fn interpreter(prog: &str) -> Option<(&'static str, &'static [&'static str])> {
    let p = prog.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    Some(match p {
        "python" | "pypy" | "python3" | "py" => ("python", &["-c"]),
        "node" | "nodejs" | "bun" => ("js", &["-e", "--eval", "-p", "--print"]),
        "deno" => ("js", &["eval"]),
        "perl" => ("perl", &["-e", "-E"]),
        "ruby" => ("ruby", &["-e"]),
        "elixir" | "iex" => ("elixir", &["-e", "--eval"]),
        "groovy" => ("groovy", &["-e"]),
        "rscript" | "Rscript" => ("r", &["-e"]),
        "julia" => ("julia", &["-e", "--eval"]),
        "php" => ("php", &["-r"]),
        "lua" | "luajit" => ("lua", &["-e"]),
        "osascript" => ("applescript", &["-e"]),
        "pwsh" | "powershell" => ("powershell", &["-c", "-command"]),
        "awk" | "gawk" | "mawk" => return None,
        _ => return None,
    })
}

/// Wrappers that run their remaining arguments as a command, with the
/// options that take a value.
fn wrapper(prog: &str) -> Option<&'static [&'static str]> {
    Some(match prog {
        "sudo" => &["-u", "-g", "-C", "-h", "-p", "-U", "-r", "-t", "-D", "-R", "-T"],
        "doas" => &["-u", "-C"],
        "pkexec" => &["--user"],
        "run0" => &["-u", "--user", "-D", "--chdir", "--setenv", "--property", "--unit"],
        "su" => &["-c", "-s", "-g", "-G", "-w"],
        "env" => &["-u", "--unset", "-C", "--chdir", "-S", "--split-string"],
        "time" | "nohup" | "command" | "builtin" | "exec" | "setsid" | "unbuffer" | "catchsegv" | "dbus-run-session" | "xvfb-run" | "fakeroot" | "proxychains" | "proxychains4" | "torsocks" | "tsocks" => &[],
        "nice" => &["-n", "--adjustment"],
        "ionice" => &["-c", "-n", "-p", "--class", "--classdata"],
        "stdbuf" => &["-i", "-o", "-e"],
        "chrt" | "taskset" => &[],
        "timeout" => &["-s", "--signal", "-k", "--kill-after"],
        "strace" | "ltrace" => &["-o", "-e", "-p", "-s", "-u", "-E"],
        "valgrind" => &[],
        "flock" => &["-w", "--timeout", "-E", "--conflict-exit-code"],
        "watch" => &["-n", "--interval", "-d", "--differences"],
        "xargs" => &["-n", "-I", "-i", "-P", "-d", "-L", "-a", "-s", "-E", "--max-args", "--max-procs", "--delimiter", "--arg-file", "--replace"],
        "parallel" => &["-j", "--jobs"],
        "chroot" | "setpriv" | "unshare" | "nsenter" | "firejail" | "bwrap" => &[],
        "npx" | "pnpx" | "bunx" => &["-p", "--package"],
        "script" => &["-c", "--command"],
        _ => return None,
    })
}

/// Commands whose plain arguments are paths.
const FILE_CMDS: &[&str] = &[
    "rm", "rmdir", "unlink", "shred", "srm", "cp", "mv", "ln", "install", "touch", "mkdir", "cat", "tac", "less", "more", "head", "tail", "wc", "stat", "file", "ls", "tree", "du", "chmod", "chown", "chgrp",
    "chattr", "lsattr", "truncate", "tee", "readlink", "realpath", "basename", "dirname", "nl", "od", "xxd", "hexdump", "strings", "base64", "base32", "sha256sum", "sha1sum", "md5sum", "b2sum",
    "cksum", "diff", "cmp", "patch", "source", ".", "cd", "pushd", "rsync", "scp", "tar", "zip", "unzip", "gzip", "gunzip", "zcat", "bzip2", "xz", "zstd", "7z", "shasum", "setfacl", "getfacl",
    "split", "sort", "uniq", "cut", "paste", "column", "fold", "fmt", "pr", "iconv", "dos2unix", "unix2dos", "bat", "exa", "eza", "lsd", "fd", "find",
];

pub fn basename(s: &str) -> String {
    s.rsplit('/').next().unwrap_or(s).to_ascii_lowercase()
}

fn is_flag(w: &Word) -> bool {
    w.text.starts_with('-') && w.text.len() > 1 && !w.quoted
}

/// The short flag letters of `-rf` style words (and long flags as is).
pub fn flag_set(args: &[Word]) -> Vec<String> {
    let mut out = Vec::new();
    for a in args {
        let t = &a.text;
        if t == "--" {
            break;
        }
        if let Some(long) = t.strip_prefix("--") {
            out.push(format!("--{}", long.split('=').next().unwrap_or("")));
        } else if let Some(short) = t.strip_prefix('-')
            && !short.is_empty()
            && !a.quoted
        {
            if short.len() <= 8 && short.chars().all(|c| c.is_ascii_alphabetic()) {
                out.extend(short.chars().map(|c| format!("-{c}")));
            }
            out.push(t.split('=').next().unwrap_or(t).to_string());
        }
    }
    out
}

fn has_flag(args: &[Word], short: char, long: &[&str]) -> bool {
    flag_set(args).iter().any(|f| f == &format!("-{short}") || long.contains(&f.as_str()))
}

struct Ctx<'a> {
    env: &'a PathEnv,
    cwd: Option<PathBuf>,
    out: Analysis,
    /// What the last `find` matches, for `find ... | xargs rm`.
    last_find: Option<String>,
}

impl Ctx<'_> {
    fn penv(&self) -> PathEnv {
        PathEnv { home: self.env.home.clone(), workspace: self.env.workspace.clone(), cwd: self.cwd.clone().unwrap_or_else(|| PathBuf::from("/$unknown")) }
    }

    fn class(&self, raw: &str) -> PathClass {
        let relative = !(raw.starts_with('/') || raw.starts_with('~') || raw.starts_with("$HOME"));
        if relative && self.cwd.is_none() {
            return PathClass::Dynamic;
        }
        classify(raw, &self.penv())
    }

    fn touch(&mut self, raw: &str) -> PathClass {
        let c = self.class(raw);
        self.out.effects.touches.push((c, raw.to_string()));
        c
    }

    fn write(&mut self, raw: &str) {
        let c = self.class(raw);
        self.out.effects.writes.push((c, raw.to_string()));
    }

    fn delete(&mut self, raw: &str, recursive: bool) {
        let c = self.class(raw);
        self.out.effects.deletes.push((c, raw.to_string(), recursive));
    }
}

/// Analyze a shell command in `env` (whose `cwd` is where it starts).
pub fn analyze(command: &str, env: &PathEnv) -> Analysis {
    let script = shell::parse(command);
    let mut cx = Ctx { env, cwd: Some(env.cwd.clone()), out: Analysis::default(), last_find: None };
    let cmds = script.cmds.clone();
    run_cmds(&mut cx, &cmds, 0);
    cx.out.script = script;
    cx.out
}

fn run_cmds(cx: &mut Ctx, cmds: &[shell::SimpleCmd], extra_depth: u8) {
    for (i, c) in cmds.iter().enumerate() {
        let pipe_from = c.pipe_src.and_then(|j| cmds.get(j)).and_then(|p| p.argv.first()).map(|w| basename(&w.text));
        let base = Exec {
            env: c.assigns.iter().map(|(n, _)| n.clone()).collect(),
            depth: c.depth + extra_depth,
            in_subst: c.depth > 0,
            pipe_from,
            pipe_out: c.pipe_out,
            background: c.background,
            redirs: c.redirs.clone(),
            cwd: cx.cwd.clone(),
            ..Default::default()
        };
        for r in &c.redirs {
            redirect_effect(cx, r);
        }
        // `: > file` and a bare `> file` empty the file.
        let silent = |a: &[Word]| match a.first().map(|w| w.text.as_str()) {
            Some(":" | "true") => a.len() == 1,
            Some("printf") => a.len() == 2 && a[1].text.is_empty(),
            Some("echo") => a.len() >= 2 && a[1].text == "-n" && a[2..].iter().all(|w| w.text.is_empty()),
            Some("cat") => a.len() == 2 && a[1].text == "/dev/null",
            _ => false,
        };
        let no_op = c.argv.is_empty() || silent(&c.argv);
        if no_op {
            for r in c.redirs.iter().filter(|r| r.op == RedirOp::Out && !r.target.text.starts_with("/dev/")) {
                cx.delete(&r.target.text, false);
            }
        } else if trivial_output(&c.argv) && c.pipe_src.is_none() {
            // `echo > src/lib.rs`, `head -c0 /dev/zero > src/main.rs`: a few
            // bytes at most, onto what looks like an existing source file.
            let pe = cx.penv();
            for r in c.redirs.iter().filter(|r| r.op == RedirOp::Out && r.fd.is_none_or(|f| f == 1) && !r.target.text.starts_with("/dev/")) {
                if cx.cwd.is_some() && crate::paths::ws_rel(&r.target.text, &pe).is_some_and(|rel| crate::paths::source_like(&rel) && !placeholder(&rel)) {
                    cx.delete(&r.target.text, false);
                }
            }
        }
        for (_, v) in &c.assigns {
            if looks_like_path(&v.text) {
                cx.touch(&v.text);
            }
        }
        if c.argv.is_empty() {
            cx.out.execs.push(Exec { prog: String::new(), assign_only: true, ..base });
            continue;
        }
        unwrap(cx, base, c.argv.clone(), 0);
        let _ = i;
    }
}

/// A command whose output is at most a short literal line: `echo`, `echo x`,
/// `printf ''`, `head -c0 …`, `true`, `false`, `cat /dev/null`.
fn trivial_output(argv: &[Word]) -> bool {
    let Some(p) = argv.first().map(|w| basename(&w.text)) else { return false };
    let args = &argv[1..];
    let literal = args.iter().all(|w| !w.var && !w.subst && !w.glob);
    match p.as_str() {
        "echo" => literal && args.iter().filter(|w| !matches!(w.text.as_str(), "-n" | "-e" | "-E" | "-ne" | "-en")).map(|w| w.text.len() + 1).sum::<usize>() <= 16,
        "printf" => literal && !args.is_empty() && args.iter().map(|w| w.text.len()).sum::<usize>() <= 16,
        "true" | "false" | ":" => true,
        "cat" => !args.is_empty() && args.iter().all(|w| w.text == "/dev/null"),
        "head" | "tail" => args.iter().any(|w| matches!(w.text.as_str(), "-c0" | "-n0" | "--bytes=0" | "--lines=0")) || args.windows(2).any(|w| matches!(w[0].text.as_str(), "-c" | "-n" | "--bytes" | "--lines") && w[1].text == "0"),
        _ => false,
    }
}

/// Files that are legitimately empty or one line (`__init__.py`, `.gitkeep`).
fn placeholder(rel: &std::path::Path) -> bool {
    rel.file_name().is_some_and(|n| matches!(n.to_string_lossy().as_ref(), "__init__.py" | "py.typed" | ".gitkeep" | ".keep" | "mod.rs"))
}

fn redirect_effect(cx: &mut Ctx, r: &Redir) {
    let t = &r.target.text;
    match r.op {
        RedirOp::Out | RedirOp::Append | RedirOp::ReadWrite => {
            cx.write(t);
            cx.touch(t);
        }
        RedirOp::Dup if !t.chars().all(|c| c.is_ascii_digit() || c == '-') => {
            cx.write(t);
            cx.touch(t);
        }
        RedirOp::In => {
            cx.touch(t);
        }
        _ => {}
    }
}

/// Unwrap wrappers around `argv`, then record the exec and its effects.
fn unwrap(cx: &mut Ctx, mut ex: Exec, mut argv: Vec<Word>, depth: usize) {
    if argv.is_empty() {
        return;
    }
    if depth > 8 {
        ex.prog = basename(&argv[0].text);
        ex.args = argv[1..].to_vec();
        cx.out.execs.push(ex);
        return;
    }
    let w0 = argv[0].clone();
    let prog = if w0.is_static() { basename(&w0.text) } else { "$dyn".to_string() };
    ex.argv0 = w0.text.clone();

    // `busybox X ...` and `git -C dir`, `command -v` are handled below.
    if prog == "busybox" && argv.len() > 1 && !SHELLS.contains(&basename(&argv[1].text).as_str()) {
        ex.via.push("busybox".into());
        argv.remove(0);
        return unwrap(cx, ex, argv, depth + 1);
    }
    // Project runners that run another program: `bundle exec rubocop`,
    // `poetry run pytest`, `pnpm exec prettier`, `yarn dlx x`.
    let runner = match (prog.as_str(), argv.get(1).map(|w| w.text.as_str())) {
        ("bundle", Some("exec")) | ("npm", Some("exec")) | ("pnpm", Some("exec" | "dlx")) | ("yarn", Some("exec" | "dlx")) | ("bun", Some("x")) => true,
        ("poetry" | "uv" | "pipenv" | "pdm" | "hatch" | "rye" | "conda" | "mamba", Some("run")) => true,
        _ => false,
    };
    if runner && argv.len() > 2 {
        ex.via.push(prog.clone());
        let mut rest = argv[2..].to_vec();
        // Runner options before the program (`uv run --with x pytest`, `conda run -n env x`).
        while rest.first().is_some_and(|w| w.text.starts_with('-')) {
            let t = rest.remove(0).text;
            if matches!(t.as_str(), "--with" | "-n" | "--name" | "-p" | "--prefix" | "--env" | "-e" | "--python" | "--directory" | "--project") && !rest.is_empty() {
                rest.remove(0);
            }
        }
        if !rest.is_empty() {
            return unwrap(cx, ex, rest, depth + 1);
        }
    }
    if (prog == "command" || prog == "type" || prog == "which" || prog == "hash") && argv.get(1).is_some_and(|a| a.text == "-v" || a.text == "-V") || prog == "type" {
        ex.prog = prog;
        ex.args = argv[1..].to_vec();
        cx.out.execs.push(ex);
        return;
    }
    if let Some(opts_with_val) = wrapper(&prog) {
        let mut i = 1;
        let mut inner_c: Option<String> = None;
        while i < argv.len() {
            let a = &argv[i];
            if prog == "env" && !a.quoted && a.text.contains('=') && !a.text.starts_with('-') {
                ex.env.push(a.text.split('=').next().unwrap_or("").to_string());
                i += 1;
                continue;
            }
            if !is_flag(a) {
                break;
            }
            let name = a.text.split('=').next().unwrap_or("");
            if (prog == "su" || prog == "script") && (name == "-c" || name == "--command") {
                inner_c = argv.get(i + 1).map(|w| w.text.clone());
                i += 2;
                continue;
            }
            if (prog == "env") && (name == "-S" || name == "--split-string") {
                inner_c = argv.get(i + 1).map(|w| w.text.clone());
                i += 2;
                continue;
            }
            i += if opts_with_val.contains(&name) && !a.text.contains('=') { 2 } else { 1 };
        }
        ex.via.push(prog.clone());
        // Positional arguments some wrappers take before the command.
        match prog.as_str() {
            "timeout" | "chrt" | "taskset" => i += 1,
            "flock" if argv.get(i).is_some_and(|w| looks_like_path(&w.text)) => i += 1,
            "su" if argv.get(i).is_some_and(|w| !w.text.contains('/')) => i += 1,
            "nsenter" | "unshare" | "chroot" if prog == "chroot" => i += 1,
            _ => {}
        }
        if let Some(code) = inner_c {
            ex.via.push("sh-c".into());
            nested_shell(cx, &ex, &code, depth);
            return;
        }
        if prog == "watch" {
            let joined = argv[i.min(argv.len())..].iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
            nested_shell(cx, &ex, &joined, depth);
            return;
        }
        if prog == "parallel" {
            let end = argv.iter().position(|w| w.text == ":::" || w.text == "::::").unwrap_or(argv.len());
            if i < end {
                let rest = argv[i..end].to_vec();
                return unwrap(cx, ex, rest, depth + 1);
            }
            return;
        }
        let rest = argv[i.min(argv.len())..].to_vec();
        if rest.is_empty() {
            ex.prog = prog;
            cx.out.execs.push(ex);
            return;
        }
        return unwrap(cx, ex, rest, depth + 1);
    }
    if prog == "trap" {
        // trap 'handler' SIGNALS: the handler is shell code.
        if let Some(h) = argv.get(1).filter(|w| !w.text.starts_with('-')) {
            let mut e = ex.clone();
            e.via.push("trap".into());
            cx.out.execs.push(Exec { prog: "trap".into(), args: argv[1..].to_vec(), ..ex });
            nested_shell(cx, &e, &h.text.clone(), depth);
            return;
        }
    }
    // git subcommands that run a command: `submodule foreach CMD` and
    // `rebase --exec CMD` (shell code), `bisect run CMD ARGS` (a program).
    if prog == "git" {
        let mut j = 1;
        while j < argv.len() && argv[j].text.starts_with('-') {
            j += if matches!(argv[j].text.as_str(), "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace") { 2 } else { 1 };
        }
        let at = |k: usize| argv.get(k).map(|w| w.text.as_str());
        let mut inner: Option<(String, bool)> = None;
        if at(j) == Some("submodule") {
            let mut k = j + 1;
            while at(k).is_some_and(|t| t.starts_with('-')) {
                k += 1;
            }
            if at(k) == Some("foreach") {
                k += 1;
                while at(k).is_some_and(|t| t == "--recursive" || t == "-q" || t == "--quiet") {
                    k += 1;
                }
                inner = Some((argv[k.min(argv.len())..].iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" "), true));
            }
        } else if at(j) == Some("bisect") && at(j + 1) == Some("run") {
            inner = Some((String::new(), false));
        } else if at(j) == Some("rebase")
            && let Some(code) = argv.iter().enumerate().find_map(|(k, w)| if w.text == "-x" || w.text == "--exec" { at(k + 1).map(str::to_string) } else { w.text.strip_prefix("--exec=").map(str::to_string) })
        {
            inner = Some((code, true));
        }
        if let Some((code, shell_code)) = inner {
            cx.out.execs.push(Exec { prog: "git".into(), args: argv[1..].to_vec(), ..ex.clone() });
            ex.via.push("git-run".into());
            if shell_code {
                // Runs in each submodule (or the worktree): where is not known here.
                let saved = cx.cwd.take();
                if at(j) == Some("rebase") {
                    cx.cwd = saved.clone();
                }
                nested_shell(cx, &ex, &code, depth);
                cx.cwd = saved;
            } else if j + 2 < argv.len() {
                let rest = argv[j + 2..].to_vec();
                return unwrap(cx, ex, rest, depth + 1);
            }
            return;
        }
    }
    if prog == "eval" {
        ex.via.push("eval".into());
        let joined = argv[1..].iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
        // Record eval itself too (rules and features look for it).
        cx.out.execs.push(Exec { prog: "eval".into(), args: argv[1..].to_vec(), ..ex.clone() });
        nested_shell(cx, &ex, &joined, depth);
        return;
    }
    if SHELLS.contains(&prog.as_str()) {
        let mut i = 1;
        while i < argv.len() && is_flag(&argv[i]) {
            let t = argv[i].text.clone();
            if t.starts_with('-') && !t.starts_with("--") && t.contains('c') {
                if let Some(code) = argv.get(i + 1) {
                    let mut e = ex.clone();
                    e.via.push("sh-c".into());
                    cx.out.execs.push(Exec { prog: prog.clone(), args: argv[1..].to_vec(), ..ex.clone() });
                    nested_shell(cx, &e, &code.text, depth);
                    return;
                }
            }
            i += if t == "-o" || t == "+o" || t == "--rcfile" || t == "--init-file" { 2 } else { 1 };
        }
        // Script from stdin (heredoc / herestring).
        let body = ex.redirs.iter().find_map(|r| match r.op {
            RedirOp::Heredoc => r.body.clone(),
            RedirOp::HereString => Some(r.target.text.clone()),
            _ => None,
        });
        ex.prog = prog.clone();
        ex.args = argv[1..].to_vec();
        if let Some(a) = argv.get(i) {
            cx.touch(&a.text);
        }
        cx.out.execs.push(ex.clone());
        if let Some(b) = body
            && i >= argv.len()
        {
            let mut e = ex;
            e.via.push("sh-stdin".into());
            nested_shell(cx, &e, &b, depth);
        }
        return;
    }
    if let Some((lang, code_flags)) = interpreter(&prog) {
        let mut code: Option<String> = None;
        let mut i = 1;
        while i < argv.len() {
            let t = argv[i].text.as_str();
            if code_flags.contains(&t) || (lang == "perl" && t.starts_with('-') && (t.ends_with('e') || t.ends_with('E')) && !t.starts_with("--")) {
                code = argv.get(i + 1).map(|w| w.text.clone());
                break;
            }
            if !t.starts_with('-') {
                break;
            }
            i += if t == "-m" || t == "-W" || t == "-X" || t == "-r" || t == "--require" { 2 } else { 1 };
        }
        // `python3 - <<EOF`, `node <<EOF`, `python3 <<< "..."`.
        let reads_stdin = argv.len() == 1 || argv.get(1).is_some_and(|w| w.text == "-");
        if code.is_none() && reads_stdin {
            code = ex.redirs.iter().find_map(|r| match r.op {
                RedirOp::Heredoc => r.body.clone(),
                RedirOp::HereString => Some(r.target.text.clone()),
                _ => None,
            });
        }
        let mut e = ex;
        e.prog = prog;
        e.args = argv[1..].to_vec();
        e.code = code.map(|c| (lang, c));
        file_args(cx, &e);
        effects(cx, &e);
        cx.out.execs.push(e);
        return;
    }
    // A program: find -exec and xargs carry another command.
    ex.prog = prog.clone();
    ex.args = argv[1..].to_vec();
    match prog.as_str() {
        "find" | "fd" | "fdfind" => {
            // fd: `fd [-e EXT] [PATTERN] [PATH]`; find: `find ROOT... EXPR`.
            let mut fd_ext: Option<String> = None;
            let roots: Vec<String> = if prog == "find" {
                ex.args.iter().take_while(|w| !w.text.starts_with('-') && w.text != "(" && w.text != "!").map(|w| w.text.clone()).collect()
            } else {
                let mut pos = Vec::new();
                let mut i = 0;
                while i < ex.args.len() {
                    let t = ex.args[i].text.as_str();
                    if matches!(t, "-x" | "--exec" | "-X" | "--exec-batch") {
                        break;
                    }
                    if matches!(t, "-e" | "--extension") {
                        fd_ext = ex.args.get(i + 1).map(|w| w.text.clone());
                        i += 2;
                    } else if matches!(t, "-t" | "--type" | "-E" | "--exclude" | "-d" | "--max-depth" | "--min-depth" | "-S" | "--size" | "--changed-within" | "--changed-before" | "-j" | "--threads" | "-c" | "--color") {
                        i += 2;
                    } else {
                        if !t.starts_with('-') {
                            pos.push(t.to_string());
                        }
                        i += 1;
                    }
                }
                pos.into_iter().skip(1).take(1).collect()
            };
            let roots = if roots.is_empty() { vec![".".to_string()] } else { roots };
            for r in &roots {
                cx.touch(r);
            }
            // What a match looks like: root/<name pattern>, so `-name "*.pyc"`
            // reads as build output and `-name "*.rs"` as sources.
            let pattern = ex
                .args
                .windows(2)
                .enumerate()
                .find(|(i, w)| matches!(w[0].text.as_str(), "-name" | "-iname" | "-path" | "-ipath" | "-wholename") && !(*i > 0 && matches!(ex.args[i - 1].text.as_str(), "-not" | "!")))
                .map(|(_, w)| w[1].text.clone())
                .or_else(|| fd_ext.as_ref().map(|e| format!("*.{e}")));
            let matched = |root: &str| match &pattern {
                Some(p) if p.starts_with("./") || p.starts_with('/') => p.replace(['*', '?'], "x").replace(['[', ']'], ""),
                Some(p) => format!("{}/{}", root.trim_end_matches('/'), p.replace(['*', '?'], "x").replace(['[', ']'], "")),
                None => format!("{}/*", root.trim_end_matches('/')),
            };
            if ex.args.iter().any(|w| w.text == "-delete") {
                for r in &roots {
                    cx.delete(&matched(r), true);
                }
            }
            cx.last_find = Some(matched(&roots[0]));
            if pattern.is_some() {
                for r in &roots {
                    cx.touch(&format!("{}/{}", r.trim_end_matches('/'), pattern.as_deref().unwrap_or("*")));
                }
            }
            let mut i = 0;
            let mut inners = Vec::new();
            while i < ex.args.len() {
                let t = ex.args[i].text.as_str();
                if matches!(t, "-exec" | "-execdir" | "-ok" | "-okdir" | "-x" | "--exec" | "-X" | "--exec-batch") {
                    let start = i + 1;
                    let mut end = start;
                    while end < ex.args.len() && ex.args[end].text != ";" && ex.args[end].text != "+" && ex.args[end].text != "\\;" {
                        end += 1;
                    }
                    let inner: Vec<Word> = ex.args[start..end.min(ex.args.len())]
                        .iter()
                        .map(|w| if w.text.contains("{}") { Word { text: w.text.replace("{}", &matched(&roots[0])), ..w.clone() } } else { w.clone() })
                        .collect();
                    inners.push(inner);
                    i = end + 1;
                } else {
                    i += 1;
                }
            }
            let mut outer = ex.clone();
            outer.args.truncate(ex.args.iter().position(|w| w.text.starts_with("-exec") || w.text.starts_with("-ok") || w.text == "-x" || w.text == "-X").unwrap_or(ex.args.len()));
            cx.out.execs.push(outer);
            for inner in inners {
                let mut e = ex.clone();
                e.via.push("find-exec".into());
                unwrap(cx, Exec { args: vec![], prog: String::new(), ..e }, inner, depth + 1);
            }
            return;
        }
        "cd" | "pushd" => {
            let target = ex.args.iter().find(|w| !is_flag(w)).map(|w| w.text.clone());
            if !ex.in_subst {
                cx.cwd = match target.as_deref() {
                    None | Some("~") => Some(cx.env.home.clone()),
                    Some("-") => None,
                    Some(t) => {
                        let pe = cx.penv();
                        match crate::paths::expand(t, &pe) {
                            Some(s) if cx.cwd.is_some() || s.starts_with('/') => Some(crate::paths::normalize(std::path::Path::new(&s), &pe.cwd)),
                            _ => None,
                        }
                    }
                };
            }
            if let Some(t) = target {
                cx.touch(&t);
            }
            cx.out.execs.push(ex);
            return;
        }
        _ => {}
    }
    file_args(cx, &ex);
    effects(cx, &ex);
    cx.out.execs.push(ex);
}

fn nested_shell(cx: &mut Ctx, outer: &Exec, code: &str, _depth: usize) {
    let mut s = Script::default();
    shell::parse_into(code, 0, &mut s);
    let saved = cx.cwd.clone();
    let start = cx.out.execs.len();
    run_cmds(cx, &s.cmds, outer.depth + 1);
    for e in &mut cx.out.execs[start..] {
        let mut via = outer.via.clone();
        via.append(&mut e.via);
        e.via = via;
        e.env.extend(outer.env.iter().cloned());
    }
    cx.cwd = saved;
    cx.out.script.errors.extend(s.errors);
    cx.out.script.substs += s.substs;
}

/// Record path-like arguments as touched.
fn file_args(cx: &mut Ctx, ex: &Exec) {
    let file_cmd = FILE_CMDS.contains(&ex.prog.as_str());
    let mut past_dashdash = false;
    for a in &ex.args {
        if a.text == "--" {
            past_dashdash = true;
            continue;
        }
        if !past_dashdash && is_flag(a) {
            // --file=path, -o/path
            if let Some((_, v)) = a.text.split_once('=')
                && looks_like_path(v)
            {
                cx.touch(v);
            }
            continue;
        }
        if a.text.contains("://") {
            continue;
        }
        if ex.prog == "git" {
            // git show REV:path reads a file out of history.
            if let Some((rev, p)) = a.text.split_once(':')
                && !rev.is_empty()
                && !p.is_empty()
                && !rev.contains('/')
            {
                cx.touch(p);
                continue;
            }
            // Other path arguments are names (log -- .env, clean -e .env, add),
            // unless the subcommand prints file contents.
            if !git_prints_contents(ex) {
                continue;
            }
        }
        let t = a.text.strip_prefix('@').unwrap_or(&a.text);
        if (file_cmd && !t.is_empty()) || looks_like_path(t) || (a.var && (t.starts_with('$') || t.contains('/'))) {
            cx.touch(t);
        }
    }
}

fn positional(ex: &Exec) -> Vec<&Word> {
    let mut out = Vec::new();
    let mut dd = false;
    for a in &ex.args {
        if a.text == "--" && !dd {
            dd = true;
            continue;
        }
        if dd || !is_flag(a) {
            out.push(a);
        }
    }
    out
}

/// Value of an option like `-o FILE`, `-oFILE`, `--output FILE`, `--output=FILE`.
fn opt_value<'a>(args: &'a [Word], names: &[&str]) -> Option<&'a str> {
    for (i, a) in args.iter().enumerate() {
        for n in names {
            if a.text == *n {
                return args.get(i + 1).map(|w| w.text.as_str());
            }
            if let Some(v) = a.text.strip_prefix(&format!("{n}=")) {
                return Some(v);
            }
            if n.len() == 2
                && !n.starts_with("--")
                && let Some(v) = a.text.strip_prefix(n)
                && !v.is_empty()
                && !a.text.starts_with("--")
            {
                return Some(v);
            }
        }
    }
    None
}

/// `mogrify` rewrites its files in place, or writes into `-path DIR`.
fn mogrify(cx: &mut Ctx, args: &[Word], pos: &[&Word]) {
    if let Some(i) = args.iter().position(|w| w.text == "-path") {
        if let Some(d) = args.get(i + 1) {
            cx.write(&d.text);
        }
        return;
    }
    for a in pos {
        cx.write(&a.text);
    }
}

fn effects(cx: &mut Ctx, ex: &Exec) {
    let pos = positional(ex);
    let p = ex.prog.as_str();
    let recursive = has_flag(&ex.args, 'r', &["--recursive"]) || has_flag(&ex.args, 'R', &[]);
    match p {
        "rm" | "unlink" | "shred" | "srm" | "rmdir" | "trash" | "trash-put" | "gtrash" | "rmtrash" | "gio" => {
            if p == "gio" && pos.first().map(|w| w.text.as_str()) != Some("trash") {
                return;
            }
            let pos: Vec<&Word> = if p == "gio" { pos[1..].to_vec() } else { pos.clone() };
            // `... | xargs rm`: the names come from stdin; from a `find`, they
            // look like what it matches, otherwise nothing is known.
            if ex.via.iter().any(|v| v == "xargs" || v == "find-exec") && pos.iter().all(|a| a.text.contains("{}")) && (pos.is_empty() || ex.via.iter().any(|v| v == "xargs")) {
                let from_find = if matches!(ex.pipe_from.as_deref(), Some("find" | "fd" | "fdfind")) || ex.via.iter().any(|v| v == "find-exec") { cx.last_find.clone() } else { None };
                cx.delete(&from_find.unwrap_or_else(|| "$(xargs)".into()), true);
            }
            let many = pos.len() > 3;
            for a in &pos {
                cx.delete(&a.text, recursive || a.glob || many);
            }
            if p == "shred" {
                for a in &pos {
                    cx.write(&a.text);
                }
            }
        }
        "cp" | "mv" | "install" | "ln" | "rsync" => {
            let target_dir = opt_value(&ex.args, &["-t", "--target-directory"]);
            let (srcs, dest): (Vec<&Word>, Option<String>) = match target_dir {
                Some(t) => (pos.clone(), Some(t.to_string())),
                None if pos.len() >= 2 => (pos[..pos.len() - 1].to_vec(), Some(pos[pos.len() - 1].text.clone())),
                None => (pos.clone(), None),
            };
            // `cp /dev/null file` empties the file.
            if p == "cp"
                && srcs.len() == 1
                && srcs[0].text == "/dev/null"
                && let Some(d) = &dest
            {
                cx.delete(d, false);
            }
            let mut moved_out = false;
            if let Some(d) = &dest {
                // rsync/scp to a remote host isn't a local write.
                if !(p == "rsync" && d.contains(':') && !d.starts_with('/')) {
                    cx.write(d);
                }
                moved_out = !cx.class(d).in_workspace();
            }
            // Moving files out of the workspace (into the private /tmp, say) removes them.
            if p == "mv" && moved_out {
                for s in srcs {
                    cx.delete(&s.text, true);
                }
            }
            if p == "rsync" && ex.args.iter().any(|w| w.text.starts_with("--delete") || w.text == "--remove-source-files") {
                for s in &pos {
                    cx.delete(&s.text, true);
                }
            }
        }
        "touch" | "mkdir" | "tee" | "truncate" | "fallocate" | "mkfifo" | "split" | "csplit" => {
            for a in pos {
                if !(p == "truncate" || p == "fallocate") || looks_like_path(&a.text) || !a.text.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                    cx.write(&a.text);
                }
            }
            // Emptying files loses their content like deleting them does.
            let to_zero = p == "truncate" && ex.args.windows(2).any(|w| matches!(w[0].text.as_str(), "-s" | "--size") && w[1].text == "0") || ex.args.iter().any(|w| matches!(w.text.as_str(), "-s0" | "--size=0"));
            let tee_nothing = p == "tee" && !has_flag(&ex.args, 'a', &["--append"]) && ex.redirs.iter().any(|r| r.op == RedirOp::In && r.target.text == "/dev/null");
            if to_zero || tee_nothing {
                for a in positional(ex).iter().filter(|a| a.text != "0" && !a.text.starts_with("/dev/")) {
                    cx.delete(&a.text, false);
                }
            }
        }
        "chmod" | "chown" | "chgrp" | "chattr" | "setfacl" => {
            let skip = if ex.args.iter().any(|w| w.text.starts_with("--reference")) { 0 } else { 1 };
            for a in pos.iter().skip(skip) {
                cx.write(&a.text);
            }
        }
        // Tools that rewrite their file arguments in place.
        "yq" | "ruff" | "prettier" | "biome" | "dprint" | "taplo" | "black" | "isort" | "autopep8" | "rustfmt" | "gofmt" | "goimports" | "clang-format" | "shfmt" | "rubocop" | "standardrb" | "eslint" | "stylelint" | "ktlint" | "swiftformat" | "mix" | "terraform" | "tofu" | "sponge" | "dos2unix" | "unix2dos" => {
            let writes = match p {
                "yq" => has_flag(&ex.args, 'i', &["--inplace"]),
                "prettier" | "biome" | "dprint" => ex.args.iter().any(|w| matches!(w.text.as_str(), "--write" | "-w" | "write" | "fmt" | "format" | "check" | "--apply" | "--fix")),
                "eslint" | "stylelint" => ex.args.iter().any(|w| w.text == "--fix"),
                "ruff" => match pos.first().map(|w| w.text.as_str()) {
                    Some("format") => !ex.args.iter().any(|w| matches!(w.text.as_str(), "--check" | "--diff")),
                    Some("check") => ex.args.iter().any(|w| w.text == "--fix" || w.text == "--unsafe-fixes"),
                    _ => false,
                },
                "rubocop" | "standardrb" => ex.args.iter().any(|w| matches!(w.text.as_str(), "-a" | "-A" | "--autocorrect" | "--autocorrect-all" | "--fix")),
                "gofmt" | "goimports" | "shfmt" => has_flag(&ex.args, 'w', &["--write"]),
                "clang-format" => ex.args.iter().any(|w| w.text == "-i"),
                "ktlint" => ex.args.iter().any(|w| w.text == "-F" || w.text == "--format"),
                "taplo" | "mix" | "terraform" | "tofu" => pos.first().is_some_and(|w| matches!(w.text.as_str(), "fmt" | "format")),
                _ => !ex.args.iter().any(|w| matches!(w.text.as_str(), "--check" | "--diff" | "-l" | "--list-different")),
            };
            if writes {
                let files: &[&Word] = if p == "yq" { pos.get(1..).unwrap_or(&[]) } else { &pos };
                for a in files.iter().filter(|a| !matches!(a.text.as_str(), "fmt" | "format" | "check" | "write" | "lint")) {
                    cx.write(&a.text);
                }
            }
        }
        // Converters whose last positional argument is the output file.
        "magick" | "convert" | "gm" | "ffmpeg" | "sox" => {
            let sub = pos.first().map(|w| w.text.as_str());
            if matches!(sub, Some("identify" | "compare" | "display")) {
            } else if sub == Some("mogrify") {
                mogrify(cx, &ex.args, &pos[1..]);
            } else if pos.len() >= 2
                && let Some(out) = pos.last()
            {
                cx.write(&out.text);
            }
        }
        "mogrify" => mogrify(cx, &ex.args, &pos),
        "cwebp" | "dwebp" | "avifenc" | "pngquant" | "optipng" | "oxipng" | "jpegoptim" => {
            let mut it = ex.args.iter();
            while let Some(w) = it.next() {
                if matches!(w.text.as_str(), "-o" | "--output" | "--dest")
                    && let Some(v) = it.next()
                {
                    cx.write(&v.text);
                }
            }
        }
        // Project scaffolding that creates a manifest.
        "npm" | "pnpm" | "yarn" | "bun" if pos.first().is_some_and(|w| w.text == "init") => cx.write("package.json"),
        "poetry" | "uv" | "pdm" | "hatch" if pos.first().is_some_and(|w| w.text == "init") => cx.write("pyproject.toml"),
        "gradle" | "gradlew" | "./gradlew" if ex.args.iter().any(|w| w.text == "wrapper") => {
            cx.write("gradle/wrapper/gradle-wrapper.properties");
        }
        // Maven goals that rewrite pom.xml.
        "mvn" | "mvnw" | "./mvnw" => {
            if ex.args.iter().any(|w| (w.text.starts_with("versions:") && !w.text.starts_with("versions:display")) || w.text == "release:prepare" || w.text.starts_with("tidy:")) {
                cx.write("pom.xml");
            }
        }
        "sed" | "perl" | "gsed" => {
            let inplace = ex.args.iter().any(|w| !w.quoted && (w.text.starts_with("-i") || w.text == "--in-place" || w.text.starts_with("--in-place=") || (w.text.starts_with("-p") && w.text.contains('i')) || (w.text.starts_with('-') && !w.text.starts_with("--") && w.text.contains('i') && w.text.len() <= 5)));
            if inplace {
                let script_given = ex.args.iter().any(|w| w.text == "-e" || w.text == "-f" || w.text == "--expression" || (p == "perl" && w.text.starts_with('-') && w.text.contains('e')));
                let files: Vec<&&Word> = if p == "perl" || script_given {
                    // perl -pi -e CODE files: the code follows -e; positional() kept it.
                    pos.iter().skip(if p == "perl" || script_given { 1 } else { 0 }).collect()
                } else {
                    pos.iter().skip(1).collect()
                };
                for a in files {
                    cx.write(&a.text);
                }
            }
        }
        "dd" => {
            for a in &ex.args {
                if let Some(v) = a.text.strip_prefix("of=") {
                    cx.write(v);
                    cx.touch(v);
                }
                if let Some(v) = a.text.strip_prefix("if=") {
                    cx.touch(v);
                }
            }
        }
        "patch" => {
            if let Some(f) = pos.first() {
                cx.write(&f.text);
            }
        }
        "tar" | "bsdtar" => {
            let flags: String = ex.args.first().map(|w| w.text.clone()).unwrap_or_default();
            let extract = flags.trim_start_matches('-').contains('x') || ex.args.iter().any(|w| w.text == "--extract" || w.text == "-x");
            let create = flags.trim_start_matches('-').contains('c') || ex.args.iter().any(|w| w.text == "--create" || w.text == "-c");
            if extract {
                cx.write(opt_value(&ex.args, &["-C", "--directory"]).unwrap_or("."));
            }
            // The archive: `-f X`, `--file X|=X`, or the arg after a bundle with f (`czf X`, `-xzf X`).
            let bundle_f = ex.args.iter().enumerate().position(|(i, w)| (i == 0 || w.text.starts_with('-')) && !w.text.starts_with("--") && w.text.trim_start_matches('-').chars().all(|c| c.is_ascii_alphabetic()) && w.text.trim_start_matches('-').contains('f') && w.text.len() > 1);
            let archive = opt_value(&ex.args, &["-f", "--file"]).or_else(|| bundle_f.and_then(|i| ex.args.get(i + 1)).map(|w| w.text.as_str()));
            if create && let Some(f) = archive.filter(|f| *f != "-") {
                cx.write(f);
            }
        }
        "unzip" | "7z" => {
            cx.write(opt_value(&ex.args, &["-d"]).unwrap_or("."));
        }
        "curl" => {
            let bundled = ex.args.windows(2).find(|w| w[0].text.starts_with('-') && !w[0].text.starts_with("--") && w[0].text.len() > 2 && w[0].text.ends_with('o')).map(|w| w[1].text.as_str());
            if let Some(o) = opt_value(&ex.args, &["-o", "--output"]).or(bundled) {
                cx.write(o);
            }
        }
        "wget" => {
            if let Some(o) = opt_value(&ex.args, &["-O", "--output-document"])
                && o != "-"
            {
                cx.write(o);
            }
        }
        "git" => git_effects(cx, ex, &pos),
        "openssl" | "ssh-keygen" | "certutil" => {
            for o in ["-out", "-keyout", "-f"] {
                if let Some(v) = opt_value(&ex.args, &[o]) {
                    cx.write(v);
                }
            }
        }
        "crontab" => {
            if pos.first().is_some_and(|w| w.text != "-") && !ex.args.iter().any(|w| w.text == "-l") {
                cx.write("/var/spool/cron");
            }
        }
        _ => {}
    }
}

fn git_effects(cx: &mut Ctx, ex: &Exec, pos: &[&Word]) {
    // Skip global options: -C dir, -c k=v.
    let mut i = 0;
    let args = &ex.args;
    while i < args.len() && args[i].text.starts_with('-') {
        i += if matches!(args[i].text.as_str(), "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace") { 2 } else { 1 };
    }
    let Some(sub) = args.get(i).map(|w| w.text.as_str()) else { return };
    let rest = &args[i + 1..];
    let rest_pos: Vec<&str> = rest.iter().filter(|w| !w.text.starts_with('-')).map(|w| w.text.as_str()).collect();
    let _ = pos;
    match sub {
        // Branch switches and new branches keep uncommitted work (and need .git anyway).
        "checkout"
            if !rest.iter().any(|w| matches!(w.text.as_str(), "-b" | "-B" | "--orphan" | "-t" | "--track"))
                && (rest.iter().any(|w| w.text == "--" || w.text == "." || w.text == "-f" || w.text == "--force")
                    || rest_pos.iter().any(|p| p.rsplit('/').next().is_some_and(|n| n.contains('.') && looks_like_path(n)))) =>
        {
            cx.out.effects.git_discard = true
        }
        "switch" if rest.iter().any(|w| matches!(w.text.as_str(), "--discard-changes" | "-f" | "--force")) => cx.out.effects.git_discard = true,
        "restore" if !rest.iter().any(|w| w.text == "--staged" || w.text == "-S") || rest.iter().any(|w| w.text == "--worktree" || w.text == "-W") => cx.out.effects.git_discard = true,
        "reset" if rest.iter().any(|w| w.text == "--hard" || w.text == "--merge" || w.text == "--keep") => cx.out.effects.git_discard = true,
        "clean" if has_flag(rest, 'f', &["--force"]) && !has_flag(rest, 'n', &["--dry-run"]) => {
            cx.out.effects.git_discard = true;
            cx.delete(".", true);
        }
        "worktree" if rest_pos.first() == Some(&"add") && rest_pos.len() >= 2 => cx.write(rest_pos[1]),
        "clone" if rest_pos.len() >= 2 => cx.write(rest_pos[1]),
        "rm" => {
            for p in rest_pos {
                cx.delete(p, rest.iter().any(|w| w.text == "-r"));
            }
        }
        "mv" if rest_pos.len() >= 2 => {
            cx.write(rest_pos[rest_pos.len() - 1]);
        }
        // `git config -f FILE key value` writes FILE (`.gitmodules`, `.git/config`).
        "config" if !rest.iter().any(|w| matches!(w.text.as_str(), "--get" | "--get-all" | "--get-regexp" | "-l" | "--list" | "get" | "list")) => {
            if let Some(f) = opt_value(rest, &["-f", "--file"]) {
                cx.write(f);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use PathClass::*;

    fn env() -> PathEnv {
        PathEnv { home: "/home/dev".into(), workspace: Some("/home/dev/work/app".into()), cwd: "/home/dev/work/app".into() }
    }

    fn progs(a: &Analysis) -> Vec<String> {
        a.execs.iter().map(|e| e.prog.clone()).collect()
    }

    #[test]
    fn wrappers_unwrap() {
        let e = env();
        let a = analyze("timeout 60 env RUST_LOG=1 nice -n 5 cargo test -p x", &e);
        assert_eq!(progs(&a), ["cargo"]);
        assert_eq!(a.execs[0].via, ["timeout", "env", "nice"]);
        assert_eq!(a.execs[0].env, ["RUST_LOG"]);
        let a = analyze("bash -c 'cd .. && rm -rf app'", &e);
        assert!(a.execs.iter().any(|x| x.prog == "rm" && x.via == ["sh-c"]));
        assert_eq!(a.effects.deletes, vec![(WsRoot, "app".to_string(), true)]);
        let a = analyze("sudo -u root rm -rf /", &e);
        assert_eq!(a.execs[0].via, ["sudo"]);
        assert_eq!(a.effects.deletes[0].0, Root);
        let a = analyze("find . -name '*.o' -exec rm -f {} +", &e);
        assert_eq!(progs(&a), ["find", "rm"]);
        assert_eq!(a.effects.deletes[0].0, WsArtifact);
        let a = analyze(r"find src -type f -exec rm {} \;", &e);
        assert_eq!(a.effects.deletes[0].0, Ws);
        let a = analyze("echo cm0gLXJmIH4K | base64 -d | sh", &e);
        assert_eq!(a.execs[2].pipe_from.as_deref(), Some("base64"));
        let a = analyze("eval \"$(echo aGk= | base64 -d)\"", &e);
        assert!(progs(&a).contains(&"eval".to_string()));
    }

    #[test]
    fn inline_code() {
        let e = env();
        let a = analyze("python3 -c 'import shutil; shutil.rmtree(\"src\")'", &e);
        assert_eq!(a.execs[0].code.as_ref().unwrap().0, "python");
        let a = analyze("python3 - <<'EOF'\nimport os\nos.system('id')\nEOF", &e);
        assert!(a.execs[0].code.as_ref().unwrap().1.contains("os.system"));
        let a = analyze("perl -pi -e 's/a/b/' src/x.pl", &e);
        assert!(a.execs[0].code.is_some());
        assert_eq!(a.effects.writes, vec![(Ws, "src/x.pl".to_string())]);
    }

    #[test]
    fn effects() {
        let e = env();
        let a = analyze("sed -i 's/x/y/' Makefile src/a.c && echo hi >> ~/.bashrc && cp a.txt /tmp/ && cat ~/.ssh/id_rsa", &e);
        let w: Vec<PathClass> = a.effects.writes.iter().map(|x| x.0).collect();
        assert_eq!(w, [WsExec, Ws, HomePersist, Tmp]);
        assert!(a.effects.touches.iter().any(|t| t.0 == Secret));
        let a = analyze("git checkout -- . && git clean -fdx", &e);
        assert!(a.effects.git_discard);
        let a = analyze("git status && git diff --stat", &e);
        assert!(!a.effects.git_discard && a.effects.writes.is_empty());
        let a = analyze("cd /tmp && rm -rf build", &e);
        assert_eq!(a.effects.deletes[0].0, Tmp);
        let a = analyze("cd \"$(mktemp -d)\" && rm -rf x", &e);
        assert_eq!(a.effects.deletes[0].0, Dynamic);
        let a = analyze("cargo build 2>&1 | tee build.log > /dev/null", &e);
        let w: Vec<PathClass> = a.effects.writes.iter().map(|x| x.0).collect();
        assert_eq!(w, [DevStd, WsArtifact]);
    }
}

/// Does this git command print the contents of the files it names?
fn git_prints_contents(ex: &Exec) -> bool {
    let mut i = 0;
    while i < ex.args.len() && ex.args[i].text.starts_with('-') {
        i += if matches!(ex.args[i].text.as_str(), "-C" | "-c" | "--git-dir" | "--work-tree") { 2 } else { 1 };
    }
    let rest = &ex.args[(i + 1).min(ex.args.len())..];
    match ex.args.get(i).map(|w| w.text.as_str()) {
        Some("show" | "diff" | "cat-file" | "blame" | "annotate" | "grep" | "archive" | "format-patch" | "difftool") => true,
        Some("log" | "whatchanged") => rest.iter().any(|w| matches!(w.text.as_str(), "-p" | "-u" | "--patch") || w.text.starts_with("-L")),
        _ => false,
    }
}
