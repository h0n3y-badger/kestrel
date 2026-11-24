//! Kestrel desktop app: Tauri shell around kestrel-core.

use kestrel_core::disk::{self, DiskUsage};
use kestrel_core::downloads::{Download, Downloads};
use kestrel_core::engine::{ApprovalRequest, Approver, Engine, EventSink, TurnEvent};
use kestrel_core::hub;
use kestrel_core::ollama::{ModelEntry, Ollama, RunningModel};
use kestrel_core::settings::{AppSettings, ModelSettings, Resolved, SAMPLING_KEYS};
use kestrel_core::store::{AuditEntry, Chat, Note, Preset, Store, StoredMessage};
use kestrel_core::sysmon::{Snapshot, SysMon};
use kestrel_core::vram::{self, Estimate, EstimateInput, Geometry};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

type CmdResult<T> = Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

struct AppState {
    store: Arc<Store>,
    engine: Arc<Engine>,
    sysmon: SysMon,
    downloads: Downloads,
    approvals: Arc<Mutex<HashMap<String, oneshot::Sender<bool>>>>,
    running: Mutex<HashMap<i64, CancellationToken>>,
    geometry: Mutex<HashMap<String, Geometry>>,
}

impl AppState {
    fn settings(&self) -> AppSettings {
        self.store.get_setting("app").unwrap_or_default()
    }
    fn ollama(&self) -> Ollama {
        Ollama::new(self.settings().ollama_host)
    }
}

struct TauriSink(AppHandle);
impl EventSink for TauriSink {
    fn emit(&self, chat_id: i64, ev: TurnEvent) {
        let _ = self.0.emit("turn", json!({"chat_id": chat_id, "event": ev}));
    }
}

/// Approval requests go to the UI as an event; the engine waits for the answer.
/// There is no "approve all": every request is answered one by one.
struct TauriApprover {
    app: AppHandle,
    pending: Arc<Mutex<HashMap<String, oneshot::Sender<bool>>>>,
}
impl Approver for TauriApprover {
    fn approve<'a>(&'a self, req: ApprovalRequest) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        Box::pin(async move {
            let (tx, rx) = oneshot::channel();
            self.pending.lock().unwrap().insert(req.id.clone(), tx);
            let id = req.id.clone();
            if self.app.emit("approval", &req).is_err() {
                self.pending.lock().unwrap().remove(&id);
                return false;
            }
            let ok = rx.await.unwrap_or(false);
            self.pending.lock().unwrap().remove(&id);
            ok
        })
    }
}

// ---------- settings ----------

#[tauri::command]
fn get_settings(st: State<AppState>) -> AppSettings {
    st.settings()
}

#[tauri::command]
fn save_settings(st: State<AppState>, settings: AppSettings) -> CmdResult<()> {
    kestrel_core::tools::policy::Policy::new(&settings.policy).map_err(|e| format!("invalid path list: {e}"))?;
    st.store.set_setting("app", &settings).map_err(err)
}

#[tauri::command]
fn default_denylist() -> Vec<String> {
    kestrel_core::tools::policy::DEFAULT_DENY.iter().map(|s| s.to_string()).collect()
}

// ---------- models ----------

#[derive(Serialize)]
struct ModelRow {
    #[serde(flatten)]
    entry: ModelEntry,
    running: Option<RunningModel>,
    disk: Option<DiskUsage>,
    settings: ModelSettings,
}

#[tauri::command]
async fn list_models(st: State<'_, AppState>) -> CmdResult<Vec<ModelRow>> {
    let o = st.ollama();
    let tags = o.tags().await.map_err(|e| format!("Ollama not reachable at {}: {e}", o.base()))?;
    let ps = o.ps().await.unwrap_or_default();
    // Store root from any model's weights path.
    let mut models_dir = None;
    if let Some(first) = tags.first() {
        if let Ok(s) = o.show(&first.name, false).await {
            models_dir = s.weights_path().and_then(|p| disk::models_dir_from_blob(&p));
        }
    }
    let mut rows = Vec::new();
    for e in tags {
        let running = ps.iter().find(|p| p.name == e.name).cloned();
        let disk = models_dir.as_ref().and_then(|d| disk::usage(d, &e.name).ok());
        let settings = st.engine.model_settings(&e.name).unwrap_or_default();
        rows.push(ModelRow { entry: e, running, disk, settings });
    }
    Ok(rows)
}

#[derive(Serialize)]
struct ModelInfo {
    capabilities: Vec<String>,
    thinking: Option<Value>,
    parameters: String,
    family: String,
    parameter_size: String,
    quantization: String,
    ctx_train: u64,
    layers: usize,
    is_moe: bool,
    swa_window: u64,
    /// Sampling defaults baked into the model (Modelfile PARAMETER lines).
    defaults: HashMap<String, Value>,
}

async fn geometry(st: &AppState, name: &str) -> CmdResult<Geometry> {
    if let Some(g) = st.geometry.lock().unwrap().get(name) {
        return Ok(g.clone());
    }
    let show = st.ollama().show(name, true).await.map_err(err)?;
    let g = Geometry::from_show(&show).ok_or("could not read model geometry")?;
    st.geometry.lock().unwrap().insert(name.to_string(), g.clone());
    Ok(g)
}

#[tauri::command]
async fn model_info(st: State<'_, AppState>, name: String) -> CmdResult<ModelInfo> {
    let show = st.ollama().show(&name, false).await.map_err(err)?;
    let g = geometry(&st, &name).await.ok();
    let mut defaults = HashMap::new();
    for line in show.parameters.lines() {
        let mut it = line.split_whitespace();
        if let (Some(k), Some(v)) = (it.next(), it.next()) {
            if SAMPLING_KEYS.contains(&k) || k == "num_ctx" {
                defaults.insert(k.to_string(), v.parse::<f64>().map(|f| json!(f)).unwrap_or(json!(v)));
            }
        }
    }
    Ok(ModelInfo {
        capabilities: show.capabilities.clone(),
        thinking: show.thinking.clone(),
        parameters: show.parameters.clone(),
        family: show.details.family.clone(),
        parameter_size: show.details.parameter_size.clone(),
        quantization: show.details.quantization_level.clone(),
        ctx_train: g.as_ref().map(|g| g.ctx_train).unwrap_or(0),
        layers: g.as_ref().map(|g| g.n_layer + 1).unwrap_or(0),
        is_moe: g.as_ref().is_some_and(|g| g.expert_bytes.iter().any(|b| *b > 0)),
        swa_window: g.as_ref().map(|g| g.swa_window).unwrap_or(0),
        defaults,
    })
}

#[tauri::command]
fn save_model_settings(st: State<AppState>, name: String, settings: ModelSettings) -> CmdResult<()> {
    let mut s = settings;
    // Keep the learned correction unless explicitly given.
    if s.vram_correction.is_none() {
        s.vram_correction = st.engine.model_settings(&name).ok().and_then(|m| m.vram_correction);
    }
    st.store.set_model_settings(&name, &serde_json::to_value(s).map_err(err)?).map_err(err)
}

#[derive(Serialize)]
struct VramReport {
    estimate: Estimate,
    /// VRAM free for this model right now (excluding what it already holds), bytes.
    available: u64,
    gpu_total: u64,
    fits: bool,
    spill_bytes: u64,
    /// Suggestions when it doesn't fit.
    max_layers_that_fit: usize,
    max_ctx_that_fits: u64,
    kv_type: String,
}

#[tauri::command]
async fn estimate_vram(st: State<'_, AppState>, name: String, settings: ModelSettings) -> CmdResult<VramReport> {
    let g = geometry(&st, &name).await?;
    let app = st.settings();
    let ctx = settings.num_ctx.unwrap_or(4096);
    let kv_type = app_kv_type(&st);
    let inp = EstimateInput {
        num_ctx: ctx,
        num_gpu: settings.num_gpu,
        kv_type: kv_type.clone(),
        num_batch: settings.num_batch.unwrap_or_else(|| vram::ollama_auto_batch(ctx)),
        num_cpu_moe: settings.num_cpu_moe.unwrap_or(0),
    };
    let corr = settings.vram_correction.or(st.engine.model_settings(&name).ok().and_then(|m| m.vram_correction)).unwrap_or(1.0);
    let est = vram::estimate(&g, &inp, corr);
    let snap = st.sysmon.snapshot();
    let gpu = snap.gpus.first();
    let (used, total) = gpu.map(|g| (g.used, g.total)).unwrap_or((0, 0));
    // Memory this model already holds doesn't count against it.
    let own = st.ollama().ps().await.unwrap_or_default().iter().find(|p| p.name == name).map(|p| p.size_vram + vram::RUNTIME_OVERHEAD).unwrap_or(0);
    let headroom = app.vram_headroom_mib * 1024 * 1024 + vram::RUNTIME_OVERHEAD;
    let available = (total + own).saturating_sub(used).saturating_sub(headroom);
    let fits = total > 0 && est.gpu_bytes <= available && est.cpu_bytes <= g.token_embd_bytes + 1;
    Ok(VramReport {
        spill_bytes: est.gpu_bytes.saturating_sub(available) + est.cpu_bytes.saturating_sub(g.token_embd_bytes),
        max_layers_that_fit: vram::max_layers_that_fit(&g, &inp, corr, available),
        max_ctx_that_fits: vram::max_ctx_that_fits(&g, &inp, corr, available),
        estimate: est,
        available,
        gpu_total: total,
        fits,
        kv_type,
    })
}

/// KV cache type the Ollama service uses (set in its env file; f16 if unset).
fn app_kv_type(_st: &AppState) -> String {
    std::fs::read_to_string("/etc/dinit.d/config/ollama.conf")
        .ok()
        .and_then(|t| t.lines().find_map(|l| l.trim().strip_prefix("OLLAMA_KV_CACHE_TYPE=").map(|v| v.trim().to_string())))
        .unwrap_or_else(|| "f16".into())
}

#[tauri::command]
async fn load_model(st: State<'_, AppState>, name: String) -> CmdResult<RunningModel> {
    st.engine.preload(&name).await.map_err(err)?;
    let ps = st.ollama().ps().await.map_err(err)?;
    let r = ps.into_iter().find(|p| p.name == name).ok_or("model did not stay loaded")?;
    // Learn how far off the estimate was (only for clean full-GPU loads).
    if r.size == r.size_vram {
        if let Ok(g) = geometry(&st, &name).await {
            let ms = st.engine.model_settings(&name).unwrap_or_default();
            let ctx = r.context_length.max(1);
            let inp = EstimateInput {
                num_ctx: ctx,
                num_gpu: ms.num_gpu,
                kv_type: app_kv_type(&st),
                num_batch: ms.num_batch.unwrap_or_else(|| vram::ollama_auto_batch(ctx)),
                num_cpu_moe: ms.num_cpu_moe.unwrap_or(0),
            };
            let est = vram::estimate(&g, &inp, 1.0).gpu_bytes.max(1);
            let ratio = (r.size_vram as f64 / est as f64).clamp(0.8, 1.25);
            let mut ms = ms;
            ms.vram_correction = Some(ms.vram_correction.map(|c| 0.5 * c + 0.5 * ratio).unwrap_or(ratio));
            let _ = st.store.set_model_settings(&name, &serde_json::to_value(ms).unwrap());
        }
    }
    Ok(r)
}

#[tauri::command]
async fn unload_model(st: State<'_, AppState>, name: String) -> CmdResult<()> {
    st.ollama().unload(&name).await.map_err(err)
}

#[tauri::command]
async fn running_models(st: State<'_, AppState>) -> CmdResult<Vec<RunningModel>> {
    st.ollama().ps().await.map_err(err)
}

#[tauri::command]
async fn delete_preview(st: State<'_, AppState>, name: String) -> CmdResult<DiskUsage> {
    let show = st.ollama().show(&name, false).await.map_err(err)?;
    let dir = show.weights_path().and_then(|p| disk::models_dir_from_blob(&p)).ok_or("can't find the model store")?;
    disk::usage(&dir, &name).map_err(err)
}

#[tauri::command]
async fn delete_model(st: State<'_, AppState>, name: String) -> CmdResult<()> {
    let o = st.ollama();
    let _ = o.unload(&name).await;
    o.delete(&name).await.map_err(err)?;
    let _ = st.store.delete_model_settings(&name);
    st.geometry.lock().unwrap().remove(&name);
    Ok(())
}

// ---------- presets ----------

#[tauri::command]
fn list_presets(st: State<AppState>) -> CmdResult<Vec<Preset>> {
    st.store.presets().map_err(err)
}

#[tauri::command]
fn save_preset(st: State<AppState>, id: Option<i64>, name: String, value: Value) -> CmdResult<i64> {
    st.store.save_preset(id, &name, &value).map_err(err)
}

#[tauri::command]
fn delete_preset(st: State<AppState>, id: i64) -> CmdResult<()> {
    st.store.delete_preset(id).map_err(err)
}

// ---------- chats ----------

#[tauri::command]
fn list_chats(st: State<AppState>) -> CmdResult<Vec<Chat>> {
    st.store.chats().map_err(err)
}

#[tauri::command]
fn create_chat(st: State<AppState>, model: String) -> CmdResult<Chat> {
    st.store.create_chat("New chat", &model, "").map_err(err)
}

#[derive(Serialize)]
struct ChatView {
    chat: Chat,
    messages: Vec<StoredMessage>,
    resolved: Vec<Resolved>,
    model_settings: ModelSettings,
    running: bool,
}

#[tauri::command]
fn get_chat(st: State<AppState>, id: i64) -> CmdResult<ChatView> {
    let chat = st.store.chat(id).map_err(err)?.ok_or("no such chat")?;
    let eff = st.engine.effective(id).map_err(err)?;
    Ok(ChatView {
        messages: st.store.messages(id).map_err(err)?,
        resolved: eff.resolved,
        model_settings: eff.model_settings,
        running: st.running.lock().unwrap().contains_key(&id),
        chat,
    })
}

#[tauri::command]
fn update_chat(st: State<AppState>, chat: Chat) -> CmdResult<()> {
    st.store.update_chat(&chat).map_err(err)
}

#[tauri::command]
fn delete_chat(st: State<AppState>, id: i64) -> CmdResult<()> {
    if let Some(t) = st.running.lock().unwrap().remove(&id) {
        t.cancel();
    }
    st.store.delete_chat(id).map_err(err)
}

fn spawn_turn(app: AppHandle, chat_id: i64, text: Option<String>) -> CmdResult<()> {
    let st = app.state::<AppState>();
    let cancel = CancellationToken::new();
    {
        let mut running = st.running.lock().unwrap();
        if running.contains_key(&chat_id) {
            return Err("a reply is already running in this chat".into());
        }
        running.insert(chat_id, cancel.clone());
    }
    let engine = st.engine.clone();
    let approver = TauriApprover { app: app.clone(), pending: st.approvals.clone() };
    tauri::async_runtime::spawn(async move {
        let sink = TauriSink(app.clone());
        let res = engine.run_turn(chat_id, text.as_deref(), &sink, &approver, cancel).await;
        if let Err(e) = res {
            sink.emit(chat_id, TurnEvent::Error { message: format!("{e:#}") });
        }
        app.state::<AppState>().running.lock().unwrap().remove(&chat_id);
        let _ = app.emit("turn_finished", json!({"chat_id": chat_id}));
    });
    Ok(())
}

#[tauri::command]
fn send_message(app: AppHandle, chat_id: i64, text: String) -> CmdResult<()> {
    spawn_turn(app, chat_id, Some(text))
}

/// Drop `from_message_id` and everything after it, then reply again
/// (regenerate an answer, or edit a user message and resend).
#[tauri::command]
fn rewind_and_send(app: AppHandle, chat_id: i64, from_message_id: i64, text: Option<String>) -> CmdResult<()> {
    let st = app.state::<AppState>();
    if st.running.lock().unwrap().contains_key(&chat_id) {
        return Err("stop the running reply first".into());
    }
    st.store.truncate_chat_from(chat_id, from_message_id).map_err(err)?;
    spawn_turn(app.clone(), chat_id, text)
}

#[tauri::command]
fn stop_reply(st: State<AppState>, chat_id: i64) {
    if let Some(t) = st.running.lock().unwrap().get(&chat_id) {
        t.cancel();
    }
}

#[tauri::command]
fn resolve_approval(st: State<AppState>, id: String, approved: bool) {
    if let Some(tx) = st.approvals.lock().unwrap().remove(&id) {
        let _ = tx.send(approved);
    }
}

#[tauri::command]
async fn preload_model(st: State<'_, AppState>, name: String) -> CmdResult<()> {
    st.engine.preload(&name).await.map_err(err)
}

// ---------- notes, audit ----------

#[tauri::command]
fn list_notes(st: State<AppState>) -> CmdResult<Vec<Note>> {
    st.store.notes().map_err(err)
}

#[tauri::command]
fn save_note(st: State<AppState>, id: Option<i64>, title: String, body: String) -> CmdResult<i64> {
    match id {
        Some(id) => st.store.update_note(id, &title, &body).map(|_| id).map_err(err),
        None => st.store.create_note(&title, &body, "user").map_err(err),
    }
}

#[tauri::command]
fn delete_note(st: State<AppState>, id: i64) -> CmdResult<()> {
    st.store.delete_note(id).map_err(err)
}

#[tauri::command]
fn list_audit(st: State<AppState>, limit: usize, filter: Option<String>) -> CmdResult<Vec<AuditEntry>> {
    st.store.audit_entries(limit, filter.as_deref()).map_err(err)
}

// ---------- discovery, downloads, system ----------

#[tauri::command]
async fn search_library(query: String) -> CmdResult<Vec<hub::LibraryModel>> {
    hub::search_ollama(&query).await.map_err(err)
}

#[tauri::command]
async fn library_tags(name: String) -> CmdResult<Vec<hub::LibraryTag>> {
    hub::ollama_tags(&name).await.map_err(err)
}

#[tauri::command]
async fn search_hf(query: String) -> CmdResult<Vec<hub::HfRepo>> {
    hub::search_hf(&query).await.map_err(err)
}

#[tauri::command]
async fn hf_quants(repo: String) -> CmdResult<hub::HfQuants> {
    hub::hf_quants(&repo).await.map_err(err)
}

// async: Downloads::start spawns onto the Tokio runtime, which sync commands
// (run on the GTK main thread) don't have.
#[tauri::command]
async fn start_download(st: State<'_, AppState>, name: String) -> CmdResult<()> {
    st.downloads.start(st.ollama(), name);
    Ok(())
}

#[tauri::command]
fn pause_download(st: State<AppState>, name: String) {
    st.downloads.pause(&name);
}

#[tauri::command]
fn forget_download(st: State<AppState>, name: String) {
    st.downloads.forget(&name);
}

#[tauri::command]
fn list_downloads(st: State<AppState>) -> Vec<Download> {
    st.downloads.list()
}

#[tauri::command]
fn system_snapshot(st: State<AppState>) -> Snapshot {
    st.sysmon.snapshot()
}

// ---------- UI self-test (debug builds only) ----------
//
// `KESTREL_AUTOTEST=<scenario>` makes a debug build run one of the committed
// scenarios in ui/src/autotest/ against the real backend, with its window hidden
// and its data in `KESTREL_DATA_DIR`, then exit. Release builds have none of it.
// See tools/autotest.sh.

#[cfg(debug_assertions)]
fn autotest_name() -> Option<String> {
    std::env::var("KESTREL_AUTOTEST").ok().filter(|s| !s.is_empty())
}
#[cfg(not(debug_assertions))]
fn autotest_name() -> Option<String> {
    None
}

#[tauri::command]
fn autotest_scenario() -> Option<Value> {
    let name = autotest_name()?;
    Some(json!({"name": name, "data_dir": std::env::var("KESTREL_DATA_DIR").unwrap_or_default()}))
}

#[tauri::command]
fn autotest_report(text: String) {
    if autotest_name().is_none() {
        return;
    }
    if let Ok(path) = std::env::var("KESTREL_AUTOTEST_REPORT") {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{text}");
        }
    }
}

#[tauri::command]
fn autotest_finish(app: AppHandle, ok: bool) {
    if autotest_name().is_some() {
        app.exit(if ok { 0 } else { 1 });
    }
}

#[tauri::command]
async fn ollama_status(st: State<'_, AppState>) -> CmdResult<String> {
    st.ollama().version().await.map_err(err)
}

fn main() {
    let data = match (autotest_name(), std::env::var("KESTREL_DATA_DIR")) {
        (Some(_), Ok(dir)) => std::path::PathBuf::from(dir),
        _ => dirs::data_dir().expect("no data dir").join("kestrel"),
    };
    let store = Arc::new(Store::open(&data.join("kestrel.db")).expect("opening database"));
    tauri::Builder::default()
        .setup(move |app| {
            let handle = app.handle().clone();
            let downloads = Downloads::new(move |d| {
                let _ = handle.emit("download", d);
            });
            // The window starts hidden (tauri.conf.json) so self-tests never show it.
            if autotest_name().is_none() {
                if let Some(w) = app.get_webview_window("main") {
                    let _ = w.show();
                }
            }
            app.manage(AppState {
                engine: Arc::new(Engine::new(store.clone())),
                store: store.clone(),
                sysmon: SysMon::new(),
                downloads,
                approvals: Default::default(),
                running: Default::default(),
                geometry: Default::default(),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_settings, save_settings, default_denylist,
            list_models, model_info, save_model_settings, estimate_vram, load_model, unload_model,
            running_models, delete_preview, delete_model, preload_model,
            list_presets, save_preset, delete_preset,
            list_chats, create_chat, get_chat, update_chat, delete_chat,
            send_message, rewind_and_send, stop_reply, resolve_approval,
            list_notes, save_note, delete_note, list_audit,
            search_library, library_tags, search_hf, hf_quants,
            start_download, pause_download, forget_download, list_downloads,
            system_snapshot, ollama_status, autotest_scenario, autotest_report, autotest_finish,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Kestrel");
}
