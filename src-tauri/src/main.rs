//! Kestrel desktop app: Tauri shell around kestrel-core.

use kestrel_core::backend::{self, MemoryPlan, PlanInputs};
use kestrel_core::disk::{self, DiskUsage};
use kestrel_core::downloads::{Download, Downloads, Source};
use kestrel_core::engine::{ApprovalRequest, Approver, ContextInfo, Engine, EventSink, PromptPreview, TurnEvent};
use kestrel_core::harness::{self, ModeConfig, ModeView, WorkspaceCheck};
use kestrel_core::library::LocalModel;
use kestrel_core::ollama::{ModelDetails, ModelEntry, Ollama, RunningModel};
use kestrel_core::settings::{AppSettings, ModelSettings, Resolved, SAMPLING_KEYS};
use kestrel_core::store::{AuditEntry, Chat, Compaction, Note, Preset, Store, StoredMessage};
use kestrel_core::sysmon::{self, Snapshot, SysMon};
use kestrel_core::vram::{self, Estimate, EstimateInput, Geometry};
use kestrel_core::{gguf, hub, llamacpp};
use std::path::PathBuf;
use std::time::SystemTime;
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
    /// Parsed GGUF headers by path (re-read when the file changes).
    headers: Mutex<HashMap<PathBuf, (SystemTime, Arc<Header>)>>,
    /// Runtime installs in progress, by variant.
    installs: Mutex<HashMap<String, CancellationToken>>,
    /// Last progress event of each install in progress (for a page opened mid-install).
    install_progress: Mutex<HashMap<String, InstallEvent>>,
}

/// What Kestrel needs from a GGUF header.
struct Header {
    geometry: Geometry,
    caps: Vec<String>,
    arch: String,
    n_params: u64,
    quant: String,
    defaults: HashMap<String, Value>,
}

impl AppState {
    fn settings(&self) -> AppSettings {
        self.store.get_setting("app").unwrap_or_default()
    }
    fn ollama(&self) -> Ollama {
        Ollama::new(self.settings().ollama_host)
    }
    fn llama(&self) -> bool {
        Engine::is_llama(&self.settings())
    }
    fn basalt(&self) -> bool {
        self.settings().backend == backend::BASALT
    }

    fn header(&self, m: &LocalModel) -> Result<Arc<Header>, String> {
        let mtime = m.path.metadata().and_then(|x| x.modified()).map_err(err)?;
        if let Some((t, h)) = self.headers.lock().unwrap().get(&m.path) {
            if *t == mtime {
                return Ok(h.clone());
            }
        }
        let g = gguf::read_cached(&m.path).map_err(|e| format!("{e:#}"))?;
        let geometry = Geometry::from_gguf(&g).ok_or("could not read the model's layer geometry")?;
        let mut defaults = HashMap::new();
        // Sampling recommendations some GGUFs carry (general.sampling.*), then
        // Ollama's params layer on top.
        for (k, ours) in [("temp", "temperature"), ("top_p", "top_p"), ("top_k", "top_k"), ("min_p", "min_p"), ("penalty_repeat", "repeat_penalty")] {
            if let Some(v) = g.meta.get(&format!("general.sampling.{k}")) {
                defaults.insert(ours.to_string(), v.clone());
            }
        }
        for (k, v) in &m.defaults {
            if SAMPLING_KEYS.contains(&k.as_str()) || k == "num_ctx" {
                defaults.insert(k.clone(), v.clone());
            }
        }
        let h = Arc::new(Header {
            caps: backend::llama_capabilities(m),
            arch: g.arch().to_string(),
            n_params: g.n_params(),
            quant: g.main_type(),
            geometry,
            defaults,
        });
        self.headers.lock().unwrap().insert(m.path.clone(), (mtime, h.clone()));
        Ok(h)
    }

    /// Memory this model could use right now: (VRAM free incl. what it holds,
    /// minus headroom; GPU total; GPU name; RAM free incl. what it holds).
    fn free_for(&self, name: &str) -> (u64, u64, String, u64) {
        let base = self.free_base();
        let own = self
            .engine
            .llama
            .mgr
            .get(name)
            .and_then(|s| s.pid)
            .map(|pid| (self.sysmon.gpu_usage(pid).unwrap_or(0), sysmon::process_mem(pid).held()))
            .unwrap_or((0, 0));
        base.for_model(own)
    }

    /// The parts of `free_for` that don't depend on the model (one snapshot).
    fn free_base(&self) -> FreeBase {
        let snap = self.sysmon.snapshot();
        let gpu = snap.gpus.first();
        let (used, total, gname) = gpu.map(|g| (g.used, g.total, g.name.clone())).unwrap_or((0, 0, String::new()));
        FreeBase {
            used,
            total,
            gname,
            headroom: self.settings().vram_headroom_mib * 1024 * 1024,
            ram_avail: sysmon::ram_available(),
            ram_total: snap.ram.total,
        }
    }
}

struct FreeBase {
    used: u64,
    total: u64,
    gname: String,
    headroom: u64,
    ram_avail: u64,
    ram_total: u64,
}

impl FreeBase {
    /// `own` = (GPU, RAM) bytes the model already holds; RAM as
    /// `ProcMem::held`, i.e. not what MemAvailable already counts.
    fn for_model(&self, own: (u64, u64)) -> (u64, u64, String, u64) {
        let vram_free = (self.total + own.0).saturating_sub(self.used).saturating_sub(self.headroom);
        (vram_free, self.total, self.gname.clone(), cap_ram(self.ram_avail + own.1, self.ram_total))
    }
}

/// Free RAM can't exceed what is installed (0 = unknown, no cap).
fn cap_ram(free: u64, total: u64) -> u64 {
    if total == 0 { free } else { free.min(total) }
}

fn human_params(n: u64) -> String {
    if n >= 1_000_000_000 {
        format!("{:.1}B", n as f64 / 1e9)
    } else {
        format!("{}M", n / 1_000_000)
    }
}

/// A loaded model, measured (both backends).
#[derive(Serialize, Clone)]
struct Loaded {
    name: String,
    vram: u64,
    /// Resident RAM (VmRSS), for display.
    ram: u64,
    /// RAM that unloading gives back beyond MemAvailable (`ProcMem::held`),
    /// for the free-memory maths.
    #[serde(skip)]
    ram_held: u64,
    ctx: u64,
    pid: Option<u32>,
    command_line: String,
    idle_secs: u64,
    /// (layers on GPU, total), llama.cpp only.
    offloaded: Option<(u64, u64)>,
    backend: String,
}

fn loaded_llama(st: &AppState) -> Vec<Loaded> {
    st.engine
        .llama
        .mgr
        .list()
        .into_iter()
        .filter(|i| !i.embedding)
        .map(|i| {
            let gpu = i.pid.and_then(|p| st.sysmon.gpu_usage(p));
            let mem = i.pid.map(sysmon::process_mem).unwrap_or_default();
            Loaded {
                name: i.id,
                vram: gpu.unwrap_or(0),
                ram: mem.rss,
                ram_held: mem.held(),
                ctx: i.ctx,
                pid: i.pid,
                command_line: i.command_line,
                idle_secs: i.idle_secs,
                offloaded: i.offloaded,
                backend: "llama.cpp".into(),
            }
        })
        .collect()
}

fn loaded_from_ollama(r: RunningModel) -> Loaded {
    Loaded {
        vram: r.size_vram,
        ram: r.size.saturating_sub(r.size_vram),
        ram_held: r.size.saturating_sub(r.size_vram),
        ctx: r.context_length,
        name: r.name,
        pid: None,
        command_line: String::new(),
        idle_secs: 0,
        offloaded: None,
        backend: "ollama".into(),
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
    st.store.set_setting("app", &settings).map_err(err)?;
    // Kestrel's own basalt server only runs while it is the backend.
    if settings.backend != backend::BASALT || !settings.basalt_managed {
        let engine = st.engine.clone();
        tauri::async_runtime::spawn(async move { engine.stop_basalt().await });
    }
    Ok(())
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
    running: Option<Loaded>,
    disk: Option<DiskUsage>,
    settings: ModelSettings,
    /// "kestrel" (downloaded), "ollama" (Ollama's store, used in place),
    /// "import" (a file added by path), "ollama-api" (Ollama backend).
    source: String,
    path: Option<String>,
    has_mmproj: bool,
    /// Where it would go with its saved settings: "gpu" | "split" | "cpu" | "too_big".
    fit: Option<String>,
    fit_vram: u64,
    fit_ram: u64,
}

#[tauri::command]
async fn list_models(st: State<'_, AppState>) -> CmdResult<Vec<ModelRow>> {
    if st.basalt() {
        list_models_basalt(&st).await
    } else if st.llama() {
        list_models_llama(&st).await
    } else {
        list_models_ollama(&st).await
    }
}

/// The models the basalt server has configured (`/v1/models`). Basalt owns
/// their files and memory, so Kestrel only lists them (plus each one's saved
/// sampling) and tracks which are loaded.
async fn list_models_basalt(st: &AppState) -> CmdResult<Vec<ModelRow>> {
    let s = st.settings();
    let client = st.engine.basalt(&s).await.map_err(|e| format!("{e:#}"))?;
    let models = client
        .models()
        .await
        .map_err(|e| format!("basalt not reachable at {}: {e}", client.url()))?;
    let mut rows = Vec::new();
    for m in models {
        let running = (m.status.value == "loaded").then(|| Loaded {
            name: m.id.clone(),
            vram: 0,
            ram: 0,
            ram_held: 0,
            ctx: client.ctx_of(&m.id),
            pid: None,
            command_line: String::new(),
            idle_secs: 0,
            offloaded: None,
            backend: "basalt".into(),
        });
        let settings = st.engine.model_settings(&m.id).unwrap_or_default();
        rows.push(ModelRow {
            entry: ModelEntry {
                name: m.id.clone(),
                size: 0,
                digest: String::new(),
                modified_at: String::new(),
                details: ModelDetails { format: "gguf".into(), ..Default::default() },
            },
            running,
            disk: None,
            settings,
            source: "basalt".into(),
            path: None,
            has_mmproj: false,
            fit: None,
            fit_vram: 0,
            fit_ram: 0,
        });
    }
    Ok(rows)
}

fn ollama_manifests(s: &AppSettings) -> Option<disk::Manifests> {
    let store = if s.ollama_store.trim().is_empty() { kestrel_core::library::default_ollama_store() } else { Some(PathBuf::from(s.ollama_store.trim())) };
    store.and_then(|d| disk::read_manifests(&d).ok())
}

/// What deleting a llama.cpp-backend model frees.
fn llama_disk(manifests: Option<&disk::Manifests>, m: &LocalModel, all: &[LocalModel]) -> DiskUsage {
    match m.source.as_str() {
        "kestrel" => {
            let mut freed = m.size;
            // The projector goes too when no other model in the folder uses it.
            if let Some(mm) = &m.mmproj {
                let shared = all.iter().any(|o| o.id != m.id && o.mmproj.as_ref() == Some(mm));
                if !shared {
                    freed += mm.metadata().map(|x| x.len()).unwrap_or(0);
                }
            }
            DiskUsage { model: m.id.clone(), total_bytes: freed, freed_bytes: freed, shared_with: vec![] }
        }
        "ollama" => {
            let name = m.id.trim_start_matches("ollama/");
            manifests
                .and_then(|all| disk::usage_in(all, name))
                .map(|mut u| {
                    u.model = m.id.clone();
                    u
                })
                .unwrap_or(DiskUsage { model: m.id.clone(), total_bytes: m.size, freed_bytes: m.size, shared_with: vec![] })
        }
        _ => DiskUsage { model: m.id.clone(), total_bytes: m.size, freed_bytes: 0, shared_with: vec![] },
    }
}

async fn list_models_llama(st: &AppState) -> CmdResult<Vec<ModelRow>> {
    let s = st.settings();
    let models = backend::local_models(&s);
    let loaded = loaded_llama(st);
    // Once per listing, not per model: a sysmon snapshot and the Ollama manifests.
    let free = st.free_base();
    let manifests = models.iter().any(|m| m.source == "ollama").then(|| ollama_manifests(&s)).flatten();
    let mut rows = Vec::new();
    for m in &models {
        let h = st.header(m).ok();
        let settings = st.engine.model_settings(&m.id).unwrap_or_default();
        let mut fit = (None, 0, 0);
        if let Some(h) = &h {
            let own = loaded.iter().find(|l| l.name == m.id).map(|l| (l.vram, l.ram_held)).unwrap_or((0, 0));
            let (vram_free, gpu_total, gpu_name, ram_free) = free.for_model(own);
            if let Ok(p) = backend::memory_plan(PlanInputs {
                settings: &s,
                model_settings: &settings,
                model: m,
                geometry: &h.geometry,
                vram_free,
                gpu_total,
                gpu_name,
                ram_free,
                use_fit_tool: false,
            })
            .await
            {
                fit = (Some(p.verdict), p.vram_bytes, p.ram_bytes);
            }
        }
        rows.push(ModelRow {
            entry: ModelEntry {
                name: m.id.clone(),
                size: m.size,
                digest: String::new(),
                modified_at: m.modified.clone(),
                details: ModelDetails {
                    family: h.as_ref().map(|h| h.arch.clone()).unwrap_or_default(),
                    parameter_size: h.as_ref().map(|h| human_params(h.n_params)).unwrap_or_default(),
                    quantization_level: h.as_ref().map(|h| h.quant.clone()).unwrap_or_default(),
                    format: "gguf".into(),
                },
            },
            running: loaded.iter().find(|l| l.name == m.id).cloned(),
            disk: Some(llama_disk(manifests.as_ref(), m, &models)),
            settings,
            source: m.source.clone(),
            path: Some(m.path.display().to_string()),
            has_mmproj: m.mmproj.is_some(),
            fit: fit.0,
            fit_vram: fit.1,
            fit_ram: fit.2,
        });
    }
    Ok(rows)
}

async fn list_models_ollama(st: &AppState) -> CmdResult<Vec<ModelRow>> {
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
    let manifests = models_dir.as_ref().and_then(|d| disk::read_manifests(d).ok());
    let mut rows = Vec::new();
    for e in tags {
        let running = ps.iter().find(|p| p.name == e.name).cloned().map(loaded_from_ollama);
        let disk = manifests.as_ref().and_then(|all| disk::usage_in(all, &e.name));
        let settings = st.engine.model_settings(&e.name).unwrap_or_default();
        rows.push(ModelRow { entry: e, running, disk, settings, source: "ollama-api".into(), path: None, has_mmproj: false, fit: None, fit_vram: 0, fit_ram: 0 });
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
    /// Sampling defaults that came with the model (Modelfile PARAMETER lines,
    /// Ollama params layer, or GGUF general.sampling.*).
    defaults: HashMap<String, Value>,
    path: Option<String>,
    mmproj: Option<String>,
    source: String,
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
    if st.basalt() {
        return model_info_basalt(&st, &name).await;
    }
    if !st.llama() {
        return model_info_ollama(&st, name).await;
    }
    let s = st.settings();
    let m = backend::find_model(&s, &name).map_err(err)?;
    let h = st.header(&m)?;
    let g = &h.geometry;
    let thinking = h.caps.iter().any(|c| c == "thinking").then(|| {
        if h.arch == "gpt-oss" {
            json!({"values": ["low", "medium", "high"], "default": "medium"})
        } else {
            json!({"values": [true, false], "default": true})
        }
    });
    Ok(ModelInfo {
        capabilities: h.caps.clone(),
        thinking,
        parameters: String::new(),
        family: h.arch.clone(),
        parameter_size: human_params(h.n_params),
        quantization: h.quant.clone(),
        ctx_train: g.ctx_train,
        layers: g.n_layer + 1,
        is_moe: g.expert_bytes.iter().any(|b| *b > 0),
        swa_window: g.swa_window,
        defaults: h.defaults.clone(),
        path: Some(m.path.display().to_string()),
        mmproj: m.mmproj.as_ref().map(|p| p.display().to_string()),
        source: m.source.clone(),
    })
}

async fn model_info_ollama(st: &AppState, name: String) -> CmdResult<ModelInfo> {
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
        path: show.weights_path(),
        mmproj: None,
        source: "ollama-api".into(),
    })
}

/// What basalt reports about one of its models. Basalt doesn't expose geometry
/// (layers, training context) over `/v1/models`, so those stay zero; the
/// thinking tiers come from the dialect's `supported_efforts`.
async fn model_info_basalt(st: &AppState, name: &str) -> CmdResult<ModelInfo> {
    let s = st.settings();
    let client = st.engine.basalt(&s).await.map_err(|e| format!("{e:#}"))?;
    let models = client
        .models()
        .await
        .map_err(|e| format!("basalt not reachable at {}: {e}", client.url()))?;
    let m = models.into_iter().find(|m| m.id == name).ok_or("model not found in basalt")?;
    // Thinking values: off (basalt's `none`), then the effort tiers (or on).
    let values = m.thinking_values();
    let caps = if values.is_some() { vec!["tools".to_string(), "thinking".to_string()] } else { vec!["tools".to_string()] };
    let thinking = values.map(|values| json!({ "values": values, "default": Value::Null }));
    Ok(ModelInfo {
        capabilities: caps,
        thinking,
        parameters: String::new(),
        family: String::new(),
        parameter_size: String::new(),
        quantization: String::new(),
        ctx_train: m.context_length.unwrap_or(0),
        layers: 0,
        is_moe: false,
        swa_window: 0,
        defaults: HashMap::new(),
        path: None,
        mmproj: None,
        source: "basalt".into(),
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

/// Where a model will go and what it will take, before loading. llama.cpp:
/// llama.cpp's own placement (dry run) or Kestrel's estimate of it. Ollama:
/// Kestrel's estimate at the settings given.
#[tauri::command]
async fn memory_plan(st: State<'_, AppState>, name: String, settings: ModelSettings) -> CmdResult<MemoryPlan> {
    let s = st.settings();
    if s.backend == backend::BASALT {
        return Err("basalt manages its own memory and context; there is no placement plan for it".into());
    }
    if !Engine::is_llama(&s) {
        return memory_plan_ollama(&st, &name, &settings).await;
    }
    let m = backend::find_model(&s, &name).map_err(err)?;
    let h = st.header(&m)?;
    let (vram_free, gpu_total, gpu_name, ram_free) = st.free_for(&name);
    let mut ms = settings;
    if ms.vram_correction.is_none() {
        ms.vram_correction = st.engine.model_settings(&name).ok().and_then(|x| x.vram_correction);
    }
    let loaded = st.engine.llama.mgr.get(&name).is_some();
    // Loading this model unloads the least recently used chat model(s) first
    // when the limit is reached; their memory counts as free for this plan.
    let others: Vec<Loaded> = loaded_llama(&st).into_iter().filter(|l| l.name != name).collect();
    let evicted: Vec<&Loaded> = if loaded || others.len() < s.max_loaded_models.max(1) {
        vec![]
    } else {
        let mut o: Vec<&Loaded> = others.iter().collect();
        o.sort_by_key(|l| std::cmp::Reverse(l.idle_secs));
        o.into_iter().take(others.len() + 1 - s.max_loaded_models.max(1)).collect()
    };
    let (evicted_vram, evicted_ram) = evicted.iter().fold((0, 0), |a, l| (a.0 + l.vram, a.1 + l.ram_held));
    let mut plan = backend::memory_plan(PlanInputs {
        settings: &s,
        model_settings: &ms,
        model: &m,
        geometry: &h.geometry,
        vram_free: vram_free + evicted_vram,
        gpu_total,
        gpu_name,
        ram_free: cap_ram(ram_free + evicted_ram, sysmon::ram_total()),
        // The dry run measures free VRAM itself, which a loaded model (this
        // one, or one that will be unloaded first) would distort.
        use_fit_tool: !loaded && evicted.is_empty(),
    })
    .await
    .map_err(err)?;
    if !evicted.is_empty() {
        let names: Vec<&str> = evicted.iter().map(|l| l.name.as_str()).collect();
        plan.warnings.push(format!("Loading unloads {} first; its memory is counted as free here.", names.join(", ")));
    }
    Ok(plan)
}

async fn memory_plan_ollama(st: &AppState, name: &str, settings: &ModelSettings) -> CmdResult<MemoryPlan> {
    let r = estimate_vram_inner(st, name, settings).await?;
    let e = &r.estimate;
    let g = geometry(st, name).await?;
    let fits_gpu = r.fits;
    let gb = |b: u64| format!("{:.1} GB", b as f64 / 1e9);
    Ok(MemoryPlan {
        source: "estimate".into(),
        ctx: e.ctx,
        ctx_auto: settings.num_ctx.is_none(),
        ctx_train: g.ctx_train,
        gpu_layers: e.layers_gpu as i64,
        gpu_layers_auto: settings.num_gpu.is_none(),
        layers_total: e.layers_total,
        is_moe: g.expert_bytes.iter().any(|b| *b > 0),
        expert_layers_on_cpu: settings.num_cpu_moe.unwrap_or(0),
        vram_bytes: e.gpu_bytes,
        ram_bytes: e.cpu_bytes,
        vram: backend::Parts { weights: e.weights_gpu, kv: e.kv_gpu, compute: e.compute_gpu },
        ram: backend::Parts { weights: e.weights_cpu, kv: e.kv_cpu, compute: 0 },
        vram_available: r.available,
        ram_available: sysmon::ram_available(),
        gpu_total: r.gpu_total,
        gpu_name: String::new(),
        verdict: if fits_gpu { "gpu" } else { "split" }.into(),
        summary: if fits_gpu {
            format!("Fits on the GPU: {} VRAM.", gb(e.gpu_bytes))
        } else {
            format!(
                "Will spill to CPU: about {} won't fit in VRAM. Fully on the GPU up to {}k context, or {}/{} GPU layers at this context.",
                gb(r.spill_bytes),
                r.max_ctx_that_fits / 1024,
                r.max_layers_that_fit,
                e.layers_total
            )
        },
        kv_type: r.kv_type,
        command_line: String::new(),
        warnings: if settings.num_ctx.is_none() { vec!["Ollama's default context is 4096 on cards under 23 GB.".into()] } else { vec![] },
        elapsed_ms: 0,
    })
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

async fn estimate_vram_inner(st: &AppState, name: &str, settings: &ModelSettings) -> CmdResult<VramReport> {
    let name = name.to_string();
    let g = geometry(st, &name).await?;
    let app = st.settings();
    let ctx = settings.num_ctx.unwrap_or(4096);
    let kv_type = app_kv_type(st);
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
async fn load_model(st: State<'_, AppState>, name: String) -> CmdResult<Loaded> {
    if st.basalt() {
        // Basalt loads the model itself (/v1/load blocks until the weights are in);
        // Kestrel has no view of its memory, so only the context is reported.
        st.engine.preload(&name).await.map_err(|e| format!("{e:#}"))?;
        let s = st.settings();
        let client = st.engine.basalt(&s).await.map_err(|e| format!("{e:#}"))?;
        let m = client
            .models()
            .await
            .map_err(|e| format!("{e:#}"))?
            .into_iter()
            .find(|m| m.id == name)
            .ok_or("model did not stay loaded")?;
        if m.status.value != "loaded" {
            return Err("model did not stay loaded".into());
        }
        let ctx = client.ctx_of(&name);
        return Ok(Loaded {
            name,
            vram: 0,
            ram: 0,
            ram_held: 0,
            ctx,
            pid: None,
            command_line: String::new(),
            idle_secs: 0,
            offloaded: None,
            backend: "basalt".into(),
        });
    }
    if !st.llama() {
        return load_model_ollama(&st, name).await.map(loaded_from_ollama);
    }
    st.engine.preload(&name).await.map_err(|e| format!("{e:#}"))?;
    // Let CUDA finish its allocations before measuring.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let l = loaded_llama(&st).into_iter().find(|l| l.name == name).ok_or("model did not stay loaded")?;
    // Learn how far off the estimate is, from clean all-GPU loads of dense models.
    let s = st.settings();
    if let (Ok(m), Some((on_gpu, total))) = (backend::find_model(&s, &name), l.offloaded) {
        if let Ok(h) = st.header(&m) {
            let g = &h.geometry;
            let mut ms = st.engine.model_settings(&name).unwrap_or_default();
            let dense = g.expert_bytes.iter().all(|b| *b == 0);
            if dense && on_gpu == total && l.vram > 0 {
                let spec = backend::load_spec(&s, &ms, &m);
                let inp = EstimateInput {
                    num_ctx: l.ctx.max(1),
                    num_gpu: None,
                    kv_type: spec.kv_type.unwrap_or_else(|| "f16".into()),
                    num_batch: spec.ubatch.unwrap_or(512),
                    num_cpu_moe: 0,
                };
                let est = vram::estimate(g, &inp, 1.0).gpu_bytes + vram::RUNTIME_OVERHEAD;
                let ratio = (l.vram as f64 / est as f64).clamp(0.8, 1.25);
                ms.vram_correction = Some(ms.vram_correction.map(|c| 0.5 * c + 0.5 * ratio).unwrap_or(ratio));
                let _ = st.store.set_model_settings(&name, &serde_json::to_value(ms).unwrap());
            }
        }
    }
    Ok(l)
}

async fn load_model_ollama(st: &AppState, name: String) -> CmdResult<RunningModel> {
    st.engine.preload(&name).await.map_err(err)?;
    let ps = st.ollama().ps().await.map_err(err)?;
    let r = ps.into_iter().find(|p| p.name == name).ok_or("model did not stay loaded")?;
    // Learn how far off the estimate was (only for clean full-GPU loads).
    if r.size == r.size_vram {
        if let Ok(g) = geometry(st, &name).await {
            let ms = st.engine.model_settings(&name).unwrap_or_default();
            let ctx = r.context_length.max(1);
            let inp = EstimateInput {
                num_ctx: ctx,
                num_gpu: ms.num_gpu,
                kv_type: app_kv_type(st),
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
    if st.basalt() {
        let s = st.settings();
        match st.engine.basalt_running(&s) {
            Some(b) => b.unload(&name).await.map_err(|e| format!("{e:#}")),
            None => Ok(()), // Kestrel's server isn't running: nothing is loaded
        }
    } else if st.llama() {
        st.engine.llama.mgr.unload(&name).await;
        Ok(())
    } else {
        st.ollama().unload(&name).await.map_err(err)
    }
}

#[tauri::command]
async fn running_models(st: State<'_, AppState>) -> CmdResult<Vec<Loaded>> {
    if st.basalt() {
        let s = st.settings();
        // Polled: never starts Kestrel's server, only asks a running one.
        let Some(client) = st.engine.basalt_running(&s) else { return Ok(Vec::new()) };
        let models = client.models().await.map_err(|e| format!("{e:#}"))?;
        return Ok(models
            .into_iter()
            .filter(|m| m.status.value == "loaded")
            .map(|m| {
                let ctx = client.ctx_of(&m.id);
                Loaded {
                    name: m.id,
                    vram: 0,
                    ram: 0,
                    ram_held: 0,
                    ctx,
                    pid: None,
                    command_line: String::new(),
                    idle_secs: 0,
                    offloaded: None,
                    backend: "basalt".into(),
                }
            })
            .collect());
    }
    if st.llama() {
        Ok(loaded_llama(&st))
    } else {
        Ok(st.ollama().ps().await.map_err(err)?.into_iter().map(loaded_from_ollama).collect())
    }
}

#[derive(Serialize)]
struct DeletePreview {
    #[serde(flatten)]
    usage: DiskUsage,
    /// "delete" (files go), "ollama" (removed through Ollama), "forget"
    /// (an imported file: only removed from the list).
    action: String,
    files: Vec<String>,
}

#[tauri::command]
async fn delete_preview(st: State<'_, AppState>, name: String) -> CmdResult<DeletePreview> {
    if st.basalt() {
        return Err("basalt models are configured in the basalt server; remove them there".into());
    }
    if st.llama() {
        let s = st.settings();
        let all = backend::local_models(&s);
        let m = all.iter().find(|m| m.id == name).ok_or("model not found")?;
        let manifests = (m.source == "ollama").then(|| ollama_manifests(&s)).flatten();
        let usage = llama_disk(manifests.as_ref(), m, &all);
        let mut files: Vec<String> = m.parts.iter().map(|p| p.display().to_string()).collect();
        if m.source == "kestrel" && usage.freed_bytes > m.size {
            files.extend(m.mmproj.iter().map(|p| p.display().to_string()));
        }
        let action = match m.source.as_str() {
            "kestrel" => "delete",
            "ollama" => "ollama",
            _ => "forget",
        };
        return Ok(DeletePreview { usage, action: action.into(), files });
    }
    let show = st.ollama().show(&name, false).await.map_err(err)?;
    let dir = show.weights_path().and_then(|p| disk::models_dir_from_blob(&p)).ok_or("can't find the model store")?;
    Ok(DeletePreview { usage: disk::usage(&dir, &name).map_err(err)?, action: "ollama".into(), files: vec![] })
}

#[tauri::command]
async fn delete_model(st: State<'_, AppState>, name: String) -> CmdResult<()> {
    if st.basalt() {
        return Err("basalt models are configured in the basalt server; remove them there".into());
    }
    if st.llama() {
        st.engine.llama.mgr.unload(&name).await;
        let mut s = st.settings();
        let all = backend::local_models(&s);
        let m = all.iter().find(|m| m.id == name).ok_or("model not found")?.clone();
        match m.source.as_str() {
            "kestrel" => {
                let usage = llama_disk(None, &m, &all); // "kestrel": no manifests needed
                let root = backend::models_dir(&s);
                for p in &m.parts {
                    std::fs::remove_file(p).map_err(|e| format!("{}: {e}", p.display()))?;
                    let mut side = p.as_os_str().to_owned();
                    side.push(".params.json");
                    let _ = std::fs::remove_file(PathBuf::from(side));
                }
                if usage.freed_bytes > m.size {
                    if let Some(mm) = &m.mmproj {
                        let _ = std::fs::remove_file(mm);
                    }
                }
                // Remove folders left empty, up to the models dir.
                let mut dir = m.path.parent().map(|p| p.to_path_buf());
                while let Some(d) = dir {
                    if d == root || !d.starts_with(&root) || std::fs::remove_dir(&d).is_err() {
                        break;
                    }
                    dir = d.parent().map(|p| p.to_path_buf());
                }
            }
            "ollama" => {
                let o = st.ollama();
                let oname = name.trim_start_matches("ollama/");
                o.delete(oname).await.map_err(|e| format!("this model lives in Ollama's store; deleting it needs Ollama running ({e})"))?;
            }
            _ => {
                s.imported_files.retain(|f| PathBuf::from(f) != m.path);
                st.store.set_setting("app", &s).map_err(err)?;
            }
        }
        let _ = st.store.delete_model_settings(&name);
        st.headers.lock().unwrap().remove(&m.path);
        return Ok(());
    }
    let o = st.ollama();
    let _ = o.unload(&name).await;
    o.delete(&name).await.map_err(err)?;
    let _ = st.store.delete_model_settings(&name);
    st.geometry.lock().unwrap().remove(&name);
    Ok(())
}

/// Add a GGUF file by path (used in place).
#[tauri::command]
fn import_gguf(st: State<AppState>, path: String) -> CmdResult<String> {
    let m = kestrel_core::library::import_file(std::path::Path::new(path.trim())).map_err(|e| format!("{e:#}"))?;
    let mut s = st.settings();
    let p = m.path.display().to_string();
    if !s.imported_files.contains(&p) {
        s.imported_files.push(p);
        st.store.set_setting("app", &s).map_err(err)?;
    }
    Ok(m.id)
}

/// The last lines a model's llama-server printed.
#[tauri::command(async)]
fn server_log(st: State<AppState>, name: String) -> Vec<String> {
    if st.basalt() {
        // Kestrel's basalt server (one for every pack); its engine log is in ~/.cache/basalt.
        return st.engine.basalt_srv.log_tail(400);
    }
    st.engine.llama.mgr.get(&name).map(|s| s.log_tail(400)).unwrap_or_default()
}

/// Kestrel's own basalt: runtime found, server state, packs found.
#[tauri::command(async)]
fn basalt_status(st: State<AppState>) -> kestrel_core::basalt_server::Status {
    st.engine.basalt_srv.status(&st.settings())
}

/// Stop Kestrel's basalt server (it starts again on the next use).
#[tauri::command]
async fn basalt_stop(st: State<'_, AppState>) -> CmdResult<()> {
    st.engine.stop_basalt().await;
    Ok(())
}

/// "Answer now": end the model's thinking in the running reply (llama.cpp, basalt).
#[tauri::command]
async fn answer_now(st: State<'_, AppState>, chat_id: i64) -> CmdResult<()> {
    let chat = st.store.chat(chat_id).map_err(err)?.ok_or("no such chat")?;
    if st.basalt() {
        let s = st.settings();
        let client = st.engine.basalt_running(&s).ok_or("basalt isn't running")?;
        let id = client.completion_of(&chat.model).ok_or("nothing is generating")?;
        client.end_reasoning(&id).await.map_err(|e| format!("{e:#}"))?;
        return Ok(());
    }
    let server = st.engine.llama.mgr.get(&chat.model).ok_or("the model isn't running")?;
    let id = server.completion.lock().unwrap().clone().ok_or("nothing is generating")?;
    server.end_reasoning(&id).await.map_err(|e| format!("{e:#}"))
}

#[derive(Serialize)]
struct BackendStatus {
    backend: String,
    server: Option<String>,
    version: String,
    fit_tool: Option<String>,
    gpu_libs: Option<String>,
    /// Resolved compute backend (cuda, vulkan, ..., cpu) and the devices used.
    compute: String,
    devices: Vec<kestrel_core::runtime::Device>,
    runtime_label: Option<String>,
    /// Why no runtime could be chosen.
    runtime_error: Option<String>,
    models_dir: String,
    ollama_store: Option<String>,
    ollama: Option<String>,
    /// Basalt `/health` summary (None = not the basalt backend or unreachable).
    basalt: Option<Value>,
}

#[tauri::command]
async fn backend_status(st: State<'_, AppState>) -> CmdResult<BackendStatus> {
    let s = st.settings();
    let sel = kestrel_core::runtime::select(&s).await;
    let rt = sel.as_ref().ok().map(|x| &x.runtime);
    let basalt = if s.backend == backend::BASALT {
        match st.engine.basalt_running(&s) {
            // Kestrel's own server starts on first use, not to show a status.
            None => Some(json!({"status": "stopped", "error": st.engine.basalt_srv.last_error()})),
            Some(client) => match client.health().await {
            Ok(Some(h)) => Some(json!({
                "status": h.status,
                "loaded": h.loaded,
                "loading": h.loading,
                "model": h.model,
                "max_context": h.max_context,
            })),
            Ok(None) => Some(json!({"status": "starting"})),
            Err(e) => Some(json!({"status": "unreachable", "error": format!("{e:#}")})),
            },
        }
    } else {
        None
    };
    Ok(BackendStatus {
        backend: s.backend.clone(),
        fit_tool: rt.and_then(|r| r.fit_tool.as_ref()).map(|p| p.display().to_string()),
        gpu_libs: rt.and_then(|r| r.workdir.clone().or_else(|| llamacpp::backend_dir(&r.server))).map(|p| p.display().to_string()),
        server: rt.map(|r| r.server.display().to_string()),
        version: rt.map(|r| r.version.clone()).unwrap_or_default(),
        compute: sel.as_ref().map(|x| x.compute.clone()).unwrap_or_default(),
        devices: sel.as_ref().map(|x| x.gpus.clone()).unwrap_or_default(),
        runtime_label: rt.map(|r| r.label.clone()),
        runtime_error: sel.as_ref().err().map(|e| format!("{e:#}")),
        models_dir: backend::models_dir(&s).display().to_string(),
        ollama_store: if s.use_ollama_store { kestrel_core::library::default_ollama_store().map(|p| p.display().to_string()) } else { None },
        ollama: st.ollama().version().await.ok(),
        basalt,
    })
}

// ---------- runtimes ----------

#[derive(Serialize)]
struct RuntimesView {
    runtimes: Vec<kestrel_core::runtime::Runtime>,
    /// What loads use now (None with `error` when nothing fits the settings).
    selection: Option<kestrel_core::runtime::Selection>,
    error: Option<String>,
    /// What Auto would pick (same compute setting, no pinned runtime).
    auto: Option<kestrel_core::runtime::Selection>,
    hardware: kestrel_core::runtime::Hardware,
}

/// Every llama.cpp runtime found, probed (`refresh` re-probes), and the current choice.
#[tauri::command]
async fn list_runtimes(st: State<'_, AppState>, refresh: bool) -> CmdResult<RuntimesView> {
    use kestrel_core::runtime;
    let s = st.settings();
    let all = runtime::list(&s, refresh).await;
    let sel = runtime::choose(&s, &all);
    let auto = runtime::choose(&AppSettings { runtime: String::new(), ..s.clone() }, &all).ok();
    Ok(RuntimesView {
        auto,
        error: sel.as_ref().err().map(|e| format!("{e:#}")),
        selection: sel.ok(),
        runtimes: all,
        hardware: runtime::hardware(),
    })
}

/// Official llama.cpp builds that can be installed (asks GitHub).
#[tauri::command]
async fn runtime_offers() -> CmdResult<Vec<kestrel_core::runtime::Offer>> {
    kestrel_core::runtime::offers(&kestrel_core::fetch::client()).await.map_err(|e| format!("{e:#}"))
}

#[derive(Serialize, Clone)]
struct InstallEvent {
    variant: String,
    /// "running" | "done" | "error" | "cancelled"
    state: String,
    done: u64,
    total: u64,
    error: Option<String>,
}

/// Download and install an official build; progress arrives as `runtime-install` events.
#[tauri::command]
async fn install_runtime(app: AppHandle, st: State<'_, AppState>, variant: String) -> CmdResult<()> {
    use kestrel_core::runtime;
    let http = kestrel_core::fetch::client();
    let offer = runtime::offers(&http).await.map_err(|e| format!("{e:#}"))?.into_iter().find(|o| o.variant == variant).ok_or("that build isn't offered")?;
    let cancel = CancellationToken::new();
    {
        let mut g = st.installs.lock().unwrap();
        if g.contains_key(&variant) {
            return Err("already installing".into());
        }
        g.insert(variant.clone(), cancel.clone());
    }
    let emit = {
        let app = app.clone();
        let variant = variant.clone();
        move |state: &str, done: u64, total: u64, error: Option<String>| {
            let ev = InstallEvent { variant: variant.clone(), state: state.into(), done, total, error };
            {
                let st = app.state::<AppState>();
                let mut p = st.install_progress.lock().unwrap();
                if ev.state == "running" { p.insert(variant.clone(), ev.clone()); } else { p.remove(&variant); }
            }
            let _ = app.emit("runtime-install", ev);
        }
    };
    tauri::async_runtime::spawn(async move {
        let last = Arc::new(Mutex::new(std::time::Instant::now() - std::time::Duration::from_secs(1)));
        let e2 = emit.clone();
        let res = runtime::install(&http, &offer, &cancel, move |d, t| {
            let mut l = last.lock().unwrap();
            if l.elapsed().as_millis() >= 150 || d == t {
                *l = std::time::Instant::now();
                e2("running", d, t, None);
            }
        })
        .await;
        match res {
            Ok(_) => emit("done", offer.size, offer.size, None),
            Err(_) if cancel.is_cancelled() => emit("cancelled", 0, offer.size, None),
            Err(e) => emit("error", 0, offer.size, Some(format!("{e:#}"))),
        }
        app.state::<AppState>().installs.lock().unwrap().remove(&offer.variant);
    });
    Ok(())
}

/// Installs in progress, with their last progress.
#[tauri::command]
fn runtime_installs(st: State<AppState>) -> Vec<InstallEvent> {
    st.install_progress.lock().unwrap().values().cloned().collect()
}

#[tauri::command]
fn cancel_runtime_install(st: State<AppState>, variant: String) {
    if let Some(c) = st.installs.lock().unwrap().get(&variant) {
        c.cancel();
    }
}

/// Remove a Kestrel-installed runtime; returns the bytes freed. Unloads models
/// running on it first.
#[tauri::command]
async fn remove_runtime(st: State<'_, AppState>, id: String) -> CmdResult<u64> {
    let path = PathBuf::from(&id);
    for name in st.engine.llama.mgr.loaded_on(&path) {
        st.engine.llama.mgr.unload(&name).await;
    }
    let freed = kestrel_core::runtime::remove(&path).map_err(|e| format!("{e:#}"))?;
    let mut s = st.settings();
    if s.runtime == id {
        s.runtime.clear();
        st.store.set_setting("app", &s).map_err(err)?;
    }
    Ok(freed)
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
    /// The chat's mode as it applies now (its own, or the default).
    mode: String,
    /// Older messages the model sees only as this summary.
    compaction: Option<Compaction>,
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
        mode: st.engine.chat_mode_id(id).map_err(err)?,
        compaction: st.store.compaction(id).map_err(err)?,
        chat,
    })
}

// ---------- harness ----------

#[tauri::command]
fn harness_modes(st: State<AppState>) -> CmdResult<Vec<ModeView>> {
    Ok(harness::modes(&st.engine.app_settings().map_err(err)?.harness))
}

#[tauri::command]
fn builtin_modes() -> Vec<ModeConfig> {
    harness::builtin_modes()
}

#[derive(serde::Serialize)]
struct PentestData {
    findings: Vec<kestrel_core::pentest::Finding>,
    hosts: Vec<kestrel_core::pentest::Host>,
}

#[tauri::command]
fn pentest_data(st: State<AppState>, chat_id: i64) -> CmdResult<PentestData> {
    Ok(PentestData {
        findings: st.store.findings(chat_id).map_err(err)?,
        hosts: st.store.hosts(chat_id).map_err(err)?,
    })
}

#[tauri::command]
fn delete_finding(st: State<AppState>, id: i64) -> CmdResult<()> {
    st.store.delete_finding(id).map_err(err)
}

#[tauri::command]
fn clear_pentest(st: State<AppState>, chat_id: i64) -> CmdResult<()> {
    st.store.clear_findings(chat_id).map_err(err)?;
    st.store.clear_hosts(chat_id).map_err(err)
}

/// Register + enable the bundled recon MCP server (self-exec of this binary),
/// listing only the tools whose CLIs are installed. Called when a chat enters
/// pentest mode, and from the "re-detect tools" button. The server's tools are
/// only offered to the model in pentest mode (the engine filters them).
#[tauri::command]
async fn setup_pentest_tools(st: State<'_, AppState>) -> CmdResult<Value> {
    use kestrel_core::mcp::{Conn, McpServerConfig};
    let exe = std::env::current_exe().map_err(err)?.display().to_string();
    let cfg = McpServerConfig {
        name: kestrel_core::pentest::RECON_SERVER.to_string(),
        enabled: true,
        transport: "stdio".into(),
        command: exe.clone(),
        args: vec!["--recon-mcp".into()],
        approval: "read_only".into(), // read-only recon auto; intrusive tools ask
        ..Default::default()
    };
    let home = dirs::home_dir().unwrap_or_default();
    match Conn::connect(&cfg, &home).await {
        Ok(c) => {
            let tools = c.tools.clone();
            let mut s = st.engine.app_settings().map_err(err)?;
            match s.mcp_servers.iter_mut().find(|m| m.name == cfg.name) {
                Some(existing) => *existing = cfg.clone(),
                None => s.mcp_servers.push(cfg.clone()),
            }
            st.store.set_setting("app", &s).map_err(err)?;
            st.engine.mcp.sync(&s.mcp_servers, &home).await;
            Ok(json!({"binary": exe, "server": cfg.name, "tools": tools, "enabled": tools.len(), "error": Value::Null}))
        }
        Err(e) => Ok(json!({"binary": exe, "server": cfg.name, "tools": [], "enabled": 0, "error": format!("{e:#}")})),
    }
}

#[tauri::command]
fn default_base_prompt() -> String {
    harness::prompts::BASE.to_string()
}

#[tauri::command]
async fn preview_system_prompt(st: State<'_, AppState>, chat_id: i64) -> CmdResult<PromptPreview> {
    st.engine.preview_prompt(chat_id).await.map_err(err)
}

#[tauri::command]
async fn chat_context(st: State<'_, AppState>, chat_id: i64) -> CmdResult<ContextInfo> {
    st.engine.context_info(chat_id).await.map_err(err)
}

#[tauri::command]
async fn compact_chat(st: State<'_, AppState>, chat_id: i64) -> CmdResult<Compaction> {
    if st.running.lock().unwrap().contains_key(&chat_id) {
        return Err("stop the running reply first".into());
    }
    st.engine.compact_chat(chat_id).await.map_err(err)
}

#[tauri::command]
fn clear_compaction(st: State<AppState>, chat_id: i64) -> CmdResult<()> {
    st.store.clear_compaction(chat_id).map_err(err)
}

#[tauri::command]
fn check_workspace(st: State<AppState>, path: String) -> CmdResult<WorkspaceCheck> {
    let s = st.engine.app_settings().map_err(err)?;
    let policy = kestrel_core::tools::policy::Policy::new(&s.policy).map_err(err)?;
    Ok(harness::check_workspace(&policy, &path))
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

/// Delete several chats (the chat list's select mode). Stops their replies first.
#[tauri::command]
fn delete_chats(st: State<AppState>, ids: Vec<i64>) -> CmdResult<usize> {
    let mut n = 0;
    for id in ids {
        if let Some(t) = st.running.lock().unwrap().remove(&id) {
            t.cancel();
        }
        st.store.delete_chat(id).map_err(err)?;
        n += 1;
    }
    Ok(n)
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
fn pin_note(st: State<AppState>, id: i64, pinned: bool) -> CmdResult<()> {
    st.store.set_note_pinned(id, pinned).map_err(err)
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

#[tauri::command]
fn hf_token_status() -> kestrel_core::hf_auth::Status {
    kestrel_core::hf_auth::status()
}

/// Run a token operation (Argon2 takes ~0.35 s) off the async runtime, then zero the passphrase.
async fn hf_blocking(passphrase: Option<String>, f: impl FnOnce(Option<&str>) -> anyhow::Result<()> + Send + 'static) -> CmdResult<()> {
    tokio::task::spawn_blocking(move || {
        let r = f(passphrase.as_deref());
        if let Some(p) = passphrase {
            kestrel_core::hf_auth::wipe(p);
        }
        r
    })
    .await
    .map_err(err)?
    .map_err(err)
}

/// Check the token with Hugging Face, then save it (encrypted when a passphrase
/// is given). Returns the account name.
#[tauri::command]
async fn set_hf_token(token: String, passphrase: Option<String>) -> CmdResult<String> {
    use kestrel_core::hf_auth;
    let t = hf_auth::validate(&token).map_err(err)?;
    hf_auth::wipe(token);
    let user = hf_auth::whoami(&kestrel_core::fetch::client(), &t).await.map_err(err)?;
    hf_blocking(passphrase, move |p| hf_auth::save(&t, p)).await?;
    Ok(user)
}

#[tauri::command]
async fn unlock_hf_token(passphrase: String) -> CmdResult<()> {
    hf_blocking(Some(passphrase), |p| kestrel_core::hf_auth::unlock(p.unwrap_or_default())).await
}

#[tauri::command]
fn lock_hf_token() {
    kestrel_core::hf_auth::lock()
}

/// Add, change or (with None) remove the saved token's passphrase.
#[tauri::command]
async fn set_hf_passphrase(passphrase: Option<String>) -> CmdResult<()> {
    hf_blocking(passphrase, kestrel_core::hf_auth::set_passphrase).await
}

#[tauri::command]
fn clear_hf_token() -> CmdResult<()> {
    kestrel_core::hf_auth::clear().map_err(err)
}

// async: Downloads::start spawns onto the Tokio runtime, which sync commands
// (run on the GTK main thread) don't have.
#[tauri::command]
async fn start_download(st: State<'_, AppState>, name: String) -> CmdResult<()> {
    let s = st.settings();
    // Ollama pulls through its own API; llama.cpp and basalt download GGUFs directly.
    let source = if s.backend == backend::OLLAMA { Source::Ollama(st.ollama()) } else { Source::Direct { models_dir: backend::models_dir(&s) } };
    st.downloads.start(source, name);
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

#[tauri::command(async)]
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
    Some(json!({
        "name": name,
        "data_dir": std::env::var("KESTREL_DATA_DIR").unwrap_or_default(),
        "backend": std::env::var("KESTREL_AUTOTEST_BACKEND").unwrap_or_default(),
    }))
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

// ---- web search and MCP servers ----

#[tauri::command]
async fn web_status(st: State<'_, AppState>) -> CmdResult<Value> {
    let s = st.settings();
    let search = st.engine.web.get(&s.web).map_err(err)?;
    Ok(json!({"benched": search.benched(), "engines": kestrel_search::engines::names()}))
}

#[tauri::command]
async fn web_unbench(st: State<'_, AppState>, engine: Option<String>) -> CmdResult<()> {
    let s = st.settings();
    st.engine.web.get(&s.web).map_err(err)?.unbench(engine.as_deref());
    Ok(())
}

#[tauri::command]
async fn web_test_proxy(proxy: String) -> CmdResult<Value> {
    let (status, ms) = kestrel_search::net::test_proxy(proxy.trim()).await.map_err(err)?;
    Ok(json!({"status": status, "ms": ms}))
}

/// Where the standalone kestrel-search binary is, for using it from other apps.
#[tauri::command]
fn web_mcp_binary() -> Option<String> {
    let mut cands = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        cands.push(dir.join("kestrel-search"));
    }
    if let Some(h) = dirs::home_dir() {
        cands.push(h.join(".local/bin/kestrel-search"));
    }
    cands.push("/usr/bin/kestrel-search".into());
    cands.into_iter().find(|p| p.is_file()).map(|p| p.display().to_string())
}

#[tauri::command]
async fn mcp_status(st: State<'_, AppState>, connect: bool) -> CmdResult<Vec<kestrel_core::mcp::ServerStatus>> {
    let s = st.settings();
    if connect {
        st.engine.mcp.sync(&s.mcp_servers, &dirs::home_dir().unwrap_or_default()).await;
    }
    Ok(st.engine.mcp.status(&s.mcp_servers).await)
}

/// Connect to a server config (saved or not) once and list its tools.
#[tauri::command]
async fn mcp_test(server: kestrel_core::mcp::McpServerConfig) -> CmdResult<Value> {
    let c = kestrel_core::mcp::Conn::connect(&server, &dirs::home_dir().unwrap_or_default()).await.map_err(err)?;
    Ok(json!({"server_info": c.server_info, "tools": c.tools, "log": c.log()}))
}

#[tauri::command]
async fn mcp_reconnect(st: State<'_, AppState>, name: String) -> CmdResult<()> {
    st.engine.mcp.reset(&name).await;
    Ok(())
}

/// Whether the app window may navigate to `url`: only the app itself. A link in
/// model output (or anything it renders) must never turn the window into
/// someone else's page. Links with target=_blank stay inert: no new-window
/// handler is set, so those requests are denied.
fn is_app_url(url: &tauri::Url) -> bool {
    let host = url.host_str();
    match url.scheme() {
        "tauri" => host == Some("localhost"),
        "http" | "https" if host == Some("tauri.localhost") => true,
        // tauri.conf.json devUrl, for `tauri dev` only.
        "http" => cfg!(debug_assertions) && host == Some("127.0.0.1") && url.port() == Some(5173),
        _ => false,
    }
}

fn main() {
    // Self-exec as the bundled recon MCP server (pentest mode spawns the main
    // binary with this flag; see setup_pentest_tools). Must run before Tauri.
    if std::env::args().any(|a| a == "--recon-mcp") {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("tokio runtime");
        let _ = rt.block_on(kestrel_recon::mcp::serve_stdio());
        return;
    }
    let data = match (autotest_name(), std::env::var("KESTREL_DATA_DIR")) {
        (Some(_), Ok(dir)) => std::path::PathBuf::from(dir),
        _ => dirs::data_dir().expect("no data dir").join("kestrel"),
    };
    kestrel_core::hf_auth::set_data_dir(&data);
    let store = Arc::new(Store::open(&data.join("kestrel.db")).expect("opening database"));
    tauri::Builder::default()
        .plugin(tauri::plugin::Builder::<tauri::Wry>::new("nav-guard").on_navigation(|_, url| is_app_url(url)).build())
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
                headers: Default::default(),
                installs: Default::default(),
                install_progress: Default::default(),
            });
            // Unload llama.cpp models idle longer than "keep loaded", and notice
            // servers that died.
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(15)).await;
                    let st = handle.state::<AppState>();
                    let keep = llamacpp::parse_keep(&st.settings().keep_alive).unwrap_or(std::time::Duration::MAX);
                    let gone = st.engine.llama.mgr.reap(keep).await;
                    if !gone.is_empty() {
                        let _ = handle.emit("models_changed", json!({"unloaded": gone}));
                    }
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_settings, save_settings, default_denylist,
            list_models, model_info, save_model_settings, memory_plan, load_model, unload_model,
            running_models, delete_preview, delete_model, import_gguf, server_log,
            answer_now, backend_status, basalt_status, basalt_stop,
            list_presets, save_preset, delete_preset,
            list_chats, create_chat, get_chat, update_chat, delete_chat, delete_chats,
            send_message, rewind_and_send, stop_reply, resolve_approval,
            list_notes, save_note, pin_note, delete_note, list_audit,
            harness_modes, builtin_modes, default_base_prompt, preview_system_prompt, chat_context,
            pentest_data, delete_finding, clear_pentest, setup_pentest_tools,
            compact_chat, clear_compaction, check_workspace,
            search_library, library_tags, search_hf, hf_quants, hf_token_status, set_hf_token, unlock_hf_token, lock_hf_token, set_hf_passphrase, clear_hf_token,
            list_runtimes, runtime_offers, install_runtime, cancel_runtime_install, runtime_installs, remove_runtime,
            start_download, pause_download, forget_download, list_downloads,
            web_status, web_unbench, web_test_proxy, web_mcp_binary, mcp_status, mcp_test, mcp_reconnect,
            system_snapshot, ollama_status, autotest_scenario, autotest_report, autotest_finish,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Kestrel");
}
