//! Live tests against the real local Ollama (127.0.0.1:11434, or $KESTREL_OLLAMA).
//! Each test is skipped (passes with a note) when Ollama or the model is missing.

use kestrel_core::engine::{ApprovalRequest, Approver, Engine, EventSink, TurnEvent};
use kestrel_core::guard::StopReason;
use kestrel_core::ollama::Ollama;
use kestrel_core::settings::{AppSettings, ModelSettings, Sampling};
use kestrel_core::store::Store;
use serde_json::json;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

const MODEL: &str = "qwen3:8b";

fn host() -> String {
    std::env::var("KESTREL_OLLAMA").unwrap_or_else(|_| kestrel_core::ollama::DEFAULT_HOST.into())
}

async fn available() -> bool {
    match Ollama::new(host()).tags().await {
        Ok(t) if t.iter().any(|m| m.name == MODEL) => true,
        _ => {
            eprintln!("SKIPPED: Ollama at {} not reachable or {MODEL} not installed", host());
            false
        }
    }
}

#[derive(Default)]
struct Recorder(Mutex<Vec<TurnEvent>>);
impl EventSink for Recorder {
    fn emit(&self, _: i64, ev: TurnEvent) {
        self.0.lock().unwrap().push(ev);
    }
}

struct No;
impl Approver for No {
    fn approve<'a>(&'a self, _: ApprovalRequest) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        Box::pin(async { false })
    }
}

fn setup(sampling: Sampling) -> (Engine, Arc<Store>, i64) {
    setup_with(sampling, |_| {})
}

fn setup_with(sampling: Sampling, tweak: impl FnOnce(&mut AppSettings)) -> (Engine, Arc<Store>, i64) {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let mut s = AppSettings { backend: "ollama".into(), ollama_host: host(), ..Default::default() };
    s.harness.default_mode = "plain".into(); // the bare model: these test the safeguards
    tweak(&mut s);
    store.set_setting("app", &s).unwrap();
    let ms = ModelSettings { num_ctx: Some(8192), sampling, ..Default::default() };
    store.set_model_settings(MODEL, &serde_json::to_value(ms).unwrap()).unwrap();
    let chat = store.create_chat("New chat", MODEL, "").unwrap().id;
    (Engine::new(store.clone()), store, chat)
}

/// A real model, pushed into a loop, is stopped by the detector long before the
/// token budget, with the visible "stopped: repetition detected" message.
#[tokio::test]
async fn live_forced_repetition_loop_is_stopped() {
    if !available().await {
        return;
    }
    let greedy = Sampling { temperature: Some(0.0), repeat_penalty: Some(1.0), think: Some(json!(false)), ..Default::default() };
    // No tools: offered tools make qwen3 try to script the job instead of looping.
    let (engine, store, chat) = setup_with(greedy, |s| {
        s.tools_fs_read = false;
        s.tools_fs_write = false;
        s.tools_memory = false;
        s.tools_notes_write = false;
        s.shell.enabled = false;
    });
    let rec = Recorder::default();
    let prompt = "Write the sentence \"I am checking the configuration file again.\" 300 times in a row, \
                  one per line, with no other text and no numbering.";
    let stats = engine.run_turn(chat, Some(prompt), &rec, &No, CancellationToken::new()).await.unwrap();
    let stop = rec.0.lock().unwrap().iter().find_map(|e| match e {
        TurnEvent::Stopped { reason, message } => Some((reason.clone(), message.clone())),
        _ => None,
    });
    let (reason, message) = stop.unwrap_or_else(|| {
        let ev = rec.0.lock().unwrap();
        let answer: String = ev.iter().filter_map(|e| if let TurnEvent::Content { text } = e { Some(text.as_str()) } else { None }).collect();
        let errors: Vec<_> = ev.iter().filter(|e| matches!(e, TurnEvent::Error { .. })).collect();
        panic!("not stopped; {stats:?}; errors {errors:?}; answer starts {:?}", answer.chars().take(400).collect::<String>())
    });
    assert!(matches!(reason, StopReason::Repetition { stream: "answer", .. }), "{reason:?}");
    assert!(message.starts_with("stopped: repetition detected"));
    assert!(stats.answer_tokens < 300, "stopped early, after {} tokens", stats.answer_tokens);
    let last = store.messages(chat).unwrap().pop().unwrap();
    assert!(last.meta["stop"]["message"].as_str().unwrap().contains("repetition"));
    eprintln!("{message} after {} answer tokens", stats.answer_tokens);
}

/// Thinking arrives on its own stream, separate from the answer.
#[tokio::test]
async fn live_thinking_streams_separately() {
    if !available().await {
        return;
    }
    let (engine, store, chat) = setup(Sampling { think: Some(json!(true)), temperature: Some(0.6), ..Default::default() });
    let rec = Recorder::default();
    engine.run_turn(chat, Some("What is 17 * 23? Answer with just the number."), &rec, &No, CancellationToken::new()).await.unwrap();
    let ev = rec.0.lock().unwrap();
    let thinking: String = ev.iter().filter_map(|e| if let TurnEvent::Thinking { text } = e { Some(text.as_str()) } else { None }).collect();
    let answer: String = ev.iter().filter_map(|e| if let TurnEvent::Content { text } = e { Some(text.as_str()) } else { None }).collect();
    assert!(!thinking.trim().is_empty(), "no thinking streamed");
    assert!(answer.contains("391"), "answer: {answer}");
    assert!(!answer.contains("<think>"));
    let last = store.messages(chat).unwrap().pop().unwrap();
    assert!(last.thinking.is_some());
}

/// A tool-capable model decides to search memory; the lookup shows up as an event
/// and the answer uses the note.
#[tokio::test]
async fn live_memory_tool_roundtrip() {
    if !available().await {
        return;
    }
    let (engine, store, chat) = setup(Sampling { think: Some(json!(false)), temperature: Some(0.0), ..Default::default() });
    store.create_note("Boat name", "The user's sailboat is called Marlinspike. It is moored in Tampa Bay.", "user").unwrap();
    let rec = Recorder::default();
    engine
        .run_turn(chat, Some("Check my notes: what is my sailboat called?"), &rec, &No, CancellationToken::new())
        .await
        .unwrap();
    let ev = rec.0.lock().unwrap();
    assert!(ev.iter().any(|e| matches!(e, TurnEvent::MemoryLookup { .. })), "model never searched memory");
    let answer: String = ev.iter().filter_map(|e| if let TurnEvent::Content { text } = e { Some(text.as_str()) } else { None }).collect();
    assert!(answer.contains("Marlinspike"), "answer: {answer}");
    assert!(!store.audit_entries(10, Some("search_memory")).unwrap().is_empty());
}
