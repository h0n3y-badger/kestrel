//! VRAM estimate before loading, from the model's tensors and metadata.
//!
//! Mirrors how llama.cpp places a model: the last `num_gpu` repeating layers go to
//! the GPU (plus the output layer once all repeating layers are there), token
//! embeddings stay in host memory, each layer's KV cache lives with the layer, and
//! sliding-window layers only keep `window + ubatch` cells. Ollama's own estimate
//! ignores SWA and the KV type; on gpt-oss at 131k it is 3.4x too high.
//!
//! Calibration (examples/vram_calibrate.rs vs bench/results/ctx.jsonl): dense
//! models within ±1.2% of /api/ps at 4k–40k, f16 and q8_0. For gpt-oss, /api/ps
//! stops tracking the KV growth beyond 16k (it reports 12.74 → 12.80 GB from 4k to
//! 64k) while nvidia-smi grew 1.58 GB and this estimate 1.55 GB, so the estimate
//! is the better number there. Not included: the CUDA/ROCm context itself
//! (~0.3–0.4 GB, see RUNTIME_OVERHEAD).

use crate::ollama::ShowResponse;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Bytes per element for ggml types (block size / elements per block).
/// Driver/runtime context memory per loaded model, not in llama.cpp's buffers.
pub const RUNTIME_OVERHEAD: u64 = 384 * 1024 * 1024;

pub fn type_size(t: &str) -> Option<f64> {
    Some(match t.to_ascii_uppercase().as_str() {
        "F32" => 4.0,
        "F16" | "BF16" => 2.0,
        "Q8_0" => 34.0 / 32.0,
        "Q4_0" | "IQ4_NL" => 18.0 / 32.0,
        "Q4_1" => 20.0 / 32.0,
        "Q5_0" => 22.0 / 32.0,
        "Q5_1" => 24.0 / 32.0,
        "MXFP4" => 17.0 / 32.0,
        "NVFP4" => 36.0 / 64.0,
        "Q2_K" => 84.0 / 256.0,
        "Q3_K" => 110.0 / 256.0,
        "Q4_K" => 144.0 / 256.0,
        "Q5_K" => 176.0 / 256.0,
        "Q6_K" => 210.0 / 256.0,
        "Q8_K" => 292.0 / 256.0,
        "IQ1_S" => 50.0 / 256.0,
        "IQ1_M" => 56.0 / 256.0,
        "IQ2_XXS" => 66.0 / 256.0,
        "IQ2_XS" => 74.0 / 256.0,
        "IQ2_S" => 82.0 / 256.0,
        "IQ3_XXS" => 98.0 / 256.0,
        "IQ3_S" => 110.0 / 256.0,
        "IQ4_XS" => 136.0 / 256.0,
        "TQ1_0" => 54.0 / 256.0,
        "TQ2_0" => 66.0 / 256.0,
        "I8" => 1.0,
        "I16" => 2.0,
        "I32" => 4.0,
        _ => return None,
    })
}

/// Which layers use sliding-window attention, by architecture: `Some(n)` means
/// "n-1 SWA layers then one full layer" (llama.cpp's swa pattern).
fn swa_pattern(arch: &str) -> usize {
    match arch {
        "gemma3" | "gemma3n" => 6,
        "cohere2" | "llama4" => 4,
        _ => 2, // gpt-oss, gemma2 and most others alternate
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Geometry {
    pub arch: String,
    pub n_layer: usize,
    pub layer_bytes: Vec<u64>,
    /// Expert (MoE FFN) bytes per layer, the part `num_cpu_moe` moves to CPU.
    pub expert_bytes: Vec<u64>,
    pub token_embd_bytes: u64,
    pub output_bytes: u64,
    pub n_embd: u64,
    pub n_vocab: u64,
    pub ctx_train: u64,
    /// Per layer: (kv heads, key length, value length).
    pub kv_heads: Vec<(u64, u64, u64)>,
    pub swa_window: u64,
    pub is_swa: Vec<bool>,
}

fn u(v: Option<&Value>) -> Option<u64> {
    v.and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f as u64)))
}

/// Value of a per-layer key that may be a scalar or an array.
fn per_layer(info: &serde_json::Map<String, Value>, key: &str, i: usize) -> Option<u64> {
    match info.get(key)? {
        Value::Array(a) => u(a.get(i)),
        v => u(Some(v)),
    }
}

impl Geometry {
    /// Build from `/api/show` with `verbose: true`.
    pub fn from_show(show: &ShowResponse) -> Option<Self> {
        let tensors = show.tensors.as_ref()?;
        let list = tensors.iter().map(|t| {
            let elems: u64 = t.shape.iter().product::<u64>().max(1);
            (t.name.as_str(), t.shape.clone(), (elems as f64 * type_size(&t.kind).unwrap_or(2.0)) as u64)
        });
        Self::from_parts(&show.model_info, list)
    }

    /// Build from a GGUF header (exact tensor sizes from the file).
    pub fn from_gguf(g: &crate::gguf::Gguf) -> Option<Self> {
        Self::from_parts(&g.meta, g.tensors.iter().map(|t| (t.name.as_str(), t.shape.clone(), t.bytes)))
    }

    fn from_parts<'a>(
        info: &serde_json::Map<String, Value>,
        tensors: impl Iterator<Item = (&'a str, Vec<u64>, u64)>,
    ) -> Option<Self> {
        let arch = info.get("general.architecture")?.as_str()?.to_string();
        let k = |s: &str| format!("{arch}.{s}");
        let n_layer = u(info.get(&k("block_count")))? as usize;
        let n_embd = u(info.get(&k("embedding_length"))).unwrap_or(0);
        let n_head = per_layer(info, &k("attention.head_count"), 0).unwrap_or(1).max(1);
        let mut g = Geometry {
            arch: arch.clone(),
            n_layer,
            layer_bytes: vec![0; n_layer],
            expert_bytes: vec![0; n_layer],
            n_embd,
            ctx_train: u(info.get(&k("context_length"))).unwrap_or(0),
            swa_window: u(info.get(&k("attention.sliding_window"))).unwrap_or(0),
            ..Default::default()
        };
        for i in 0..n_layer {
            let hkv = per_layer(info, &k("attention.head_count_kv"), i).unwrap_or(n_head);
            let kl = per_layer(info, &k("attention.key_length"), i).unwrap_or(n_embd / n_head);
            let vl = per_layer(info, &k("attention.value_length"), i).unwrap_or(kl);
            g.kv_heads.push((hkv, kl, vl));
        }
        let pat = swa_pattern(&arch);
        g.is_swa = (0..n_layer).map(|i| g.swa_window > 0 && (i + 1) % pat != 0).collect();
        let mut has_output = false;
        for (name, shape, bytes) in tensors {
            let t = Named { name, shape };
            if let Some(rest) = t.name.strip_prefix("blk.") {
                let (idx, name) = rest.split_once('.').unwrap_or((rest, ""));
                if let Ok(i) = idx.parse::<usize>() {
                    if i < n_layer {
                        g.layer_bytes[i] += bytes;
                        if name.contains("_exps") {
                            g.expert_bytes[i] += bytes;
                        }
                    }
                }
            } else if t.name.starts_with("token_embd") {
                g.token_embd_bytes += bytes;
                if t.name == "token_embd.weight" {
                    g.n_vocab = t.shape.get(1).copied().unwrap_or(0);
                }
            } else {
                has_output |= t.name == "output.weight";
                g.output_bytes += bytes;
            }
        }
        if !has_output {
            // Tied embeddings: the output layer reuses token_embd, copied to the GPU.
            g.output_bytes += g.token_embd_bytes;
        }
        Some(g)
    }
}

struct Named<'a> {
    name: &'a str,
    shape: Vec<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EstimateInput {
    pub num_ctx: u64,
    /// GPU layers incl. output (llama.cpp counting); None = all.
    pub num_gpu: Option<i64>,
    pub kv_type: String,
    pub num_batch: u64,
    pub num_cpu_moe: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Estimate {
    pub gpu_bytes: u64,
    pub cpu_bytes: u64,
    pub weights_gpu: u64,
    pub weights_cpu: u64,
    pub kv_gpu: u64,
    pub kv_cpu: u64,
    pub compute_gpu: u64,
    pub layers_gpu: usize,
    pub layers_total: usize,
    pub ctx: u64,
}

fn pad256(n: u64) -> u64 {
    n.div_ceil(256) * 256
}

pub fn estimate(g: &Geometry, inp: &EstimateInput, correction: f64) -> Estimate {
    let ctx = if g.ctx_train > 0 { inp.num_ctx.min(g.ctx_train) } else { inp.num_ctx };
    let ctx = pad256(ctx.max(256));
    let ubatch = inp.num_batch.max(1);
    let total_layers = g.n_layer + 1;
    let ngl = match inp.num_gpu {
        None => total_layers,
        Some(n) if n < 0 => total_layers,
        Some(n) => (n as usize).min(total_layers),
    };
    let first_gpu = g.n_layer.saturating_sub(ngl.min(g.n_layer));
    let kv_elem = type_size(&inp.kv_type).unwrap_or(2.0);
    let mut e = Estimate { layers_gpu: ngl, layers_total: total_layers, ctx, ..Default::default() };
    for i in 0..g.n_layer {
        let (hkv, kl, vl) = g.kv_heads[i];
        let cells = if g.is_swa[i] { pad256(g.swa_window + ubatch).min(ctx) } else { ctx };
        let kv = (hkv as f64 * (kl + vl) as f64 * cells as f64 * kv_elem) as u64;
        let mut w = g.layer_bytes[i];
        let on_gpu = i >= first_gpu;
        if on_gpu && i < inp.num_cpu_moe as usize {
            e.weights_cpu += g.expert_bytes[i];
            w -= g.expert_bytes[i];
        }
        if on_gpu {
            e.weights_gpu += w;
            e.kv_gpu += kv;
        } else {
            e.weights_cpu += w;
            e.kv_cpu += kv;
        }
    }
    if ngl > g.n_layer {
        e.weights_gpu += g.output_bytes;
    } else {
        e.weights_cpu += g.output_bytes;
    }
    e.weights_cpu += g.token_embd_bytes;
    if e.weights_gpu > 0 {
        // Compute buffer: activations for one ubatch plus the logits row, calibrated
        // against measured llama-server buffers (see vram tests).
        let act = ubatch as f64 * (g.n_embd as f64 * 4.0 * 10.0 + g.n_vocab as f64 * 4.0 * 0.06);
        let attn = ctx as f64 * ubatch as f64 * 0.25; // FA scratch grows with context
        e.compute_gpu = (act + attn) as u64;
    }
    e.gpu_bytes = ((e.weights_gpu + e.kv_gpu + e.compute_gpu) as f64 * correction) as u64;
    e.cpu_bytes = e.weights_cpu + e.kv_cpu;
    e
}

/// Largest `num_gpu` (llama.cpp counting) whose estimate fits in `budget` bytes.
pub fn max_layers_that_fit(g: &Geometry, inp: &EstimateInput, correction: f64, budget: u64) -> usize {
    let total = g.n_layer + 1;
    (0..=total)
        .rev()
        .find(|n| estimate(g, &EstimateInput { num_gpu: Some(*n as i64), ..inp.clone() }, correction).gpu_bytes <= budget)
        .unwrap_or(0)
}

/// Largest context (multiple of 1024) that fits fully on the GPU in `budget` bytes.
pub fn max_ctx_that_fits(g: &Geometry, inp: &EstimateInput, correction: f64, budget: u64) -> u64 {
    let top = if g.ctx_train > 0 { g.ctx_train } else { 131072 };
    let fits = |c: u64| estimate(g, &EstimateInput { num_ctx: c, num_gpu: None, ..inp.clone() }, correction).gpu_bytes <= budget;
    if !fits(1024) {
        return 0;
    }
    let (mut lo, mut hi) = (1u64, top / 1024);
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        if fits(mid * 1024) { lo = mid } else { hi = mid - 1 }
    }
    (lo * 1024).min(top)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimulatedFit {
    pub ctx: u64,
    pub num_gpu: i64,
    pub num_cpu_moe: u64,
    pub estimate: Estimate,
    pub fits_fully: bool,
}

/// What llama.cpp's `--fit` would choose, approximated with this estimator
/// (used when `llama-fit-params` isn't available). Same order of preference:
/// 1. everything on the GPU at the requested (or trained) context;
/// 2. if the context is Auto, shrink it, down to `ctx_min`;
/// 3. MoE: move expert weights of the first layers to system RAM;
/// 4. dense: move whole layers to system RAM.
///
/// Values the user set are kept; only Auto ones change.
pub fn simulate_fit(
    g: &Geometry,
    kv_type: &str,
    ubatch: u64,
    ctx: Option<u64>,
    num_gpu: Option<i64>,
    num_cpu_moe: Option<u64>,
    ctx_min: u64,
    budget: u64,
    correction: f64,
) -> SimulatedFit {
    let top = if g.ctx_train > 0 { g.ctx_train } else { 131072 };
    let inp = |c: u64, ngl: Option<i64>, moe: u64| EstimateInput { num_ctx: c, num_gpu: ngl, kv_type: kv_type.into(), num_batch: ubatch, num_cpu_moe: moe };
    let done = |c: u64, ngl: Option<i64>, moe: u64| {
        let e = estimate(g, &inp(c, ngl, moe), correction);
        let fits_fully = e.gpu_bytes <= budget && e.layers_gpu == e.layers_total && moe == 0;
        SimulatedFit { ctx: e.ctx, num_gpu: e.layers_gpu as i64, num_cpu_moe: moe, estimate: e, fits_fully }
    };
    let fits = |c: u64, ngl: Option<i64>, moe: u64| estimate(g, &inp(c, ngl, moe), correction).gpu_bytes <= budget;
    let moe0 = num_cpu_moe.unwrap_or(0);
    let want_ctx = ctx.unwrap_or(top).min(top);
    if num_gpu.is_some() {
        return done(want_ctx, num_gpu, moe0);
    }
    if fits(want_ctx, None, moe0) {
        return done(want_ctx, None, moe0);
    }
    let mut c = want_ctx;
    if ctx.is_none() {
        let floor = ctx_min.min(top).max(256);
        let m = max_ctx_that_fits(g, &inp(floor, None, moe0), correction, budget);
        if m >= floor {
            return done(m, None, moe0);
        }
        c = floor;
    }
    let is_moe = g.expert_bytes.iter().any(|b| *b > 0);
    if is_moe && num_cpu_moe.is_none() {
        if let Some(n) = (1..=g.n_layer as u64).find(|n| fits(c, None, *n)) {
            return done(c, None, n);
        }
        // Experts all on CPU and still too big: fall through to layers.
        let n = g.n_layer as u64;
        let ngl = max_layers_that_fit(g, &inp(c, None, n), correction, budget);
        return done(c, Some(ngl as i64), n);
    }
    let ngl = max_layers_that_fit(g, &inp(c, None, moe0), correction, budget);
    done(c, Some(ngl as i64), moe0)
}

/// The batch size Ollama picks when `num_batch` isn't set (server/sched.go).
pub fn ollama_auto_batch(num_ctx: u64) -> u64 {
    if num_ctx > 32768 {
        2048
    } else if num_ctx > 4096 {
        1024
    } else {
        512
    }
}
