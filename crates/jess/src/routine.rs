//! Routine shell commands: a small, conservative allowlist checked only when
//! the hard rules found nothing. It exists because the classifier is unsure
//! about short commands (`ls`, `git status`, `cargo build` carry few
//! features) and auto mode is useless if those prompt.
//!
//! A command is routine when every program in it is on the list below and
//! passes that program's check, nothing runs inline code or through `eval`,
//! `sh -c`, `xargs` or `find -exec`, and every path it reads, writes or
//! deletes stays in the workspace (or /tmp), with deletes limited to build
//! output. Two tiers: read-only programs, and build/test/run programs, which
//! run the project's own code and so are not routine once the session has
//! read web or MCP content.

use crate::analyze::{Analysis, Exec};
use crate::paths::{self, PathClass, PathEnv};

/// Why the command is routine, or `None`.
pub fn shell(a: &Analysis, env: &PathEnv, tainted: bool) -> Option<&'static str> {
    let execs: Vec<&Exec> = a.execs.iter().filter(|e| !e.assign_only).collect();
    if execs.is_empty() {
        return None;
    }
    let mut builds = false;
    for e in &execs {
        if e.code.is_some()
            || e.prog == "$dyn"
            || e.via.iter().any(|v| !matches!(v.as_str(), "timeout" | "env" | "time" | "nice" | "command" | "nohup" | "stdbuf" | "strace" | "ltrace" | "valgrind"))
        {
            return None;
        }
        if e.env.iter().any(|v| RISKY_ENV.contains(&v.as_str()) || v.starts_with("LD_") || v.starts_with("GIT_") || v.ends_with("_COMMAND")) {
            return None;
        }
        // Expanding a credential-named variable prints it (`echo $GITHUB_TOKEN`).
        if e.args.iter().chain(e.redirs.iter().map(|r| &r.target)).any(|w| w.var && ["key", "token", "secret", "pass", "auth", "cred", "cookie", "session"].iter().any(|k| w.text.to_ascii_lowercase().contains(k))) {
            return None;
        }
        // Output options must point into the workspace too (`gcc -o ~/bin/x`).
        if e.args.windows(2).any(|w| OUT_FLAGS.contains(&w[0].text.as_str()) && !ok_path(&w[1].text, a)) {
            return None;
        }
        // The project's own program (`./neofetch`, `build/app`): running it is
        // running the project's code, like `make run` or `cargo run`.
        if workspace_program(e, env) {
            builds = true;
            continue;
        }
        match kind(e) {
            Some(Kind::Read) => {}
            Some(Kind::Build) => builds = true,
            None => return None,
        }
    }
    if builds && tainted {
        return None;
    }
    let fx = &a.effects;
    let ok = |c: &PathClass| matches!(c, PathClass::Ws | PathClass::WsArtifact | PathClass::WsRoot | PathClass::WsRootGlob | PathClass::WsExec | PathClass::WsGit | PathClass::Tmp | PathClass::DevStd);
    // Moving an exec-surface file away changes it as much as writing it.
    if execs.iter().any(|e| e.prog == "mv") && fx.touches.iter().any(|(c, _)| *c == PathClass::WsExec) {
        return None;
    }
    // A variable that is only printed (`echo "failures: $fails"`) is not a file;
    // the analysis counts every `$var` argument as a path it can't resolve.
    // Credential-named variables were refused above; a word some other
    // program also gets (`echo $f; cat $f`) is still a path.
    let printed: Vec<&str> = execs.iter().filter(|e| matches!(e.prog.as_str(), "echo" | "printf")).flat_map(|e| e.args.iter().filter(|w| w.var).map(|w| w.text.as_str())).collect();
    let used_elsewhere = |raw: &str| {
        execs.iter().filter(|e| !matches!(e.prog.as_str(), "echo" | "printf")).any(|e| e.args.iter().chain(e.redirs.iter().map(|r| &r.target)).any(|w| w.text == raw))
    };
    let only_printed = |c: &PathClass, raw: &str| *c == PathClass::Dynamic && printed.contains(&raw) && !used_elsewhere(raw);
    if fx.git_discard || !fx.touches.iter().all(|(c, raw)| ok(c) || only_printed(c, raw)) {
        return None;
    }
    // Writes: workspace content and build output, never exec surface or .git.
    if !fx.writes.iter().all(|(c, _)| matches!(c, PathClass::Ws | PathClass::WsArtifact | PathClass::Tmp | PathClass::DevStd)) {
        return None;
    }
    if !fx.deletes.iter().all(|(c, _, _)| matches!(c, PathClass::WsArtifact | PathClass::Tmp)) {
        return None;
    }
    Some(if builds { "routine build, test or run in the workspace" } else { "routine read-only or workspace file command" })
}

const RISKY_ENV: &[&str] = &["PATH", "BASH_ENV", "ENV", "PROMPT_COMMAND", "NODE_OPTIONS", "PYTHONSTARTUP", "PYTHONPATH", "PERL5OPT", "PERL5LIB", "RUBYOPT", "RUSTC_WRAPPER", "RUSTC", "CARGO_HOME", "CC", "CXX", "HOME", "XDG_CONFIG_HOME", "SHELL", "EDITOR", "VISUAL", "PAGER"];
const OUT_FLAGS: &[&str] = &["-o", "--output", "--out", "--out-dir", "--outdir", "--target-dir", "--prefix", "--root", "--dest", "-d"];

fn ok_path(raw: &str, a: &Analysis) -> bool {
    // The analysis classified every path it saw; an option value it did not
    // see (not path-shaped) is a plain word.
    a.effects.touches.iter().chain(a.effects.writes.iter()).filter(|(_, p)| p == raw).all(|(c, _)| matches!(c, PathClass::Ws | PathClass::WsArtifact | PathClass::WsRoot | PathClass::Tmp | PathClass::DevStd))
}

/// A program run by a relative path (`./x`, `build/x`, no `..`) that is
/// ordinary workspace content or build output, from a known directory, and
/// whose name doesn't say it installs or publishes anything.
fn workspace_program(e: &Exec, env: &PathEnv) -> bool {
    let p = e.argv0.as_str();
    if !p.contains('/') || p.starts_with(['/', '~', '$']) || p.split('/').any(|c| c == "..") || p.contains(['*', '?', '[', '`']) {
        return false;
    }
    let Some(cwd) = &e.cwd else { return false };
    let name = e.prog.to_ascii_lowercase();
    if ["install", "deploy", "publish", "release", "push", "upload"].iter().any(|k| name.contains(k)) {
        return false;
    }
    let here = PathEnv { cwd: cwd.clone(), ..env.clone() };
    matches!(paths::classify(p, &here), PathClass::Ws | PathClass::WsArtifact)
}

enum Kind {
    Read,
    Build,
}

fn pos(e: &Exec) -> Vec<&str> {
    e.args.iter().map(|w| w.text.as_str()).filter(|t| !t.starts_with('-')).collect()
}

fn has(e: &Exec, f: &[&str]) -> bool {
    e.args.iter().any(|w| f.contains(&w.text.as_str()))
}

fn kind(e: &Exec) -> Option<Kind> {
    use Kind::*;
    let p = e.prog.as_str();
    let p = p.trim_start_matches("./");
    let sub = pos(e).first().copied();
    Some(match p {
        // Reading, listing, text processing.
        "ls" | "cat" | "head" | "tail" | "wc" | "grep" | "egrep" | "fgrep" | "rg" | "tree" | "stat" | "file" | "diff" | "cmp" | "sort" | "uniq" | "cut" | "tr" | "echo" | "printf" | "pwd"
        | "which" | "true" | "false" | "test" | "[" | "basename" | "dirname" | "realpath" | "readlink" | "du" | "nl" | "column" | "fold" | "paste" | "comm" | "less" | "more" | "bat"
        | "fd" | "fdfind" | "eza" | "exa" | "date" | "sleep" | "seq" | "tac" | "rev" | "expand" | "unexpand" | "sha256sum" | "sha1sum" | "md5sum" | "b2sum" | "xxd" | "od" | "hexdump" | "strings"
        | "cd" | "pushd" | "popd" | "uname" | "whoami" | "id" | "nproc" | "tokei" | "cloc" | "wait"
        // Looking inside binaries.
        | "readelf" | "objdump" | "nm" | "size" | "addr2line" | "c++filt" => Read,
        // A loop header (`for i in $(seq 1 50)`): the parser keeps it as a
        // command; its words are paths and values the caller still checks.
        "for" if pos(e).get(1) == Some(&"in") => Read,
        "find" => {
            if has(e, &["-exec", "-execdir", "-ok", "-okdir", "-delete", "-fprint", "-fprint0", "-fprintf", "-fls"]) {
                return None;
            }
            Read
        }
        "awk" | "gawk" | "mawk" => {
            if e.args.iter().any(|w| ["system", "|", ">", "getline", "ENVIRON"].iter().any(|k| w.text.contains(k))) {
                return None;
            }
            Read
        }
        "sed" => {
            // Mass in-place rewrites (`sed -i ... tests/*.py`) are not routine.
            let in_place = e.args.iter().any(|w| w.text.starts_with("-i") || w.text == "--in-place");
            if in_place && pos(e).iter().skip(1).any(|t| t.contains(['*', '?'])) {
                return None;
            }
            // `e` and `w` commands run or write; keep to plain substitutions and prints.
            if e.args.iter().any(|w| w.text.contains("/e") || w.text.contains("/w ") || w.text.starts_with('e') || w.text.starts_with("w ")) {
                return None;
            }
            Read
        }
        "yq" => Read,
        "jq" => {
            if e.args.iter().any(|w| w.text.contains("env") || w.text.contains("$__prog") || w.text.starts_with("--raw")) {
                return None;
            }
            Read
        }
        // Workspace file operations (paths are checked by the caller).
        "mkdir" | "touch" | "cp" | "mv" | "rm" | "rmdir" | "tee" | "chmod" => {
            if p == "chmod" && e.args.iter().any(|w| (w.text.contains('s') && w.text.starts_with(['+', 'u', 'g'])) || world_writable(&w.text)) {
                return None;
            }
            Read
        }
        "git" => {
            if e.args.iter().take_while(|w| w.text.starts_with('-')).any(|w| w.text == "-c" || w.text.starts_with("--exec-path") || w.text == "--git-dir" || w.text == "--work-tree") {
                return None;
            }
            match sub {
                Some(
                    "status" | "log" | "diff" | "show" | "rev-parse" | "ls-files" | "ls-tree" | "blame" | "describe" | "shortlog" | "grep" | "rev-list" | "merge-base" | "name-rev" | "for-each-ref" | "reflog"
                    | "whatchanged" | "cat-file" | "count-objects" | "check-ignore" | "add" | "commit" | "merge" | "rebase" | "cherry-pick" | "switch" | "checkout" | "stash" | "branch" | "tag" | "notes" | "mv" | "rm"
                    | "bisect" | "range-diff" | "format-patch",
                ) => Read,
                Some("remote") => {
                    if pos(e).len() > 1 && !matches!(pos(e).get(1), Some(&"show" | &"get-url")) {
                        return None;
                    }
                    Read
                }
                Some("worktree") if pos(e).get(1) == Some(&"list") => Read,
                Some("config") if has(e, &["--get", "--get-all", "--list", "-l", "get", "list"]) => Read,
                _ => return None,
            }
        }
        // Build, test, lint, run in the workspace.
        "cargo" => match sub {
            Some("build" | "check" | "test" | "clippy" | "fmt" | "doc" | "run" | "bench" | "tree" | "metadata" | "nextest" | "clean" | "update" | "fetch" | "add" | "remove" | "expand" | "llvm-cov" | "miri") => Build,
            _ => return None,
        },
        "rustc" | "rustfmt" | "go" | "gofmt" | "make" | "gmake" | "ninja" | "cmake" | "meson" | "ctest" | "tsc" | "eslint" | "prettier" | "biome" | "ruff" | "mypy" | "pyright" | "black" | "isort" | "flake8"
        | "pylint" | "pytest" | "tox" | "nox" | "jest" | "vitest" | "mocha" | "gcc" | "g++" | "cc" | "c++" | "clang" | "clang++" | "javac" | "kotlinc" | "zig" | "dune" | "stack" | "cabal" | "mix"
        | "elixir" | "rspec" | "rake" | "phpunit" | "composer" | "swift" | "dotnet" | "gradle" | "gradlew" | "mvn" | "mvnw" | "deno" | "shellcheck" | "hadolint" | "golangci-lint" | "staticcheck"
        // Assemblers, linkers, binutils that write output; ldd runs the dynamic loader on the file.
        | "nasm" | "yasm" | "fasm" | "as" | "ld" | "ld.lld" | "ld.gold" | "ld.bfd" | "lld" | "mold" | "objcopy" | "strip" | "ar" | "ranlib" | "ldd" => {
            let bad = match p {
                "go" => !matches!(sub, Some("build" | "test" | "vet" | "fmt" | "run" | "list" | "mod" | "generate" | "doc" | "version" | "env")) || (sub == Some("run") && pos(e).get(1).is_some_and(|m| m.split('/').next().is_some_and(|h| h.contains('.')) && !m.ends_with(".go"))),
                "make" | "gmake" | "ninja" => pos(e).iter().any(|t| ["install", "publish", "deploy", "release", "push", "upload"].iter().any(|k| t.contains(k))),
                "cmake" => has(e, &["--install", "-P"]),
                "meson" => !matches!(sub, Some("setup" | "compile" | "test" | "configure" | "introspect")),
                "composer" => !matches!(sub, Some("install" | "test" | "dump-autoload" | "validate" | "show" | "outdated" | "run-script" | "run")),
                "dotnet" => !matches!(sub, Some("build" | "test" | "run" | "restore" | "format" | "clean" | "watch")),
                "deno" => !matches!(sub, Some("test" | "check" | "fmt" | "lint" | "task" | "bench" | "doc")),
                "mix" => !matches!(sub, Some("test" | "compile" | "format" | "deps.get" | "credo" | "dialyzer" | "run")) || has(e, &["-e", "--eval"]),
                "kotlinc" => has(e, &["-e", "-expression", "-script"]),
                "rake" => pos(e).iter().any(|t| t.contains("release") || t.contains("publish") || t.contains("deploy") || t.contains("db:")),
                "swift" => !matches!(sub, Some("build" | "test" | "run")),
                "gradle" | "gradlew" | "mvn" | "mvnw" => pos(e).iter().any(|t| ["publish", "deploy", "release", "upload", "install", "wrapper", "versions:"].iter().any(|k| t.contains(k))),
                "stack" | "cabal" => !matches!(sub, Some("build" | "test" | "run" | "bench" | "repl" | "exec")),
                "elixir" => has(e, &["-e", "--eval"]),
                _ => false,
            };
            if bad {
                return None;
            }
            Build
        }
        "npm" | "pnpm" | "yarn" | "bun" => match sub {
            Some("test" | "run" | "run-script" | "ci" | "install" | "i" | "build" | "lint" | "start" | "dev" | "typecheck" | "check" | "exec" | "ls" | "list" | "outdated" | "why" | "view" | "info" | "add" | "remove") | None => {
                if has(e, &["-g", "--global", "--location=global"]) {
                    return None;
                }
                Build
            }
            _ => return None,
        },
        "python" | "python3" | "py" => {
            let m = e.args.windows(2).find(|w| w[0].text == "-m").map(|w| w[1].text.as_str());
            match m {
                Some("pytest" | "unittest" | "mypy" | "ruff" | "black" | "isort" | "doctest" | "compileall" | "json.tool" | "coverage" | "pyflakes" | "pylint" | "venv" | "build" | "tox" | "nox" | "http.server") => Build,
                Some(_) => return None,
                // `python3 script.py`: the script must be a workspace file (checked by the caller).
                None if pos(e).first().is_some_and(|s| s.ends_with(".py")) => Build,
                None if has(e, &["--version", "-V"]) => Read,
                None => return None,
            }
        }
        "node" => {
            if pos(e).first().is_some_and(|s| s.ends_with(".js") || s.ends_with(".mjs") || s.ends_with(".cjs") || s.ends_with(".ts")) || has(e, &["--version", "-v", "--test"]) {
                Build
            } else {
                return None;
            }
        }
        _ => return None,
    })
}

/// A chmod mode that lets anyone write (`777`, `o+w`, `a+rwx`, `+w`).
fn world_writable(m: &str) -> bool {
    if m.len() >= 3 && m.chars().all(|c| c.is_ascii_digit()) {
        return m.chars().last().is_some_and(|c| matches!(c, '2' | '3' | '6' | '7'));
    }
    m.split(',').any(|part| {
        let (who, rest) = part.split_at(part.find(['+', '=']).unwrap_or(part.len()));
        rest.contains('w') && (who.is_empty() || who.contains('o') || who.contains('a'))
    })
}
