# Phase 1 source map

`O:` = ollama v0.40.11 (`~/clones/ollama`, 675150d); `L:` = llama.cpp b11845 (`~/clones/llama.cpp`).
Collected by reading the code; behaviour marked (measured) was confirmed with the bench.

## Execution paths
- **Every GGUF runs on llama-server:** `O:llm/server.go:104-117`, `O:server/sched.go:575-627`.
- **Rendered path:** models with an Ollama renderer, parser, harmony format or Go TEMPLATE are rendered in Go and posted to `/completion`.
- **Native path:** all other GGUFs post to `/v1/chat/completions`, using llama-server's chat template.
- Path selection is in `O:server/routes.go:2914-2933`.
- **Env passthrough:** `cmd.Env = os.Environ()` (`O:llm/llama_server.go:476`).
  - Every `LLAMA_ARG_*` and `GGML_*` variable on the ollama service reaches llama-server.
  - A CLI flag that Ollama passes always beats the env value (`L:common/arg.cpp:787-846`).
  - Exception: `--spec-type` appends to a list (`L:common/arg.cpp:4318-4322`).
- **llama-server config file:** `/etc/llama.cpp/config.ini`, then `$XDG_CONFIG_HOME/llama.cpp/config.ini` for the user running it (`L:common/arg.cpp:721-765`).
  - Use it for flags that have no env var, such as DRY, `--no-op-offload` and `-tb`.
  - Server-level sampler defaults apply to every Ollama request, because Ollama never sends those fields (`L:tools/server/server-schema.cpp:474-481`).

## Args Ollama builds (`O:llm/llama_server.go`)
- `-c num_ctx*np` and `-np` (385-401).
- `--cache-type-k/v` from `OLLAMA_KV_CACHE_TYPE` (417-420).
- `-ngl` only if `num_gpu` is set; otherwise llama.cpp `--fit` decides (425-433).
  - Fit keeps a 1024 MiB margin per device (`LLAMA_ARG_FIT_TARGET`).
  - An explicit `-ngl` aborts fit (`L:common/fit.cpp:463-464`).
- `-t` only if `num_thread` is set (436-438).
- `-b N -ub N` from `num_batch` (611-625).
- `--flash-attn auto|on|off` (627-652). Support check: `O:ml/device.go:275-304`.
- `use_mmap:false` becomes `--load-mode none` (657-669).
- Spec/MTP args: 833-883, 941-955.
- Readiness poll every 250 ms: 1424-1427.

## Defaults and reload rules
- **Default context by VRAM tier:** ≥47 GiB → 262144, ≥23 GiB → 32768, else 4096 (`O:server/routes.go:2550-2566`).
  - Clamped to the GGUF's trained context (`O:llm/server.go:110-114`). (measured: qwen3 caps at 40960, Coder at 32768)
- **Automatic `num_batch`:** 1024 when ctx > 4096, 2048 when ctx > 32768, with memory checks (`O:server/sched.go:861-951`).
- **Reload on change:** `needsReload` (`O:server/sched.go:1423-1478`) compares the Runner struct (`O:api/types.go:594-602`) plus `shift`.
  - That covers num_ctx, num_batch, num_gpu, num_thread, use_mmap, main_gpu and draft_num_predict.
  - A request that leaves an option at "auto" doesn't force a reload.
- **Embedded MTP heads are off** unless `draft_num_predict` is set or the model has a separate draft layer (`O:server/routes.go:144-170`).
- **Request options that reach llama-server:** num_keep, seed, num_predict, top_k, top_p, min_p, typical_p, repeat_last_n, temperature, repeat_penalty, presence/frequency_penalty, stop (`O:llm/llama_server.go:1688-1706, 2296-2313`).
  - DRY, XTC, mirostat and the reasoning budget aren't passed.
  - Unknown option keys are only logged as warnings (`O:api/types.go:1128-1133`).
  - `use_mlock` was removed.
- **Merge order:** defaults → GGUF `general.sampling.*` → Modelfile PARAMETER → request options (`O:server/routes.go:139-174`). A request option has the same effect as a PARAMETER.

## Scheduler latency (measured with OLLAMA_DEBUG=1)
- **VRAM discovery on every load with no runner resident: 645–690 ms.**
  - Each discovery starts llama-server, then `llama-server --list-devices`, then `ollama gpu-discover`, and every one of them initialises CUDA.
  - Code: `O:discover/runner.go:285-364`, `O:discover/llama_server.go:59-157`.
- **`waitForVRAMRecovery` after each eviction: 0.86–0.91 s.**
  - It ticks every 250 ms and runs a full discovery on every tick (`O:server/sched.go:1485-1545`).
  - The process was already SIGKILLed and reaped first (`O:llm/llama_server.go:2738-2754`), so the wait buys nothing.

## Memory
- **Ollama's estimate** (`PredictServerVRAM`, `O:llm/llama_server.go:2844-2861`):
  - weights = file size
  - KV = 2·layers·min(head_kv)·(emb/max(head))·ctx·2 bytes
  - plus a batch allowance
  - It ignores the KV type, SWA, MLA and compute buffers. (measured: 3.4× too high for gpt-oss at 131k)
- **Real sizes** come from the llama-server load logs (2863-3030) and are exposed in `/api/ps` as `size`/`size_vram`.
  - With env tensor overrides (n-cpu-moe), `/api/ps` reports 0 on the CPU. (measured)
- **`/api/show` `model_info`** carries all GGUF keys: `{arch}.block_count`, `context_length`, `attention.head_count(_kv)`, `key_length`/`value_length`, `sliding_window` and so on.
  - It also returns `capabilities` and `thinking` {values, default}.

## Thinking / tools / timings
- **`think`:** bool, or `"low"|"medium"|"high"|"max"`; models with thinking metadata list their allowed values in `/api/show`.
  - Omitting it on a thinking-capable model turns thinking **on**.
  - `think:true` on a non-thinking model returns 400 (`O:server/routes.go:3192-3241`).
- **Streaming:** chunks carry `message.thinking` and `message.content`.
  - Tool calls: on the rendered path each call is streamed once its parser completes (`routes.go:3366-3401`).
  - On the native path all tool calls come in the final chunk (`O:llm/llama_server.go:2143-2279`).
- **Timings:**
  - `prompt_eval_count` includes cached tokens; `prompt_eval_cached_count` holds the cached part.
  - `prompt_eval_duration` covers only the uncached tokens.
  - `eval_duration` covers eval_count−1 steps (`L:tools/server/server-common.h:449-463`).
  - `load_duration` includes queueing and any reload.

## Pulls
- **Manifest:** `/v2/{ns}/{model}/manifests/{tag}`. `hf.co/user/repo:quant` uses the same API on hf.co.
- **Blob download** (`O:server/download.go`):
  - Blobs are fetched sequentially.
  - Each blob is split into 16 parts of 100 MB–1 GB, fetched in parallel with Range requests (100-104, 157-176, 277-278).
  - A part that stalls for 30 s is retried.
  - Downloads resume from `-partial` files.
- **Progress:** `{status,digest,total,completed}` every 60 ms.
- **Local import:** `HEAD`/`POST /api/blobs/sha256:<hex>`, then `/api/create {files:{...}}` (`O:server/routes.go:2194-2242`, `O:server/create.go`).

## llama.cpp levers not reachable per model through Ollama
- **Spec types** (`L:common/speculative.cpp:76-85`):
  - draft-simple, eagle3, mtp, dflash, dspark
  - ngram-simple, map-k, map-k4v, mod, cache
- **MoE placement:**
  - `--n-cpu-moe` (`L:common/arg.cpp:2770-2779`)
  - `--moe-cache-mib`, a GPU cache of hot CPU experts (`L:common/arg.cpp:2781-2789`)
- **Reasoning budget:** `--reasoning-budget` or a per-request `reasoning_budget_tokens` (`L:common/arg.cpp:3760-3774`).
  - It only works on the jinja chat path, so not for the Go-rendered qwen3 or gpt-oss.
- **DRY sampler:** off by default (`L:common/common.h:246-249`).
- **Wall-clock cap:** `t_max_predict_ms` per request.
- **KV quant fast paths on CUDA:** only the pairs q4_0/q4_0, q8_0/q8_0, f16/f16 and bf16/bf16 (`L:ggml/CMakeLists.txt:207-209`). Mixed pairs fall back to a slow f16 conversion (`L:ggml/src/ggml-cuda/fattn.cu:500-510`).
