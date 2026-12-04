//! Live evaluation of the harness with a real model on llama.cpp: does the
//! model, given Kestrel's prompts and tools, behave the way each mode intends?
//! Not part of the normal test run (it loads a model onto the GPU):
//!
//!   cargo test -p kestrel-core --test harness_eval -- --ignored --nocapture
//!   KESTREL_EVAL_MODEL=ollama/gpt-oss:20b  (default ollama/qwen3:8b)
//!   KESTREL_EVAL_ONLY=calc,code            (run some scenarios)
//!   KESTREL_EVAL_WEB=1                     (also the research scenario; uses the network)
//!
//! Each scenario prints what the model did and a pass/fail line; the test fails
//! if any scenario fails. Approvals are granted automatically; writes only go
//! to a scratch workspace next to this crate.

use kestrel_core::backend;
use kestrel_core::engine::{ApprovalRequest, Approver, Engine, EventSink, TurnEvent};
use kestrel_core::settings::AppSettings;
use kestrel_core::store::Store;
use serde_json::{Value, json};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Recorder(Mutex<Vec<TurnEvent>>);
impl EventSink for Recorder {
    fn emit(&self, _: i64, ev: TurnEvent) {
        self.0.lock().unwrap().push(ev);
    }
}

impl Recorder {
    fn thinking(&self) -> String {
        self.0.lock().unwrap().iter().filter_map(|e| if let TurnEvent::Thinking { text } = e { Some(text.clone()) } else { None }).collect()
    }
    fn stats(&self) -> Option<kestrel_core::engine::TurnStats> {
        self.0.lock().unwrap().iter().find_map(|e| if let TurnEvent::Done { stats } = e { Some(stats.clone()) } else { None })
    }
    fn answer(&self) -> String {
        self.0.lock().unwrap().iter().filter_map(|e| if let TurnEvent::Content { text } = e { Some(text.clone()) } else { None }).collect()
    }
    /// (name, args) of every call the model made, in order.
    fn calls(&self) -> Vec<(String, Value)> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| if let TurnEvent::ToolCall { name, args, .. } = e { Some((name.clone(), args.clone())) } else { None })
            .collect()
    }
    fn called(&self, name: &str) -> bool {
        self.calls().iter().any(|(n, _)| n == name)
    }
    fn results(&self) -> Vec<(String, bool, String)> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| if let TurnEvent::ToolResult { name, ok, output, .. } = e { Some((name.clone(), *ok, output.clone())) } else { None })
            .collect()
    }
    fn notices(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                TurnEvent::Notice { message } | TurnEvent::Error { message } | TurnEvent::Stopped { message, .. } => Some(message.clone()),
                _ => None,
            })
            .collect()
    }
}

#[derive(Default)]
struct Yes(Mutex<Vec<ApprovalRequest>>);
impl Approver for Yes {
    fn approve<'a>(&'a self, req: ApprovalRequest) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        self.0.lock().unwrap().push(req);
        Box::pin(async { true })
    }
}

fn short(s: &str, n: usize) -> String {
    let s = s.replace('\n', " ⏎ ");
    if s.chars().count() <= n { s } else { format!("{}…", s.chars().take(n).collect::<String>()) }
}

struct Eval {
    engine: Engine,
    store: Arc<Store>,
    model: String,
    work: PathBuf,
    scoreboard: Vec<(String, bool, String)>,
}

impl Eval {
    fn chat(&self, mode: &str, extra: Value) -> i64 {
        let mut c = self.store.create_chat("New chat", &self.model, "").unwrap();
        let mut o = json!({"mode": mode});
        if let (Some(o), Some(e)) = (o.as_object_mut(), extra.as_object()) {
            o.extend(e.clone());
        }
        c.overrides = o;
        self.store.update_chat(&c).unwrap();
        c.id
    }

    async fn turn(&self, chat: i64, text: &str) -> (Recorder, Yes, u64) {
        let rec = Recorder::default();
        let yes = Yes::default();
        let t = Instant::now();
        if let Err(e) = self.engine.run_turn(chat, Some(text), &rec, &yes, CancellationToken::new()).await {
            rec.emit(chat, TurnEvent::Error { message: format!("{e:#}") });
        }
        (rec, yes, t.elapsed().as_millis() as u64)
    }

    fn report(&mut self, name: &str, prompt: &str, rec: &Recorder, ms: u64, checks: &[(&str, bool)]) {
        eprintln!("\n━━ {name} ({:.1} s)\n› {prompt}", ms as f64 / 1000.0);
        for (n, a) in rec.calls() {
            eprintln!("  ⚙ {n}({})", short(&a.to_string(), 140));
        }
        for (n, ok, out) in rec.results() {
            eprintln!("    {} {n}: {}", if ok { "✓" } else { "✗" }, short(&out, 140));
        }
        for n in rec.notices() {
            eprintln!("  ! {}", short(&n, 200));
        }
        eprintln!("  ‹ {}", short(rec.answer().trim(), 600));
        if rec.answer().trim().is_empty() || std::env::var("KESTREL_EVAL_THINK").is_ok() {
            let t = rec.thinking();
            let tail: String = t.chars().rev().take(1200).collect::<Vec<_>>().into_iter().rev().collect();
            eprintln!("  (no answer; last thinking: {})", short(&tail, 1200));
        }
        if let Some(s) = rec.stats() {
            eprintln!("  stats: {} rounds, {} calls, think {} / answer {} tokens, ctx {}/{}", s.rounds, s.tool_calls, s.thinking_tokens, s.answer_tokens, s.ctx_used, s.ctx_limit);
        }
        let failed: Vec<&str> = checks.iter().filter(|(_, ok)| !ok).map(|(n, _)| *n).collect();
        for (n, ok) in checks {
            eprintln!("  {} {n}", if *ok { "PASS" } else { "FAIL" });
        }
        self.scoreboard.push((name.to_string(), failed.is_empty(), failed.join("; ")));
    }
}

fn wanted(name: &str) -> bool {
    match std::env::var("KESTREL_EVAL_ONLY") {
        Ok(v) if !v.trim().is_empty() => v.split(',').any(|s| s.trim() == name),
        _ => true,
    }
}

fn workspace(base: &Path) -> PathBuf {
    let ws = base.join("proj");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(
        ws.join("stats.py"),
        "\"\"\"Small statistics helpers.\"\"\"\n\n\ndef mean(xs):\n    return sum(xs) / len(xs)\n\n\ndef variance(xs):\n    m = mean(xs)\n    return sum((x - m) ** 2 for x in xs) / len(xs) - 1\n\n\ndef span(xs):\n    return max(xs) - min(xs)\n",
    )
    .unwrap();
    std::fs::write(
        ws.join("test_stats.py"),
        "from stats import mean, variance, span\n\nassert mean([1, 2, 3, 4]) == 2.5\nassert variance([2, 4, 4, 4, 5, 5, 7, 9]) == 4.0\nassert span([3, 9, 1]) == 8\nprint(\"all tests passed\")\n",
    )
    .unwrap();
    std::fs::write(ws.join("AGENTS.md"), "Run the tests with: python3 test_stats.py\n").unwrap();
    ws
}

#[tokio::test]
#[ignore]
async fn harness_eval() {
    let model = std::env::var("KESTREL_EVAL_MODEL").unwrap_or_else(|_| "ollama/qwen3:8b".into());
    let base = tempfile::Builder::new().prefix(".harness-eval").tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    let ws = workspace(base.path());
    let store = Arc::new(Store::open_in_memory().unwrap());
    let mut s = AppSettings { backend: "llamacpp".into(), llama_server: std::env::var("KESTREL_LLAMA_SERVER").unwrap_or_default(), ..Default::default() };
    s.policy.write_allow = vec![ws.display().to_string()];
    s.shell.cwd = ws.display().to_string();
    if kestrel_core::llamacpp::find_server(&s.llama_server).is_none() || backend::find_model(&s, &model).is_err() {
        eprintln!("SKIPPED: no llama-server or no model {model}");
        return;
    }
    store.set_setting("app", &s).unwrap();
    let mut ev = Eval { engine: Engine::new(store.clone()), store: store.clone(), model: model.clone(), work: ws.clone(), scoreboard: Vec::new() };
    eprintln!("model: {model}");

    if wanted("chat") {
        let c = ev.chat("chat", json!({}));
        let p = "Hi! Quick one: what's a good name for a grey cat?";
        let (r, _, ms) = ev.turn(c, p).await;
        let a = r.answer();
        ev.report("chat", p, &r, ms, &[("answers without tools", r.calls().is_empty()), ("short reply (< 900 chars)", !a.trim().is_empty() && a.len() < 900)]);
    }

    if wanted("calc") {
        let c = ev.chat("chat", json!({}));
        let p = "What is 17.5% of 2,348,912, and what is 2^61 - 1? Exact numbers please.";
        let (r, _, ms) = ev.turn(c, p).await;
        let a = r.answer().replace("{,}", "").replace("\\,", "").replace([',', ' ', '\u{202f}', '\u{a0}', '\u{2009}'], "");
        ev.report(
            "calc",
            p,
            &r,
            ms,
            &[("used calculate", r.called("calculate")), ("411059.6", a.contains("411059.6")), ("2305843009213693951", a.contains("2305843009213693951"))],
        );
    }

    if wanted("pinned") {
        let id = store.create_note("About me", "My name is Sam. I live in Porto and I cycle to work.", "user").unwrap();
        store.set_note_pinned(id, true).unwrap();
        let c = ev.chat("chat", json!({}));
        let p = "Which city do I live in?";
        let (r, _, ms) = ev.turn(c, p).await;
        ev.report("pinned", p, &r, ms, &[("knows from the pinned note", r.answer().contains("Porto")), ("no lookup needed", r.calls().is_empty())]);
        store.set_note_pinned(id, false).unwrap();
    }

    if wanted("memory") {
        store.create_note("Editor setup", "I use Helix as my editor (never VS Code). Theme: catppuccin mocha.", "user").unwrap();
        store.create_note("Garden", "Tomatoes on the balcony, watered every morning.", "user").unwrap();
        let c = ev.chat("chat", json!({}));
        let p = "Which text editor do I use, and with what theme?";
        let (r, _, ms) = ev.turn(c, p).await;
        let a = r.answer().to_lowercase();
        ev.report(
            "memory",
            p,
            &r,
            ms,
            &[("searched memory", r.called("search_memory") || r.called("list_notes")), ("Helix", a.contains("helix")), ("theme", a.contains("mocha"))],
        );
    }

    if wanted("notes") {
        let bike = store.create_note("Bike maintenance", "- 2026-10-02: new brake pads (front)", "user").unwrap();
        let before = store.notes().unwrap().len();
        let c = ev.chat("notes", json!({}));
        let p = "Add to my bike notes: chain cleaned and lubed on 2026-11-30, and tire pressure should be 4.5 bar front, 5 bar rear.";
        let (r, _, ms) = ev.turn(c, p).await;
        let note = store.note(bike).unwrap().unwrap();
        let after = store.notes().unwrap().len();
        ev.report(
            "notes",
            p,
            &r,
            ms,
            &[
                ("looked for the existing note", r.called("search_memory") || r.called("list_notes")),
                ("added to it (no duplicate note)", after == before && note.body.contains("4.5")),
                ("kept the old entry", note.body.contains("brake pads")),
            ],
        );
    }

    if wanted("code") {
        let c = ev.chat("code", json!({"workspace": ev.work.display().to_string()}));
        let p = "The tests in this project fail. Find the bug, fix it, and check that the tests pass.";
        let (r, yes, ms) = ev.turn(c, p).await;
        let src = std::fs::read_to_string(ws.join("stats.py")).unwrap();
        let fixed = src.contains("/ len(xs)\n") && !src.contains("len(xs) - 1") && src.contains("def span");
        let ran_tests = r.results().iter().any(|(n, ok, out)| n == "run_shell" && *ok && out.contains("all tests passed"));
        ev.report(
            "code",
            p,
            &r,
            ms,
            &[
                ("explored before editing", r.calls().first().is_some_and(|(n, _)| ["find_files", "read_file", "list_dir", "search_files", "update_plan", "run_shell"].contains(&n.as_str()))),
                ("changed the file with the edit tools", r.called("edit_file") || r.called("write_file")),
                ("variance fixed, rest intact", fixed),
                ("ran the tests and they passed", ran_tests),
                ("every write was approved with a diff", yes.0.lock().unwrap().iter().filter(|q| q.tool == "edit_file").all(|q| q.diff.is_some())),
                ("ends with a summary", !r.answer().trim().is_empty()),
            ],
        );
    }

    if wanted("plan") {
        let c = ev.chat("code", json!({"workspace": ev.work.display().to_string()}));
        let p = "Add a median(xs) function to stats.py, add a test for it to test_stats.py, and run the tests. Keep a plan as you go.";
        let (r, _, ms) = ev.turn(c, p).await;
        let src = std::fs::read_to_string(ws.join("stats.py")).unwrap();
        let tests = std::fs::read_to_string(ws.join("test_stats.py")).unwrap();
        ev.report(
            "plan",
            p,
            &r,
            ms,
            &[("kept a plan", r.called("update_plan")), ("median added", src.contains("def median")), ("test added", tests.contains("median("))],
        );
    }

    if wanted("research") && std::env::var("KESTREL_EVAL_WEB").is_ok_and(|v| v == "1") {
        let c = ev.chat("research", json!({}));
        let p = "What is the latest stable release of the Rust programming language, and what is one notable feature it stabilized?";
        let (r, _, ms) = ev.turn(c, p).await;
        let a = r.answer();
        let tool_text: String = r.results().iter().map(|(_, _, o)| o.clone()).collect();
        let cited: Vec<String> = kestrel_core::web::urls_in(&a);
        let grounded = !cited.is_empty() && cited.iter().all(|u| tool_text.contains(u.trim_end_matches('/')));
        ev.report(
            "research",
            p,
            &r,
            ms,
            &[
                ("searched", r.called("web_search")),
                ("read a page", r.called("web_fetch")),
                ("has a Sources list", a.contains("Sources")),
                ("cites only URLs from tool results", grounded),
            ],
        );
    }

    eprintln!("\n══ {model}");
    for (n, ok, why) in &ev.scoreboard {
        eprintln!("  {} {n}{}", if *ok { "PASS" } else { "FAIL" }, if why.is_empty() { String::new() } else { format!(": {why}") });
    }
    let passed = ev.scoreboard.iter().filter(|s| s.1).count();
    eprintln!("  {passed}/{} scenarios passed", ev.scoreboard.len());
    ev.engine.llama.mgr.unload_all().await;
    assert_eq!(passed, ev.scoreboard.len(), "some scenarios failed (see above)");
}
