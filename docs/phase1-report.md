# Phase 1: Ollama speed levers, measured

Machine: RTX 5070 Ti 16 GB (driver 615.78, CUDA 13.4 backend with native sm_120a), Ryzen 8700F
(GPU on PCIe 4.0 x8), 30 GB RAM, Artix. Ollama 0.40.11 (Arch `ollama-cuda`), which now runs
llama.cpp b11845's `llama-server` as a subprocess.

Models: `qwen3:8b` (Q4_K_M, dense, thinking), `hf.co/lmstudio-community/Qwen2.5-Coder-14B-GGUF:Q4_K_M`
(dense), `gpt-oss:20b` (MXFP4 MoE, reasoning levels). qwen3 and gpt-oss were pulled for this; only
the Coder model was installed before.

Method: `bench/olbench.py` (stdlib Python) against a private `ollama serve` on :11435 started by
`bench/serve-bench.sh`. It reads a btrfs reflink copy of the system model store, so server-wide env
settings could be tested without root and without touching the system service. Every prompt starts
with a random nonce, so prefill is never served from cache. Configs were run interleaved (A B A B)
and the median taken. Noise was 0.3% pp and 0.1% tg on an idle desktop. It rose to 3–6% while a
browser was playing media during the later runs, so results under ~5% are reported as "no
measurable gain".

- pp = prompt processing (prefill), tok/s, on a ~2.3k-token prompt.
- tg = generation tok/s, computed as (eval_count − 1) / eval_duration.
- TTFT = wall time to the first streamed token, client side.

## Baseline (system defaults)

The defaults are: context 4096 (Ollama gives 4k to any GPU under 23 GiB), flash attention `auto`
(which comes out on), f16 KV cache, `-b 512 -ub 512`, and llama.cpp `--fit` choosing the GPU layers.

| model | pp tok/s | tg tok/s | TTFT short / ~600 tok | turn-2 TTFT | load (cold, warm page cache) | VRAM |
|---|---|---|---|---|---|---|
| qwen3:8b | 6 395 | 140 | 16 ms / 127 ms | 29 ms | 1.67 s | 5.6 GB |
| Coder-14B | 3 555 | 82 | 22 ms / ~280 ms | 34 ms | ~3.2 s | 9.5 GB |
| gpt-oss:20b | 9 926 | 172 | 49 ms / 109 ms | 74 ms | 3.0 s | 12.7 GB |

## Default vs proposed

The proposed set has two parts:

- Global: `LLAMA_ARG_SPEC_TYPE=ngram-mod`.
- Per model: the largest context that stays fully on the GPU (32k for qwen3, 16k for Coder-14B,
  32k for gpt-oss), plus `num_batch` 1024 for gpt-oss.

All runs were interleaved, two rounds, median taken. "story" means free prose. "code" means
rewriting ~1.7k tokens of Python with one rename, which is the copy-heavy case.

| model | config | context | VRAM / CPU | pp tok/s | TTFT ~600 tok | tg story | tg code |
|---|---|---|---|---|---|---|---|
| qwen3:8b | default | 4 096 | 5.6 / 0 GB | 6 246 | 203 ms | 135 | 122 |
| qwen3:8b | proposed | **32 768** | 10.0 / 0 GB | 6 072 | 238 ms | 129 ¹ | **1 735** |
| Coder-14B | default | 4 096 | 9.5 / 0 GB | 3 389 | 309 ms | 79 | 72 |
| Coder-14B | proposed | **16 384** | 11.9 / 0 GB | 3 286 | 384 ms ¹ | 72 ¹ | **500** |
| gpt-oss:20b | default | 4 096 | 12.7 / 0 GB | 9 355 | 140 ms | 161 | 158 |
| gpt-oss:20b | proposed | **32 768** | 12.9 / 0 GB | **9 906** | **128 ms** | 159 | **400** |
| gpt-oss:20b | first try, 64k + nb 1024 | 65 536 | 12.6 / **1.34 GB** | 9 309 | 141 ms | **138 (−16%)** | 231 |

¹ The qwen3 and Coder story/TTFT runs overlapped with browser media playback, and their two rounds
disagree by 5–10%. In the clean round, Coder story tg was 77.0 default vs 76.3 proposed. Treat
prose generation as unchanged.

The last row is a real mistake worth keeping. In the idle sweep, 64k fit for gpt-oss (12.8 GB, 0 on
CPU). With a 1024 batch and a browser holding VRAM, the same config spilled 1.34 GB and prose tg
fell 16%. The app has to estimate against the **current** free VRAM and warn before loading, not
trust a number measured once.

On the code task, the default runs are slower than on prose because the prompt is ~1.7k tokens deep.
With n-gram speculation, Ollama's `eval_duration` stays consistent with wall time: Coder generated
512 tokens in 0.63 s wall, which is 813 tok/s. Greedy output was identical; see `bench/spec_check.py`.

## Levers ranked by measured benefit

| # | lever | measured effect | trade-off | scope |
|---|---|---|---|---|
| 1 | **Keep the model loaded** (`keep_alive`, preload on model select) | A cold load costs 1.7–3.0 s and a switch 2.6–3.9 s. With the model warm, TTFT is 16–50 ms. | Holds VRAM while idle. | per request (app) |
| 2 | **n-gram speculative decoding** `LLAMA_ARG_SPEC_TYPE=ngram-mod` | When the output copies the input (code edits, quoting), wall time is **10× faster** on Coder-14B (6.44 → 0.63 s), 1.75× on gpt-oss and 1.6× on qwen3. Greedy output is byte-identical (`bench/spec_check.py`). On free prose: 0 to −0.6%. | Has to be set globally. Untested together with MTP models, where Ollama already passes `--spec-type draft-mtp`. | global env (root) |
| 3 | **Size `num_ctx` so the model fits in VRAM** | Coder-14B at 32k spills 0.82 GB to CPU and tg falls to **27 tok/s**. At 16k it fits fully. 4096 is the default, so most models run far below what fits. | Context costs VRAM: qwen3 needs 5.6 GB at 4k and 10.0 GB at 32k. | per model (app) |
| 4 | **KV cache q8_0** `OLLAMA_KV_CACHE_TYPE=q8_0` | When it prevents a spill: **2.0× tg** (Coder-14B at 32k: 26.7 → 53.7 tok/s) and turn-2 TTFT 0.37 → 0.12 s. Saves 23% (qwen3 at 32k) to 18% (Coder at 32k) of VRAM. | When f16 already fits: **−3.8% tg** (qwen3) and −9.6% (gpt-oss) at 20k depth, plus pp −2%. Only K and V both set to the same type are fast on CUDA. | global env (root) |
| 5 | **MoE expert offload** when a MoE model must spill (`LLAMA_ARG_N_CPU_MOE`) | gpt-oss at 131k context: tg 108 tok/s vs 91 under the fit default (+19%) vs 87 with layer offload (+25%). | Global only. It breaks llama.cpp's auto-fit for every model, including dense ones, and `/api/ps` then misreports the CPU share as 0. One step too few (2) fails to load with OOM. | global env; per model needs a patch (below) |
| 6 | **Ollama scheduler load overhead** (local patch, needs `go` to build) | Read from debug logs: GPU discovery takes **0.65–0.69 s on every load**, plus a **0.86–0.91 s "VRAM recovery" wait on every switch**. That's about 40% of a qwen3 load. | Needs a rebuilt Ollama. The draft in `patches/` is NVIDIA-only (NVML) and needs an AMD-safe version. | local patch |
| 7 | **Skip fit with an explicit `num_gpu`** (or `LLAMA_ARG_FIT=off`) | gpt-oss load 3.02 → 2.65 s (−12%), switch −8%. Dense models: 0. | If the estimate is wrong, an explicit layer count fails with OOM instead of spilling. | per model (app) |
| 8 | **`num_batch` 1024** | gpt-oss pp +5.7%, ~600-token TTFT 126 → 106 ms. Dense models: 0 to −5% (2048 is worse). Ollama already picks 1024 automatically once ctx > 4096. | +0.1–0.4 GB VRAM. A changed value reloads the model. | per model |
| — | flash attention | Already on (`auto`) by default on CUDA, ROCm and Vulkan. Nothing to gain. | Quantized V needs it. | global |
| — | prompt-cache reuse across turns | Already works: turn 2 prefills only the 22–35 new tokens. The app must keep the history prefix byte-stable (no timestamps in the system prompt, no rewriting old turns). | — | app behavior |
| ✗ | Ollama proxy overhead | Same prompt through Ollama vs direct llama-server: TTFT +1.5 ms, tg ±0.2%. Nothing to win. | | |
| ✗ | `truncate:false` | ≤2 ms | | |
| ✗ | `LLAMA_ARG_LOAD_MODE=none` (no mmap) | Load unchanged; switch to qwen3 +0.2 s **slower** | | |
| ✗ | backend sampling `LLAMA_ARG_BACKEND_SAMPLING=1` | tg within noise; turn-2 TTFT **+22 ms**; gpt-oss pp −5–8% | | |
| ✗ | `GGML_CUDA_GRAPH_OPT=1` | no gain, some regressions | | |

Checked and ruled out without benchmarking:

- The CUDA build already has native `sm_120a` (FP4 tensor-core MMQ for MXFP4).
- Ollama's GGUF compat layer doesn't force non-mmap loads for these models.
- `OLLAMA_GPU_OVERHEAD` no longer reserves any VRAM for llama-server. It only lowers the default-context tier.

## What the app will do with this (per model, no root)

- **Context slider.** It defaults to the largest context that fits fully on the GPU, using the
  model's GGUF metadata from `/api/show`. The estimate must count SWA layers: Ollama's own f16 formula
  predicts 6.4 GB of KV for gpt-oss at 131k, but the real figure is about 1.9 GB. The app compares
  its estimate with `/api/ps` after load and learns a per-model correction.
- **GPU-offload slider** (`num_gpu`). When the estimate says the model fits, the app sends the full
  layer count, which also skips the fit pass (lever 7).
- **Preload** the model with the chat's exact options as soon as it's selected, and keep it loaded
  while the chat is open (lever 1). Options must match exactly, or the first message reloads.
- **Keep the prompt prefix stable** across turns.
- **Enforce the thinking budget client-side.** llama-server's reasoning budget can't be set through
  Ollama, and it doesn't apply to Go-rendered models (qwen3, gpt-oss).
- **Native-path models** (plain HF GGUFs like the Coder model) deliver tool calls only in the final
  chunk. The UI shows them once complete; it can't stream them.
- **Downloads** go through `/api/pull`. Ollama already fetches 16 parallel ranged parts per blob
  (100 MB–1 GB each), resumes from `-partial` files, and handles `hf.co/<user>/<repo>:<quant>` the
  same way. A separate downloader would only add an extra copy on import.

## Needs you (root or a decision)

1. **System service env** (`/etc/dinit.d/config/ollama.conf`, then restart the service).
   Recommended: `LLAMA_ARG_SPEC_TYPE=ngram-mod`. Optional: `OLLAMA_KV_CACHE_TYPE=q8_0`, which is
   worth it if you mostly run 14B+ models at 32k; otherwise it costs 4–10% tg.
2. **Local Ollama patch.** Building it needs `go` (pacman, root). The patch would:
   - make scheduler loads faster (lever 6);
   - add a per-model `num_cpu_moe` option (lever 5) so MoE offload stops being global;
   - optionally forward `draft_n`/`draft_n_accepted` so the app can show speculation stats.

   The patched binary would replace `/usr/bin/ollama` (root) or run as a user service.

## Notes for the AMD card

- FA `auto` is on for ROCm and Vulkan too.
- If both backends are present, Ollama prefers ROCm over Vulkan; `OLLAMA_LLM_LIBRARY=vulkan`
  overrides that.
- MXFP4 loses its FP4 tensor-core path on RDNA, so its pp advantage shrinks.
- Vulkan accepts mixed K/V quant types, unlike CUDA/HIP.
- `GGML_VK_ALLOW_GRAPHICS_QUEUE` is reported to help on RADV.
- Everything the app sets is an Ollama API option, so nothing in it is CUDA-specific.

Raw data: `bench/results/*.jsonl|txt`. Source maps (file:line) for every lever are in
`docs/phase1-sources.md`.
