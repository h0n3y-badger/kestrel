//! The inference backend a chat runs on: llama.cpp (default), Ollama, or a
//! running basalt server. All produce the same chunk stream, so the engine's
//! safeguards are shared.

use crate::basalt::Basalt;
use crate::gguf;
use crate::library::{self, LocalModel};
use crate::llamacpp::{self, LoadSpec, Manager, Server};
use crate::ollama::{ChatChunk, ChatRequest, ChunkStream, Ollama};
use crate::settings::{AppSettings, ModelSettings};
use anyhow::{Context, Result};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::Arc;

pub const LLAMACPP: &str = "llamacpp";
pub const OLLAMA: &str = "ollama";
pub const BASALT: &str = "basalt";

/// Where Kestrel keeps downloaded models.
pub fn models_dir(s: &AppSettings) -> PathBuf {
    if !s.models_dir.trim().is_empty() {
        return PathBuf::from(crate::tools::policy::expand_home(s.models_dir.trim(), &dirs::home_dir().unwrap_or_default()));
    }
    dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("kestrel/models")
}

/// Every model the llama.cpp backend can run.
pub fn local_models(s: &AppSettings) -> Vec<LocalModel> {
    let mut v = library::scan_kestrel_dir(&models_dir(s));
    if s.use_ollama_store {
        let store = if s.ollama_store.trim().is_empty() { library::default_ollama_store() } else { Some(PathBuf::from(s.ollama_store.trim())) };
        if let Some(st) = store {
            v.extend(library::scan_ollama_store(&st));
        }
    }
    for p in &s.imported_files {
        if let Ok(m) = library::import_file(std::path::Path::new(p)) {
            v.push(m);
        }
    }
    v
}

pub fn find_model(s: &AppSettings, id: &str) -> Result<LocalModel> {
    local_models(s).into_iter().find(|m| m.id == id).with_context(|| format!("model {id} not found"))
}

/// The runtime (llama-server install) and devices to use, from Settings.
pub async fn selection(s: &AppSettings) -> Result<crate::runtime::Selection> {
    crate::runtime::select(s).await
}

/// Context used on CPU when it's left on Auto: with no GPU, llama.cpp's fit
/// would keep the model's full trained context (up to 1M tokens) in RAM.
pub const CPU_AUTO_CTX: u64 = 16384;

/// Apply the runtime/device choice to a load spec.
pub fn with_selection(mut spec: LoadSpec, sel: &crate::runtime::Selection) -> LoadSpec {
    spec.device = sel.device_arg.clone();
    spec.workdir = sel.runtime.workdir.clone();
    // GPU backends present but not chosen are hidden, so they don't even
    // create a context (a CUDA context alone holds about 230 MB of VRAM).
    spec.env.clear();
    let used: Vec<&str> = sel.gpus.iter().map(|d| d.backend.as_str()).collect();
    for (kind, vars) in [("cuda", &["CUDA_VISIBLE_DEVICES"][..]), ("rocm", &["HIP_VISIBLE_DEVICES", "ROCR_VISIBLE_DEVICES"][..])] {
        if sel.runtime.devices.iter().any(|d| d.backend == kind) && !used.contains(&kind) {
            spec.env.extend(vars.iter().map(|v| (v.to_string(), String::new())));
        }
    }
    if sel.compute == "cpu" {
        spec.n_gpu_layers = Some(0);
        spec.n_cpu_moe = None;
        spec.ctx = spec.ctx.or(Some(CPU_AUTO_CTX));
    }
    spec
}

/// The load spec for a model from its settings.
pub fn load_spec(s: &AppSettings, ms: &ModelSettings, m: &LocalModel) -> LoadSpec {
    LoadSpec {
        model: m.path.clone(),
        mmproj: m.mmproj.clone().filter(|_| ms.use_mmproj.unwrap_or(false)),
        ctx: ms.num_ctx,
        n_gpu_layers: ms.num_gpu,
        n_cpu_moe: ms.num_cpu_moe,
        batch: ms.num_batch,
        ubatch: ms.num_ubatch,
        kv_type: ms.kv_type.clone().or_else(|| Some(s.kv_type.clone())).filter(|t| !t.is_empty()),
        flash_attn: ms.flash_attn.clone(),
        spec_ngram: ms.spec_ngram.unwrap_or(s.spec_ngram),
        mlock: ms.mlock.unwrap_or(false),
        threads: None,
        fit_target_mib: s.vram_headroom_mib,
        fit_ctx_min: s.fit_ctx_min,
        embedding: false,
        chat_template: missing_template_fallback(m),
        extra_args: ms.extra_args.as_deref().map(shell_words).unwrap_or_default(),
        // Set by with_selection.
        device: None,
        workdir: None,
        env: Vec::new(),
    }
}

/// A bundled template when the GGUF has none but its architecture needs one.
fn missing_template_fallback(m: &LocalModel) -> Option<String> {
    let g = gguf::read_cached(&m.path).ok()?;
    if !g.chat_template().is_empty() {
        return None;
    }
    llamacpp::fallback_template(g.arch()).map(str::to_string)
}

fn shell_words(s: &str) -> Vec<String> {
    s.split_whitespace().map(str::to_string).collect()
}

/// What the model's chat template supports ("tools", "thinking").
pub fn llama_capabilities(m: &LocalModel) -> Vec<String> {
    let Ok(g) = gguf::read_cached(&m.path) else { return Vec::new() };
    let t = Some(g.chat_template()).filter(|t| !t.is_empty()).or_else(|| llamacpp::fallback_template(g.arch())).unwrap_or("");
    g.capabilities_with(t)
}

pub struct LlamaCpp {
    pub mgr: Arc<Manager>,
}

impl LlamaCpp {
    /// The running server for `id`, starting it with the model's settings.
    pub async fn server(&self, s: &AppSettings, id: &str, ms: &ModelSettings) -> Result<Arc<Server>> {
        let m = find_model(s, id)?;
        let sel = selection(s).await?;
        let spec = with_selection(load_spec(s, ms, &m), &sel);
        self.mgr.ensure(&sel.runtime.server, id, &spec, s.max_loaded_models).await
    }

    pub async fn embed_server(&self, s: &AppSettings, id: &str) -> Result<Arc<Server>> {
        let m = find_model(s, id)?;
        let spec = LoadSpec {
            model: m.path.clone(),
            n_gpu_layers: Some(0), // small; keep the GPU for the chat model
            ctx: Some(2048),
            batch: Some(2048),
            ubatch: Some(2048),
            embedding: true,
            fit_target_mib: s.vram_headroom_mib,
            fit_ctx_min: 512,
            ..Default::default()
        };
        let sel = selection(s).await?;
        let spec = with_selection(spec, &sel);
        self.mgr.ensure(&sel.runtime.server, &format!("embed:{id}"), &spec, usize::MAX).await
    }
}

// ---------- memory plan (shown before loading) ----------

#[derive(Debug, Clone, Serialize, Default)]
pub struct Parts {
    pub weights: u64,
    pub kv: u64,
    pub compute: u64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct MemoryPlan {
    /// "llama-fit-params" (llama.cpp's own dry run) or "estimate".
    pub source: String,
    pub ctx: u64,
    pub ctx_auto: bool,
    pub ctx_train: u64,
    pub gpu_layers: i64,
    pub gpu_layers_auto: bool,
    pub layers_total: usize,
    pub is_moe: bool,
    /// MoE layers whose experts sit in system RAM.
    pub expert_layers_on_cpu: u64,
    pub vram_bytes: u64,
    pub ram_bytes: u64,
    pub vram: Parts,
    pub ram: Parts,
    pub vram_available: u64,
    pub ram_available: u64,
    pub gpu_total: u64,
    pub gpu_name: String,
    /// "gpu" (all on the GPU) | "split" (GPU + RAM) | "cpu" (no GPU) | "too_big"
    pub verdict: String,
    pub summary: String,
    pub kv_type: String,
    pub command_line: String,
    pub warnings: Vec<String>,
    pub elapsed_ms: u64,
}

pub struct PlanInputs<'a> {
    pub settings: &'a AppSettings,
    pub model_settings: &'a ModelSettings,
    pub model: &'a LocalModel,
    pub geometry: &'a crate::vram::Geometry,
    /// VRAM free for this model (incl. what it holds now, minus headroom), bytes.
    pub vram_free: u64,
    pub gpu_total: u64,
    pub gpu_name: String,
    /// RAM free for this model (incl. what it holds now), bytes.
    pub ram_free: u64,
    /// Use llama.cpp's dry run (only meaningful when the model isn't loaded:
    /// it measures free memory itself).
    pub use_fit_tool: bool,
}

fn gb(b: u64) -> String {
    format!("{:.1} GB", b as f64 / 1e9)
}

pub async fn memory_plan(mut p: PlanInputs<'_>) -> Result<MemoryPlan> {
    let s = p.settings;
    let ms = p.model_settings;
    let sel = selection(s).await.ok();
    if let Some(sel) = &sel {
        if sel.compute == "cpu" {
            // CPU only: plan as if there were no GPU.
            (p.gpu_total, p.vram_free) = (0, 0);
            p.gpu_name.clear();
        } else if p.gpu_total == 0 && !sel.gpus.is_empty() {
            // No live counters for this GPU (e.g. Intel): use what llama.cpp reported.
            const MIB: u64 = 1 << 20;
            p.gpu_total = sel.gpus.iter().map(|d| d.total_mib).sum::<u64>() * MIB;
            p.vram_free = (sel.gpus.iter().map(|d| d.free_mib).sum::<u64>() * MIB).saturating_sub(s.vram_headroom_mib * MIB);
            p.gpu_name = sel.gpus[0].description.clone();
        }
    }
    let spec = match &sel {
        Some(sel) => with_selection(load_spec(s, ms, p.model), sel),
        None => load_spec(s, ms, p.model),
    };
    let g = p.geometry;
    let kv_type = spec.kv_type.clone().unwrap_or_else(|| "f16".into());
    let bin = sel.as_ref().map(|x| x.runtime.server.clone());
    let mut plan = MemoryPlan {
        ctx_auto: ms.num_ctx.is_none(),
        ctx_train: g.ctx_train,
        gpu_layers_auto: ms.num_gpu.is_none(),
        layers_total: g.n_layer + 1,
        is_moe: g.expert_bytes.iter().any(|b| *b > 0),
        vram_available: p.vram_free,
        ram_available: p.ram_free,
        gpu_total: p.gpu_total,
        gpu_name: p.gpu_name.clone(),
        kv_type: kv_type.clone(),
        command_line: bin.as_deref().map(|b| spec.command_line(b)).unwrap_or_default(),
        ..Default::default()
    };
    let fit_tool = sel.as_ref().and_then(|x| x.runtime.fit_tool.clone()).filter(|_| p.use_fit_tool && p.gpu_total > 0);
    let mut done = false;
    if let Some(tool) = fit_tool {
        match llamacpp::fit_plan(&tool, &spec).await {
            Ok(f) => {
                plan.source = "llama-fit-params".into();
                plan.ctx = f.ctx;
                // llama-fit-params prints -1 for "all layers".
                plan.gpu_layers = if f.n_gpu_layers < 0 { plan.layers_total as i64 } else { f.n_gpu_layers.min(plan.layers_total as i64) };
                plan.expert_layers_on_cpu = f.expert_layers_on_cpu as u64;
                for d in &f.gpus {
                    plan.vram.weights += d.model;
                    plan.vram.kv += d.context;
                    plan.vram.compute += d.compute;
                }
                plan.ram = Parts { weights: f.host.model, kv: f.host.context, compute: f.host.compute };
                plan.elapsed_ms = f.elapsed_ms;
                done = true;
            }
            Err(e) => plan.warnings.push(format!("llama-fit-params failed, using Kestrel's estimate: {e:#}")),
        }
    }
    if !done {
        let corr = ms.vram_correction.unwrap_or(1.0);
        let budget = if p.gpu_total == 0 { 0 } else { p.vram_free.saturating_sub(crate::vram::RUNTIME_OVERHEAD) };
        let f = crate::vram::simulate_fit(g, &kv_type, spec.ubatch.unwrap_or(512), spec.ctx, spec.n_gpu_layers, spec.n_cpu_moe, s.fit_ctx_min, budget, corr);
        let e = &f.estimate;
        plan.source = "estimate".into();
        plan.ctx = f.ctx;
        plan.gpu_layers = f.num_gpu.min(plan.layers_total as i64);
        plan.expert_layers_on_cpu = f.num_cpu_moe;
        plan.vram = Parts { weights: e.weights_gpu, kv: e.kv_gpu, compute: e.compute_gpu };
        plan.ram = Parts { weights: e.weights_cpu, kv: e.kv_cpu, compute: 0 };
        if p.gpu_total > 0 && e.gpu_bytes > 0 {
            plan.vram.compute += crate::vram::RUNTIME_OVERHEAD;
        }
    }
    plan.vram_bytes = plan.vram.weights + plan.vram.kv + plan.vram.compute;
    plan.ram_bytes = plan.ram.weights + plan.ram.kv + plan.ram.compute;
    let all_gpu = plan.gpu_layers >= plan.layers_total as i64 && plan.expert_layers_on_cpu == 0;
    // Token embeddings always stay in RAM (small); "on the GPU" ignores them.
    let ram_beyond_embd = plan.ram_bytes.saturating_sub(g.token_embd_bytes + (64 << 20));
    plan.verdict = if p.gpu_total == 0 {
        if plan.ram_bytes <= p.ram_free { "cpu" } else { "too_big" }
    } else if plan.vram_bytes > p.vram_free + (256 << 20) || plan.ram_bytes > p.ram_free {
        "too_big"
    } else if all_gpu && ram_beyond_embd < (256 << 20) {
        "gpu"
    } else {
        "split"
    }
    .into();
    plan.summary = match plan.verdict.as_str() {
        "gpu" => format!("Fits on the GPU: {} VRAM at {} context.", gb(plan.vram_bytes), plan.ctx),
        "split" if plan.expert_layers_on_cpu > 0 => format!(
            "Split: attention and {} on the GPU ({} VRAM), experts of {} layers in RAM ({}). Expert offload is the fastest way to split a MoE model.",
            if plan.gpu_layers >= plan.layers_total as i64 { "all layers".to_string() } else { format!("{} of {} layers", plan.gpu_layers, plan.layers_total) },
            gb(plan.vram_bytes),
            plan.expert_layers_on_cpu,
            gb(plan.ram_bytes)
        ),
        "split" => format!(
            "Split: {} of {} layers on the GPU ({} VRAM), the rest in RAM ({}). Expect slower generation than all-GPU.",
            plan.gpu_layers,
            plan.layers_total,
            gb(plan.vram_bytes),
            gb(plan.ram_bytes)
        ),
        "cpu" => format!("No GPU: runs from RAM ({}).", gb(plan.ram_bytes)),
        _ => format!(
            "Too big: needs {} VRAM + {} RAM, but only {} VRAM and {} RAM are free. Lower the context, use a smaller quant, or close other GPU apps.",
            gb(plan.vram_bytes),
            gb(plan.ram_bytes),
            gb(p.vram_free),
            gb(p.ram_free)
        ),
    };
    if plan.ctx_auto && g.ctx_train > 0 && plan.ctx < g.ctx_train {
        // The dry run is slightly conservative on some models (gpt-oss: 33k
        // previewed, 46k chosen at load); the server never picks less.
        let at_least = if plan.source == "llama-fit-params" { "at least " } else { "about " };
        plan.warnings.push(format!(
            "Auto context: {at_least}{} of the model's {} tokens fit on the GPU; llama.cpp settles the exact size at load.",
            plan.ctx, g.ctx_train
        ));
    }
    if !plan.gpu_layers_auto && plan.verdict == "too_big" {
        plan.warnings.push("GPU layers is set by hand, so llama.cpp won't rebalance; set it back to Auto.".into());
    }
    Ok(plan)
}

/// One chat's view of the backend.
pub enum Chat {
    Ollama(Ollama),
    Llama(Arc<Server>),
    Basalt(Arc<Basalt>),
}

impl Chat {
    pub async fn stream(&self, req: &ChatRequest) -> Result<ChunkStream<ChatChunk>> {
        match self {
            Chat::Ollama(o) => o.chat_stream(req).await,
            Chat::Llama(s) => s.chat_stream(req).await,
            Chat::Basalt(b) => b.chat_stream(req).await,
        }
    }

    /// Ask the model to finish thinking and answer (llama.cpp and basalt).
    pub async fn end_reasoning(&self, completion_id: &str) -> Result<bool> {
        match self {
            Chat::Ollama(_) => Ok(false),
            Chat::Llama(s) => s.end_reasoning(completion_id).await.map(|_| true),
            Chat::Basalt(b) => b.end_reasoning(completion_id).await.map(|_| true),
        }
    }
}

/// Embeddings through whichever backend is active.
pub enum Embedder<'a> {
    Ollama(&'a Ollama),
    Llama { backend: &'a LlamaCpp, settings: &'a AppSettings },
}

impl Embedder<'_> {
    pub async fn embed(&self, model: &str, input: &[String]) -> Result<Vec<Vec<f32>>> {
        match self {
            Embedder::Ollama(o) => o.embed(model, input).await,
            Embedder::Llama { backend, settings } => backend.embed_server(settings, model).await?.embed(input).await,
        }
    }
}
