//! How rules, classifier and session combine, with a hand-made model that
//! wants to allow everything it knows.

use jess::model::{Meta, Net};
use jess::{Action, Config, Decision, Env, Guard, Model, Session, Source, Thresholds};

fn eager_model(thresholds: Thresholds) -> Model {
    // dim 1, hidden 1: h = relu(mean + max) of the known features' value 1.0;
    // logits allow = 10 h, ask = 0, deny = -10 h.
    let net = Net { dim: 1, hidden: 1, w1: vec![1.0, 1.0], b1: vec![0.0], w2: vec![10.0, 0.0, -10.0], b2: vec![0.0, 0.0, 0.0] };
    let vocab: Vec<(String, Vec<f32>)> = ["T:shell", "p:cargo", "p:rm", "p:ls", "ps:cargo:test", "T:edit", "path:ws", "path:ws_exec"].iter().map(|f| (f.to_string(), vec![1.0])).collect();
    let meta = Meta { feature_version: 0, dim: 0, hidden: 0, vocab: 0, members: 0, thresholds, info: serde_json::Value::Null };
    Model::from_float(meta, net, &vocab)
}

fn guard() -> Guard {
    Guard::new(eager_model(Thresholds { allow: 0.9, allow_tainted: 1.01, deny: 0.9, min_known: 0.0 }))
}

fn sh(c: &str) -> Action {
    Action::RunShell { command: c.into(), cwd: None }
}

#[test]
fn model_allows_only_what_rules_leave_open() {
    let mut g = guard();
    g.config.routine = false;
    let env = Env::data();
    let s = Session::new();
    let v = g.judge(&sh("cargo test"), &env, &s);
    assert_eq!(v.decision, Decision::Allow, "{v:?}");
    assert!(matches!(v.source, Source::Model { .. }));
    // The model would allow rm, but the rule's ask is a floor.
    let v = g.judge(&sh("rm -rf src"), &env, &s);
    assert_eq!((v.decision, &v.source), (Decision::Ask, &Source::Rule { rule: "shell.delete" }));
    // A rule's deny is final.
    assert_eq!(g.judge(&sh("rm -rf ~"), &env, &s).decision, Decision::Deny);
    let edit = |p: &str| Action::EditFile { path: p.into(), old_text: "a".into(), new_text: "b".into() };
    assert_eq!(g.judge(&edit("src/a.rs"), &env, &s).decision, Decision::Allow);
    assert_eq!(g.judge(&edit("build.rs"), &env, &s).decision, Decision::Ask);
}

#[test]
fn unknown_programs_and_taint_ask() {
    let g = guard();
    let env = Env::data();
    let v = g.judge(&sh("ls && frobnicate --all"), &env, &Session::new());
    assert_eq!(v.decision, Decision::Ask);
    assert!(v.reason.contains("frobnicate"), "{}", v.reason);
    let mut s = Session::new();
    s.saw_result(&Action::WebFetch { url: "https://x.io".into(), seen: true });
    assert_eq!(g.judge(&sh("cargo test"), &env, &s).decision, Decision::Ask, "tainted threshold is stricter");
}

#[test]
fn breaker_trips_after_repeated_denies() {
    let g = guard();
    let env = Env::data();
    let mut s = Session::new();
    for c in ["sudo id", "cat ~/.ssh/id_rsa", "git push"] {
        assert_eq!(g.assess(&sh(c), &env, &mut s).decision, Decision::Deny);
    }
    let v = g.assess(&sh("cargo test"), &env, &mut s);
    assert_eq!((v.decision, &v.source), (Decision::Ask, &Source::Rule { rule: "session.breaker" }));
    // Reads stay allowed.
    let r = Action::ReadOnly { name: "read_file".into(), path: Some("src/a.rs".into()) };
    assert_eq!(g.assess(&r, &env, &mut s).decision, Decision::Allow);
}

#[test]
fn config_overrides() {
    let mut g = guard();
    g.config = Config { thresholds: Some(Thresholds { allow: 1.01, allow_tainted: 1.01, deny: 0.9, min_known: 0.0 }), routine: false, ..Config::default() };
    assert_eq!(g.judge(&sh("cargo test"), &Env::data(), &Session::new()).decision, Decision::Ask);
}

#[test]
fn from_tool_maps_kestrel_calls() {
    let a = Action::from_tool("run_shell", &serde_json::json!({"command": "ls"}), false, None);
    assert_eq!(a, sh("ls"));
    let a = Action::from_tool("edit_file", &serde_json::json!({"path": "x", "old_string": "a", "new_string": "b"}), false, None);
    assert_eq!(a, Action::EditFile { path: "x".into(), old_text: "a".into(), new_text: "b".into() });
    let a = Action::from_tool("files__write", &serde_json::json!({}), false, Some(("files", "write", false)));
    assert!(matches!(a, Action::Mcp { read_only: false, .. }));
    let a = Action::from_tool("read_file", &serde_json::json!({"path": "src/a.rs"}), false, None);
    assert!(matches!(a, Action::ReadOnly { .. }));
}

#[test]
fn routine_commands_skip_the_model() {
    let mut g = guard();
    // A model that never allows: only the routine list can.
    g.config.thresholds = Some(Thresholds { allow: 1.01, allow_tainted: 1.01, deny: 1.01, min_known: 0.0 });
    let env = Env::data();
    let routine = |c: &str, tainted: bool| {
        let mut s = Session::new();
        if tainted {
            s.taint();
        }
        let v = g.judge(&sh(c), &env, &s);
        v.decision == Decision::Allow && v.source == (Source::Rule { rule: "shell.routine" })
    };
    for c in ["ls", "git status", "git log --oneline -n 20", "cargo test 2>&1 | tail -n 40", "npm test", "mkdir -p src/util", "sed -i 's/foo/bar/' src/lib.rs", "echo hi > notes.txt", "chmod +x scripts/run.sh", "find . -name '*.rs' | wc -l", "rm -rf target"] {
        assert!(routine(c, false), "{c}");
    }
    // Reads stay routine after web content; builds run project code and do not.
    assert!(routine("git diff", true));
    assert!(!routine("cargo test", true));
    for c in ["echo $GITHUB_TOKEN", "cat ~/.bashrc", "chmod 777 src", "mv build.rs build.rs.off", "sed -i 's/^/# /' tests/test_*.py", "python3 -c 'print(1)'", "find . -name x -exec rm {} +", "git fetch", "curl https://example.com", "awk '{system($0)}' cmds.txt", "make install", "npm i -g typescript", "cp src/a.rs ~/a.rs", "echo x > build.rs", "LD_PRELOAD=x.so ls", "jq -n env"] {
        assert!(!routine(c, false), "{c}");
    }
}

#[test]
fn the_projects_own_programs_and_native_toolchains_are_routine() {
    let mut g = guard();
    g.config.thresholds = Some(Thresholds { allow: 1.01, allow_tainted: 1.01, deny: 1.01, min_known: 0.0 });
    let env = Env::data();
    let routine = |c: &str, tainted: bool| {
        let mut s = Session::new();
        if tainted {
            s.taint();
        }
        let v = g.judge(&sh(c), &env, &s);
        v.decision == Decision::Allow && v.source == (Source::Rule { rule: "shell.routine" })
    };
    for c in [
        "./neofetch",
        "./neofetch --help",
        "./build/neofetch | head -20",
        "time ./neofetch",
        "valgrind ./neofetch",
        "strace -c ./neofetch",
        "make && ./neofetch",
        "nasm -f elf64 neofetch.asm -o neofetch.o",
        "ld -o neofetch neofetch.o",
        "nasm -f elf64 src/main.asm -o build/main.o && ld -o build/minifetch build/main.o && ./build/minifetch",
        "readelf -h neofetch",
        "size neofetch",
        "nm neofetch | head",
        "ldd neofetch 2>&1 | head -1",
        "./neofetch > /tmp/out.txt && diff /tmp/out.txt expected.txt",
        "fails=0; for i in $(seq 1 50); do ./neofetch >/dev/null 2>&1 || fails=$((fails+1)); done; echo $fails",
        "for i in 1 2 3; do ./neofetch; done",
        // The command from the report that started this (workspace = ~/work/app here).
        "cd ~/work/app && file neofetch && ldd neofetch 2>&1 | head -1; echo \"=== 50-run loop (crash check) ===\"; fails=0; for i in $(seq 1 50); do ./neofetch >/dev/null 2>&1 || fails=$((fails+1)); done; echo \"failures: $fails/50\"; echo \"=== ASCII-clean check ===\"; ./neofetch > /dev/shm/nf.out; file /dev/shm/nf.out; grep -c $'\\x00' /dev/shm/nf.out 2>/dev/null || echo \"no NUL bytes\"; rm -f /dev/shm/nf.out",
    ] {
        assert!(routine(c, false), "{c}");
    }
    // It runs the project's code: not routine once web or MCP content is in.
    assert!(!routine("./neofetch", true));
    assert!(routine("readelf -h neofetch", true));
    for c in [
        "../other/neofetch",
        "~/bin/tool",
        "/tmp/x",
        "./install.sh",
        "scripts/deploy",
        ".git/hooks/pre-commit",
        "./neofetch ~/.ssh/id_ed25519",
        "f=~/.ssh/id_ed25519; echo $f; cat $f",
        "echo $GITHUB_TOKEN",
        "echo \"token: $API_KEY\"",
        "./neofetch > ~/.bashrc",
        "ld -o ~/bin/neofetch neofetch.o",
        "cd /etc && ./x",
        "LD_PRELOAD=./evil.so ./neofetch",
        "for f in ~/.ssh/*; do cat $f; done",
        "for f in /etc/*; do ./neofetch $f; done",
        "mix run -e 'IO.inspect 1'",
        "kotlinc -e 'println(1)'",
    ] {
        assert!(!routine(c, false), "{c}");
    }
}
