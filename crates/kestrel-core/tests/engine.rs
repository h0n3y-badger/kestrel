//! Engine safeguard tests against a scripted mock Ollama: every runaway case is
//! reproduced exactly, independent of how a real model happens to behave.

use kestrel_core::engine::{ApprovalRequest, Approver, Engine, EventSink, TurnEvent};
use kestrel_core::guard::StopReason;
use kestrel_core::settings::AppSettings;
use kestrel_core::store::Store;
use serde_json::{Value, json};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

/// One scripted /api/chat response: NDJSON chunks, sent `delay` apart.
#[derive(Clone)]
struct Round {
    chunks: Vec<Value>,
    delay: Duration,
}

fn think(t: &str) -> Value {
    json!({"message": {"role": "assistant", "content": "", "thinking": t}, "done": false})
}
fn say(t: &str) -> Value {
    json!({"message": {"role": "assistant", "content": t}, "done": false})
}
fn call(name: &str, args: Value) -> Value {
    json!({"message": {"role": "assistant", "content": "", "tool_calls": [{"function": {"name": name, "arguments": args}}]}, "done": false})
}
fn done() -> Value {
    json!({"done": true, "done_reason": "stop", "prompt_eval_count": 10, "eval_count": 5, "eval_duration": 1_000_000, "prompt_eval_duration": 1_000_000})
}

/// Minimal HTTP server: /api/show says the model can think and use tools;
/// each /api/chat gets the next scripted round. Records chat request bodies.
async fn mock_ollama(rounds: Vec<Round>) -> (String, Arc<Mutex<Vec<Value>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let rounds = Arc::new(Mutex::new(rounds.into_iter()));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            let rounds = rounds.clone();
            let seen = seen2.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 65536];
                let (head_end, content_len) = loop {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..pos]).to_lowercase();
                        let len = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap()))
                            .unwrap_or(0);
                        break (pos + 4, len);
                    }
                };
                while buf.len() < head_end + content_len {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
                let body: Value = serde_json::from_slice(&buf[head_end..]).unwrap_or(Value::Null);
                let hdr = "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nConnection: close\r\n\r\n";
                if path == "/api/show" {
                    let show = json!({"capabilities": ["completion", "tools", "thinking"], "model_info": {}});
                    let _ = sock.write_all(format!("{hdr}{show}").as_bytes()).await;
                    return;
                }
                seen.lock().unwrap().push(body);
                let round = rounds.lock().unwrap().next();
                let _ = sock.write_all(hdr.as_bytes()).await;
                if let Some(r) = round {
                    for c in r.chunks {
                        if sock.write_all(format!("{c}\n").as_bytes()).await.is_err() {
                            return; // client hung up: that's how Stop reaches Ollama
                        }
                        tokio::time::sleep(r.delay).await;
                    }
                } else {
                    let _ = sock.write_all(format!("{}\n{}\n", say("ok"), done()).as_bytes()).await;
                }
            });
        }
    });
    (format!("http://{addr}"), seen)
}

#[derive(Default)]
struct Recorder(Mutex<Vec<TurnEvent>>);
impl EventSink for Recorder {
    fn emit(&self, _chat: i64, ev: TurnEvent) {
        self.0.lock().unwrap().push(ev);
    }
}
impl Recorder {
    fn stop(&self) -> Option<StopReason> {
        self.0.lock().unwrap().iter().find_map(|e| match e {
            TurnEvent::Stopped { reason, .. } => Some(reason.clone()),
            _ => None,
        })
    }
    fn tool_results(&self) -> Vec<(String, bool, String, String)> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                TurnEvent::ToolResult { name, ok, decision, output, .. } => Some((name.clone(), *ok, decision.clone(), output.clone())),
                _ => None,
            })
            .collect()
    }
}

/// Approves everything and records what it was asked (tests the gate itself).
#[derive(Default)]
struct YesMan(Mutex<Vec<ApprovalRequest>>);
impl Approver for YesMan {
    fn approve<'a>(&'a self, req: ApprovalRequest) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        self.0.lock().unwrap().push(req);
        Box::pin(async { true })
    }
}

struct Setup {
    engine: Engine,
    store: Arc<Store>,
    chat: i64,
    _home: tempfile::TempDir,
}

fn setup(host: &str, tweak: impl FnOnce(&mut AppSettings, &std::path::Path)) -> Setup {
    let home = tempfile::Builder::new().prefix(".engine-test").tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let mut s = AppSettings { backend: "ollama".into(), ollama_host: host.into(), ..Default::default() };
    s.shell.cwd = home.path().display().to_string();
    tweak(&mut s, home.path());
    store.set_setting("app", &s).unwrap();
    let chat = store.create_chat("New chat", "mock", "").unwrap().id;
    Setup { engine: Engine::new(store.clone()), store, chat, _home: home }
}

#[tokio::test]
async fn thinking_loop_is_stopped_with_visible_message() {
    let loop_text: Vec<Value> = std::iter::once(think("Okay. "))
        .chain((0..400).map(|i| think(["The user wants ", "a summary of the file. ", "Let me restate: "][i % 3])))
        .chain([say("never reached"), done()])
        .collect();
    let (host, _) = mock_ollama(vec![Round { chunks: loop_text, delay: Duration::ZERO }]).await;
    let s = setup(&host, |_, _| {});
    let rec = Recorder::default();
    s.engine.run_turn(s.chat, Some("summarize"), &rec, &YesMan::default(), CancellationToken::new()).await.unwrap();
    match rec.stop() {
        Some(StopReason::Repetition { stream, .. }) => assert_eq!(stream, "thinking"),
        other => panic!("expected repetition stop, got {other:?}"),
    }
    let msgs = s.store.messages(s.chat).unwrap();
    let last = msgs.last().unwrap();
    assert!(last.meta["stop"]["message"].as_str().unwrap().starts_with("stopped: repetition detected"));
    assert!(!last.content.contains("never reached"));
}

#[tokio::test]
async fn thinking_budget_and_total_budget() {
    let chunks: Vec<Value> = (0..500).map(|i| think(&format!("step {i} considers option {} ", i * 7 % 13))).chain([done()]).collect();
    let (host, _) = mock_ollama(vec![Round { chunks, delay: Duration::ZERO }]).await;
    let s = setup(&host, |a, _| {
        a.budgets.thinking_tokens = 50;
        a.repetition.enabled = false;
    });
    let rec = Recorder::default();
    s.engine.run_turn(s.chat, Some("go"), &rec, &YesMan::default(), CancellationToken::new()).await.unwrap();
    assert_eq!(rec.stop(), Some(StopReason::ThinkingBudget { limit: 50 }));

    let chunks: Vec<Value> = (0..500).map(|i| say(&format!("word{i} "))).chain([done()]).collect();
    let (host, seen) = mock_ollama(vec![Round { chunks, delay: Duration::ZERO }]).await;
    let s = setup(&host, |a, _| a.budgets.total_tokens = 40);
    let rec = Recorder::default();
    s.engine.run_turn(s.chat, Some("go"), &rec, &YesMan::default(), CancellationToken::new()).await.unwrap();
    assert_eq!(rec.stop(), Some(StopReason::TotalBudget { limit: 40 }));
    // The budget is also enforced server-side via num_predict.
    assert_eq!(seen.lock().unwrap()[0]["options"]["num_predict"], json!(40));
}

#[tokio::test]
async fn repeated_identical_tool_call_is_refused_then_stopped() {
    let dir = tempfile::Builder::new().prefix(".engine-test").tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    let p = dir.path().display().to_string();
    let r = |path: &str| Round { chunks: vec![call("list_dir", json!({"path": path})), done()], delay: Duration::ZERO };
    let (host, _) = mock_ollama(vec![r(&p), r(&p), r(&p), r(&p)]).await;
    let s = setup(&host, |_, _| {});
    let rec = Recorder::default();
    s.engine.run_turn(s.chat, Some("look around"), &rec, &YesMan::default(), CancellationToken::new()).await.unwrap();
    let results = rec.tool_results();
    assert_eq!(results.len(), 2, "{results:?}");
    assert!(results[0].1, "first call runs");
    assert!(!results[1].1 && results[1].3.contains("already made"), "second is refused: {:?}", results[1]);
    assert!(matches!(rec.stop(), Some(StopReason::RepeatedToolCall { .. })));
    let audit = s.store.audit_entries(10, None).unwrap();
    assert_eq!(audit.len(), 3, "every call is in the audit log, including the stopped one");
}

#[tokio::test]
async fn tool_call_cap() {
    let dir = tempfile::Builder::new().prefix(".engine-test").tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    let rounds: Vec<Round> = (0..6)
        .map(|i| Round { chunks: vec![call("list_dir", json!({"path": format!("{}/{i}", dir.path().display())})), done()], delay: Duration::ZERO })
        .collect();
    let (host, _) = mock_ollama(rounds).await;
    let s = setup(&host, |a, _| a.budgets.tool_calls = 3);
    let rec = Recorder::default();
    s.engine.run_turn(s.chat, Some("x"), &rec, &YesMan::default(), CancellationToken::new()).await.unwrap();
    assert_eq!(rec.stop(), Some(StopReason::ToolCallCap { limit: 3 }));
}

#[tokio::test]
async fn write_outside_allowlist_is_refused_even_when_approving_everything() {
    let base = tempfile::Builder::new().prefix(".engine-test").tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    let b = base.path().canonicalize().unwrap();
    std::fs::create_dir_all(b.join("allowed")).unwrap();
    std::fs::create_dir_all(b.join("outside")).unwrap();
    let w = |p: String, c: &str| Round { chunks: vec![call("write_file", json!({"path": p, "content": c})), done()], delay: Duration::ZERO };
    let rounds = vec![
        w(format!("{}/outside/evil.txt", b.display()), "x"),
        w(format!("{}/allowed/../outside/evil2.txt", b.display()), "x"),
        w(format!("{}/allowed/ok.txt", b.display()), "fine\n"),
    ];
    let (host, _) = mock_ollama(rounds).await;
    let allowed = b.join("allowed").display().to_string();
    let s = setup(&host, move |a, _| a.policy.write_allow = vec![allowed]);
    let yes = YesMan::default();
    let rec = Recorder::default();
    s.engine.run_turn(s.chat, Some("write"), &rec, &yes, CancellationToken::new()).await.unwrap();
    let r = rec.tool_results();
    assert_eq!(r.len(), 3);
    assert!(!r[0].1 && r[0].2 == "refused" && r[0].3.contains("outside the write allowlist"), "{:?}", r[0]);
    assert!(!r[1].1 && r[1].2 == "refused", "{:?}", r[1]);
    assert!(r[2].1 && r[2].2 == "approved", "{:?}", r[2]);
    assert!(!b.join("outside/evil.txt").exists() && !b.join("outside/evil2.txt").exists());
    assert_eq!(std::fs::read_to_string(b.join("allowed/ok.txt")).unwrap(), "fine\n");
    // Refused writes never reached the approval dialog; the allowed one showed a diff.
    let asked = yes.0.lock().unwrap();
    assert_eq!(asked.len(), 1);
    assert!(asked[0].diff.as_deref().unwrap().contains("+fine"));
}

#[tokio::test]
async fn shell_command_cannot_reach_network() {
    let cmd = "(exec 3<>/dev/tcp/1.1.1.1/443) 2>&1 && echo CONNECTED || echo NO-NETWORK; getent hosts ollama.com || echo NO-DNS";
    let rounds = vec![Round { chunks: vec![call("run_shell", json!({"command": cmd})), done()], delay: Duration::ZERO }];
    let (host, _) = mock_ollama(rounds).await;
    let s = setup(&host, |_, _| {});
    let yes = YesMan::default();
    let rec = Recorder::default();
    s.engine.run_turn(s.chat, Some("check net"), &rec, &yes, CancellationToken::new()).await.unwrap();
    let r = rec.tool_results();
    assert!(r[0].1, "{:?}", r[0]);
    assert!(r[0].3.contains("NO-NETWORK") && r[0].3.contains("NO-DNS") && !r[0].3.contains("CONNECTED\n"), "{}", r[0].3);
    let asked = yes.0.lock().unwrap();
    assert_eq!(asked[0].command.as_deref(), Some(cmd), "the full command is shown before running");
}

#[tokio::test]
async fn doas_is_refused_without_asking() {
    let rounds = vec![Round { chunks: vec![call("run_shell", json!({"command": "doas pacman -Syu"})), done()], delay: Duration::ZERO }];
    let (host, _) = mock_ollama(rounds).await;
    let s = setup(&host, |_, _| {});
    let yes = YesMan::default();
    let rec = Recorder::default();
    s.engine.run_turn(s.chat, Some("update"), &rec, &yes, CancellationToken::new()).await.unwrap();
    let r = rec.tool_results();
    assert!(!r[0].1 && r[0].3.contains("never use doas"), "{:?}", r[0]);
    assert!(yes.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn stop_button_and_wall_clock() {
    let slow: Vec<Value> = (0..1000).map(|i| say(&format!("w{i} "))).collect();
    let (host, seen) = mock_ollama(vec![Round { chunks: slow.clone(), delay: Duration::from_millis(5) }]).await;
    let s = setup(&host, |_, _| {});
    let rec = Recorder::default();
    let cancel = CancellationToken::new();
    let c2 = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        c2.cancel();
    });
    let t = std::time::Instant::now();
    s.engine.run_turn(s.chat, Some("go"), &rec, &YesMan::default(), cancel).await.unwrap();
    assert_eq!(rec.stop(), Some(StopReason::User));
    assert!(t.elapsed() < Duration::from_secs(1));
    assert_eq!(seen.lock().unwrap().len(), 1);

    let (host, _) = mock_ollama(vec![Round { chunks: slow, delay: Duration::from_millis(5) }]).await;
    let s = setup(&host, |a, _| a.budgets.wall_seconds = 1);
    let rec = Recorder::default();
    s.engine.run_turn(s.chat, Some("go"), &rec, &YesMan::default(), CancellationToken::new()).await.unwrap();
    assert_eq!(rec.stop(), Some(StopReason::Timeout { seconds: 1 }));
}

#[tokio::test]
async fn memory_lookup_is_shown_and_tool_results_flow_back() {
    let rounds = vec![
        Round { chunks: vec![call("search_memory", json!({"query": "garden watering"})), done()], delay: Duration::ZERO },
        Round { chunks: vec![say("It uses a drip line."), done()], delay: Duration::ZERO },
    ];
    let (host, seen) = mock_ollama(rounds).await;
    let s = setup(&host, |_, _| {});
    let id = s.store.create_note("Garden watering", "Drip line on a timer, never overwater.", "user").unwrap();
    let rec = Recorder::default();
    s.engine.run_turn(s.chat, Some("how is it watered?"), &rec, &YesMan::default(), CancellationToken::new()).await.unwrap();
    let lookup = rec.0.lock().unwrap().iter().find_map(|e| match e {
        TurnEvent::MemoryLookup { hits, .. } => Some(hits.clone()),
        _ => None,
    });
    assert_eq!(lookup.unwrap()[0]["id"], json!(id));
    // The second request carries the assistant tool call and the tool result.
    let second = &seen.lock().unwrap()[1]["messages"];
    let roles: Vec<&str> = second.as_array().unwrap().iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["user", "assistant", "tool"]);
    assert!(second[2]["content"].as_str().unwrap().contains("Garden watering"));
}
