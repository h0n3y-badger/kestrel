//! Live tests of the llama.cpp backend: a real `llama-server` running a real
//! model from the Ollama store (used in place). Skipped (pass with a note) when
//! no llama-server or no model is found. Tests run one at a time, since each
//! loads the model onto the GPU.

use kestrel_core::backend;
use kestrel_core::engine::{ApprovalRequest, Approver, Engine, EventSink, TurnEvent};
use kestrel_core::guard::StopReason;
use kestrel_core::settings::{AppSettings, ModelSettings, Sampling};
use kestrel_core::store::Store;
use serde_json::json;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

const MODEL: &str = "ollama/qwen3:8b";
static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn settings() -> AppSettings {
    let mut s = AppSettings { backend: "llamacpp".into(), llama_server: std::env::var("KESTREL_LLAMA_SERVER").unwrap_or_default(), ..Default::default() };
    s.harness.default_mode = "plain".into(); // the bare model: these test the backend and safeguards
    s
}

fn available() -> bool {
    let s = settings();
    if kestrel_core::llamacpp::find_server(&s.llama_server).is_none() {
        eprintln!("SKIPPED: no llama-server found");
        return false;
    }
    if backend::find_model(&s, MODEL).is_err() {
        eprintln!("SKIPPED: {MODEL} not in the Ollama store");
        return false;
    }
    true
}

#[derive(Default)]
struct Recorder(Mutex<Vec<TurnEvent>>);
impl EventSink for Recorder {
    fn emit(&self, _: i64, ev: TurnEvent) {
        self.0.lock().unwrap().push(ev);
    }
}
impl Recorder {
    fn text(&self, thinking: bool) -> String {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                TurnEvent::Thinking { text } if thinking => Some(text.clone()),
                TurnEvent::Content { text } if !thinking => Some(text.clone()),
                _ => None,
            })
            .collect()
    }
}

struct No;
impl Approver for No {
    fn approve<'a>(&'a self, _: ApprovalRequest) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        Box::pin(async { false })
    }
}

fn setup(sampling: Sampling, tweak: impl FnOnce(&mut AppSettings)) -> (Engine, Arc<Store>, i64) {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let mut s = settings();
    tweak(&mut s);
    store.set_setting("app", &s).unwrap();
    let ms = ModelSettings { num_ctx: Some(8192), sampling, ..Default::default() };
    store.set_model_settings(MODEL, &serde_json::to_value(ms).unwrap()).unwrap();
    let chat = store.create_chat("New chat", MODEL, "").unwrap().id;
    (Engine::new(store.clone()), store, chat)
}

fn no_tools(s: &mut AppSettings) {
    s.tools_fs_read = false;
    s.tools_fs_write = false;
    s.tools_memory = false;
    s.tools_notes_write = false;
    s.shell.enabled = false;
}

/// Memory plans for every local model: GGUF headers parse, and a 16 GB card
/// gets sensible placements (qwen3:8b all-GPU, a bigger MoE split by experts).
#[tokio::test]
async fn memory_plans_for_local_models() {
    let s = settings();
    let models = backend::local_models(&s);
    if models.is_empty() {
        eprintln!("SKIPPED: no local models");
        return;
    }
    let gib = 1u64 << 30;
    for (vram, label) in [(15 * gib, "15 GiB free"), (6 * gib, "6 GiB free")] {
        for m in &models {
            let g = kestrel_core::gguf::read(&m.path).unwrap_or_else(|e| panic!("{}: {e:#}", m.id));
            let geo = kestrel_core::vram::Geometry::from_gguf(&g).unwrap();
            let ms = ModelSettings::default();
            let plan = backend::memory_plan(backend::PlanInputs {
                settings: &s,
                model_settings: &ms,
                model: m,
                geometry: &geo,
                vram_free: vram,
                gpu_total: 16 * gib,
                gpu_name: "test".into(),
                ram_free: 32 * gib,
                use_fit_tool: false,
            })
            .await
            .unwrap();
            eprintln!(
                "[{label}] {} ({} {}, {} params, caps {:?}): {} | ctx {} ngl {}/{} experts-on-cpu {} | VRAM {:.2} GB RAM {:.2} GB",
                m.id,
                g.arch(),
                g.main_type(),
                g.n_params(),
                g.capabilities(),
                plan.verdict,
                plan.ctx,
                plan.gpu_layers,
                plan.layers_total,
                plan.expert_layers_on_cpu,
                plan.vram_bytes as f64 / 1e9,
                plan.ram_bytes as f64 / 1e9
            );
            assert!(plan.vram_bytes <= vram + (256 << 20), "{}: plan exceeds VRAM", m.id);
            if m.id == MODEL && vram == 15 * gib {
                assert_eq!(plan.verdict, "gpu");
                assert_eq!(plan.ctx, 40960);
            }
        }
    }
}

/// The server reports its placement: context and offloaded layers are parsed
/// from its log.
#[tokio::test]
async fn llama_server_reports_placement() {
    let _g = ONE_AT_A_TIME.lock().await;
    if !available() {
        return;
    }
    let (engine, _store, _chat) = setup(Sampling::default(), no_tools);
    engine.preload(MODEL).await.unwrap();
    let info = engine.llama.mgr.list().into_iter().find(|i| i.id == MODEL).unwrap();
    let server = engine.llama.mgr.get(MODEL).unwrap();
    for l in server.log_tail(400).iter().filter(|l| l.contains("offloaded") || l.contains("projected")) {
        eprintln!("LOG {l}");
    }
    eprintln!("{info:?}");
    let before = server.log.lock().unwrap().len();
    let rec = Recorder::default();
    engine.run_turn(_chat, Some("Count from 1 to 40, comma separated."), &rec, &No, CancellationToken::new()).await.unwrap();
    let after = server.log.lock().unwrap().len();
    eprintln!("log lines during a ~120-token reply: {}", after - before);
    assert!(after - before < 60, "the server logs per token at this verbosity");
    assert_eq!(info.ctx, 8192);
    assert!(info.offloaded.is_some_and(|(a, b)| a == b && b > 30), "{:?}", info.offloaded);
    engine.llama.mgr.unload_all().await;
}

/// llama-fit-params (when installed next to the server) predicts what a real
/// load then uses: compare the dry run's VRAM with NVML's per-process number.
#[tokio::test]
async fn fit_dry_run_matches_real_load() {
    let _g = ONE_AT_A_TIME.lock().await;
    if !available() {
        return;
    }
    let s = settings();
    let sel = backend::selection(&s).await.unwrap();
    let bin = sel.runtime.server.clone();
    let Some(tool) = kestrel_core::llamacpp::find_fit_tool(&bin) else {
        eprintln!("SKIPPED: no llama-fit-params next to {}", bin.display());
        return;
    };
    eprintln!("server {} ({})", bin.display(), kestrel_core::llamacpp::server_version(&bin).await.unwrap_or_default());
    let mon = kestrel_core::sysmon::SysMon::new();
    for (id, ctx) in [(MODEL, None), (MODEL, Some(16384)), ("ollama/gpt-oss:20b", None)] {
        let Ok(m) = backend::find_model(&s, id) else { continue };
        let ms = ModelSettings { num_ctx: ctx, ..Default::default() };
        let spec = backend::with_selection(backend::load_spec(&s, &ms, &m), &sel);
        let plan = kestrel_core::llamacpp::fit_plan(&tool, &spec).await.unwrap();
        let mgr = kestrel_core::llamacpp::Manager::new();
        let server = mgr.ensure(&bin, id, &spec, 1).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let (gpu, rss) = mon.process_usage(server.pid.unwrap());
        let predicted: u64 = plan.gpus.iter().map(|d| d.total()).sum();
        let gpu = gpu.unwrap_or(0);
        let err = (gpu as f64 - predicted as f64) / predicted as f64 * 100.0;
        eprintln!(
            "{id} ctx {:?}: dry run {} ms → ctx {} ngl {} overrides {} | predicted GPU {:.2} GB, host {:.2} GB | measured GPU {:.2} GB ({err:+.1}%), RSS {:.2} GB | offloaded {:?}",
            ctx,
            plan.elapsed_ms,
            plan.ctx,
            plan.n_gpu_layers,
            plan.overrides.len(),
            predicted as f64 / 1e9,
            plan.host.total() as f64 / 1e9,
            gpu as f64 / 1e9,
            rss as f64 / 1e9,
            *server.offloaded.lock().unwrap()
        );
        let real_ctx = *server.ctx.lock().unwrap();
        if real_ctx != plan.ctx {
            for l in server.log_tail(0).iter().filter(|l| l.contains("fit") || l.contains("projected") || l.contains("context size")) {
                eprintln!("  SERVER {l}");
            }
        }
        // The dry run is exact or conservative: the real load never gets less context.
        assert!(real_ctx >= plan.ctx, "real load got less context ({real_ctx}) than previewed ({})", plan.ctx);
        // NVML includes the CUDA context (~0.3-0.5 GB) that llama.cpp doesn't count.
        // Within 5% of what NVML measures (which also counts the CUDA context).
        assert!((gpu as f64 - predicted as f64).abs() < predicted as f64 * 0.05, "prediction off: {predicted} vs {gpu}");
        let pid = server.pid.unwrap();
        drop(server);
        mgr.unload_all().await;
        // The driver frees a dead process's memory a moment after it exits.
        for _ in 0..50 {
            if mon.process_usage(pid).0.is_none() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }
}

/// n-gram speculative decoding drafts from the prompt when the answer copies it
/// (a code edit), and its acceptance shows up in the stats.
#[tokio::test]
async fn llama_ngram_speculation_on_code_edit() {
    let _g = ONE_AT_A_TIME.lock().await;
    if !available() {
        return;
    }
    let code: String = (0..40).map(|i| format!("def handler_{i}(request):\n    value = request.get('field_{i}')\n    return process(value, {i})\n\n")).collect();
    let prompt = if std::env::var("KESTREL_SPEC_TASK").as_deref() == Ok("rename") {
        format!("Rename the function `process` to `handle_value` everywhere in this code. Output the complete code only.\n\n```python\n{code}```")
    } else {
        format!("Add the line `# reviewed` at the very top of this code and change nothing else. Output the complete code only.\n\n```python\n{code}```")
    };
    let mut speeds = Vec::new();
    for spec in [false, true] {
        let (engine, store, chat) = setup(Sampling { think: Some(json!(false)), temperature: Some(0.0), ..Default::default() }, no_tools);
        let ms = ModelSettings { num_ctx: Some(8192), spec_ngram: Some(spec), extra_args: std::env::var("KESTREL_SPEC_ARGS").ok().filter(|_| spec), sampling: Sampling { think: Some(json!(false)), temperature: Some(0.0), ..Default::default() }, ..Default::default() };
        store.set_model_settings(MODEL, &serde_json::to_value(ms).unwrap()).unwrap();
        let stats = engine.run_turn(chat, Some(&prompt), &Recorder::default(), &No, CancellationToken::new()).await.unwrap();
        eprintln!("spec_ngram={spec}: {:.0} tok/s, {} tokens, drafts {} accepted {}", stats.eval_tokens_per_s, stats.answer_tokens, stats.draft_tokens, stats.draft_accepted);
        speeds.push(stats.eval_tokens_per_s);
        if spec {
            if std::env::var("KESTREL_SPEC_TASK").is_err() {
                assert!(stats.draft_tokens > 0 && stats.draft_accepted > 0, "{stats:?}");
            }
        }
        engine.llama.mgr.unload_all().await;
    }
    eprintln!("speed-up {:.2}x", speeds[1] / speeds[0]);
}

/// The same forced loop as the Ollama live test, now through llama-server.
#[tokio::test]
async fn llama_forced_repetition_loop_is_stopped() {
    let _g = ONE_AT_A_TIME.lock().await;
    if !available() {
        return;
    }
    let greedy = Sampling { temperature: Some(0.0), repeat_penalty: Some(1.0), think: Some(json!(false)), ..Default::default() };
    let (engine, store, chat) = setup(greedy, no_tools);
    let rec = Recorder::default();
    let prompt = "Write the sentence \"I am checking the configuration file again.\" 300 times in a row, \
                  one per line, with no other text and no numbering.";
    let stats = engine.run_turn(chat, Some(prompt), &rec, &No, CancellationToken::new()).await.unwrap();
    let stop = rec.0.lock().unwrap().iter().find_map(|e| match e {
        TurnEvent::Stopped { reason, message } => Some((reason.clone(), message.clone())),
        _ => None,
    });
    let (reason, message) = stop.unwrap_or_else(|| panic!("not stopped; {stats:?}; answer starts {:?}", rec.text(false).chars().take(300).collect::<String>()));
    assert!(matches!(reason, StopReason::Repetition { stream: "answer", .. }), "{reason:?}");
    assert!(message.starts_with("stopped: repetition detected"));
    assert!(stats.answer_tokens < 300);
    assert_eq!(stats.backend, "llama.cpp");
    let last = store.messages(chat).unwrap().pop().unwrap();
    assert!(last.meta["stop"]["message"].as_str().unwrap().contains("repetition"));
    eprintln!("{message} after {} answer tokens; {stats:?}", stats.answer_tokens);
    engine.llama.mgr.unload_all().await;
}

/// Thinking streams on its own channel; a second message reuses the prompt cache.
#[tokio::test]
async fn llama_thinking_and_prompt_cache() {
    let _g = ONE_AT_A_TIME.lock().await;
    if !available() {
        return;
    }
    let (engine, store, chat) = setup(Sampling { think: Some(json!(true)), temperature: Some(0.6), ..Default::default() }, no_tools);
    let rec = Recorder::default();
    let s1 = engine.run_turn(chat, Some("What is 17 * 23? Answer with just the number."), &rec, &No, CancellationToken::new()).await.unwrap();
    assert!(!rec.text(true).trim().is_empty(), "no thinking streamed");
    let answer = rec.text(false);
    assert!(answer.contains("391"), "answer: {answer}");
    assert!(!answer.contains("<think>"));
    assert!(store.messages(chat).unwrap().pop().unwrap().thinking.is_some());
    let rec2 = Recorder::default();
    let s2 = engine.run_turn(chat, Some("And 18 * 23?"), &rec2, &No, CancellationToken::new()).await.unwrap();
    eprintln!("turn 1: {s1:?}\nturn 2: {s2:?}");
    assert!(s2.cached_prompt_tokens > 0, "prompt cache not reused: {s2:?}");
    assert!(s2.eval_tokens_per_s > 5.0);
    engine.llama.mgr.unload_all().await;
}

/// Tool calling through llama-server's template parser: the model searches memory.
#[tokio::test]
async fn llama_memory_tool_roundtrip() {
    let _g = ONE_AT_A_TIME.lock().await;
    if !available() {
        return;
    }
    let (engine, store, chat) = setup(Sampling { think: Some(json!(false)), temperature: Some(0.0), ..Default::default() }, |_| {});
    store.create_note("Boat name", "The user's sailboat is called Marlinspike. It is moored in Tampa Bay.", "user").unwrap();
    let rec = Recorder::default();
    engine.run_turn(chat, Some("Check my notes: what is my sailboat called?"), &rec, &No, CancellationToken::new()).await.unwrap();
    let ev = rec.0.lock().unwrap();
    assert!(ev.iter().any(|e| matches!(e, TurnEvent::MemoryLookup { .. })), "model never searched memory: {ev:?}");
    drop(ev);
    let answer = rec.text(false);
    assert!(answer.contains("Marlinspike"), "answer: {answer}");
    engine.llama.mgr.unload_all().await;
}

/// gpt-oss from the Ollama store (no template in the blob): loads in upstream
/// llama.cpp with the bundled template, thinks at "low" effort, and calls tools.
#[tokio::test]
async fn llama_gpt_oss_from_ollama_store() {
    const GPT: &str = "ollama/gpt-oss:20b";
    let _g = ONE_AT_A_TIME.lock().await;
    if !available() || backend::find_model(&settings(), GPT).is_err() {
        eprintln!("SKIPPED: {GPT} not available");
        return;
    }
    let store = Arc::new(Store::open_in_memory().unwrap());
    store.set_setting("app", &settings()).unwrap();
    let ms = ModelSettings { num_ctx: Some(16384), sampling: Sampling { think: Some(json!("low")), temperature: Some(0.2), ..Default::default() }, ..Default::default() };
    store.set_model_settings(GPT, &serde_json::to_value(ms).unwrap()).unwrap();
    let chat = store.create_chat("New chat", GPT, "").unwrap().id;
    store.create_note("Boat name", "The user's sailboat is called Marlinspike.", "user").unwrap();
    let engine = Engine::new(store.clone());
    let rec = Recorder::default();
    let stats = engine.run_turn(chat, Some("Search my notes: what is my sailboat called?"), &rec, &No, CancellationToken::new()).await.unwrap();
    let ev = rec.0.lock().unwrap();
    let errors: Vec<_> = ev.iter().filter(|e| matches!(e, TurnEvent::Error { .. })).collect();
    assert!(errors.is_empty(), "{errors:?}");
    assert!(ev.iter().any(|e| matches!(e, TurnEvent::MemoryLookup { .. })), "no tool call");
    drop(ev);
    eprintln!("gpt-oss: {stats:?}\nthinking: {:?}\nanswer: {:?}", rec.text(true).chars().take(200).collect::<String>(), rec.text(false));
    assert!(!rec.text(true).is_empty(), "no reasoning streamed");
    assert!(rec.text(false).contains("Marlinspike"));
    assert!(stats.eval_tokens_per_s > 20.0, "slow: {stats:?}");
    engine.llama.mgr.unload_all().await;
}

/// The thinking budget: with reasoning control the model is told to answer and
/// does; without it (older llama-server) the turn stops with the budget message.
#[tokio::test]
async fn llama_thinking_budget() {
    let _g = ONE_AT_A_TIME.lock().await;
    if !available() {
        return;
    }
    let (engine, _store, chat) = setup(Sampling { think: Some(json!(true)), temperature: Some(0.6), ..Default::default() }, |s| {
        no_tools(s);
        s.budgets.thinking_tokens = 60;
    });
    let rec = Recorder::default();
    let stats = engine
        .run_turn(chat, Some("Think carefully about whether 1001 is prime, then answer yes or no."), &rec, &No, CancellationToken::new())
        .await
        .unwrap();
    let ev = rec.0.lock().unwrap();
    let answered = ev.iter().any(|e| matches!(e, TurnEvent::Notice { message } if message.contains("Thinking budget")));
    let stopped = ev.iter().any(|e| matches!(e, TurnEvent::Stopped { reason: StopReason::ThinkingBudget { .. }, .. }));
    drop(ev);
    eprintln!("answered={answered} stopped={stopped} {stats:?} answer={:?}", rec.text(false));
    assert!(answered || stopped);
    assert!(stats.thinking_tokens <= 60 + 256 + 5);
    if answered && !stopped {
        assert!(!rec.text(false).trim().is_empty(), "asked to answer but no answer came");
    }
    engine.llama.mgr.unload_all().await;
}
