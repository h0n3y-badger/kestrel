# Kestrel on llama.cpp

Kestrel now runs models on llama.cpp's `llama-server` directly. This is the
default backend; Ollama remains available under Settings → Backend, and the
chat, tools, safeguards, notes and audit log are shared by both.

## What Jan does, and what Kestrel took from it

From reading Jan's source (janhq/jan, main, 2026-11-23):

| Jan | Kestrel |
|---|---|
| Ships its own llama.cpp worker (statically linked server code), router-style, several models per process | One plain `llama-server` per model: any llama.cpp build works, and killing the process is the unload |
| Leans on llama.cpp's `--fit`: never writes `-ngl` when fit is on (an explicit layer count makes fit abort), leaves the global context unset so fit may shrink it | Same rules (`LoadSpec::memory_args`); Auto = unset, Manual turns fit off and requires a context |
| Pre-load estimate only for a coarse badge (file size + fp16 KV, 2.1 GB reserve) | Shows the real placement before loading: `llama-fit-params` (llama.cpp's own algorithm as a dry run) when present, else Kestrel's per-tensor estimator simulating the same algorithm |
| API key in an environment variable, not argv; loopback client with proxies off | Same, and the server listens on a Unix socket in a 0700 runtime dir instead of a TCP port |
| Forces one slot with speculative decoding (4 auto slots cost ~1.2 GB) | Always `-np 1` |
| Classifies OOM / CUDA errors in stderr | Load failures explain OOM, unknown architecture and bad files, and open the server log |
| Users asked to see the options passed to llama.cpp (issue #8277) | The exact command line is shown in the memory panel and the log |

## Automatic VRAM/RAM balancing

With GPU layers, context and expert offload on **Auto**, llama.cpp's `--fit`
decides at load time, in this order:

1. everything on the GPU at the model's trained context;
2. shrink the context, but not below *Settings → Auto context: never below*
   (8192 by default);
3. MoE models: keep attention on the GPU and move expert weights of the first
   layers to RAM (19–25% faster than moving whole layers, Phase 1);
4. dense models: move whole layers to RAM.

It leaves *VRAM to keep free* (default 1 GiB) on the GPU. Measured examples on
the 16 GB card:

| Model | Free VRAM | Placement |
|---|---|---|
| qwen3:8b | 15 GiB | all on GPU at the full 40k context, 11.4 GB |
| gpt-oss:20b | 15 GiB | all on GPU at 120k context (sliding-window KV is small) |
| gpt-oss:20b | 6 GiB | 8k context, experts of 17 layers in RAM: 6.1 GB VRAM + 8.4 GB RAM |
| Qwen2.5-Coder-14B Q4_K_M | 6 GiB | 8k context, 29 of 49 layers on GPU |

The Models view shows this **before loading**: a VRAM bar and a RAM bar (weights /
KV cache / compute against what is free now), the verdict (all GPU, split,
too big), and the llama.cpp command. After loading, the measured VRAM (NVML, per
process) and RAM (RSS) are marked on the same bars, and the list shows a
GPU / GPU+RAM / too big badge for every model.

## Other llama.cpp features exposed

- **KV cache type** per model (f16 / q8_0 / q4_0) and an app default.
- **n-gram speculative decoding** on by default (lossless; 1.6–10× on code
  edits), with the acceptance rate in the stats line.
- **Thinking budget → answer now**: when the budget runs out (it counts per
  thinking block; per model in Models → *Thinking and reply limits*, see
  docs/harness.md → Budgets), Kestrel ends the thinking block through
  llama-server's reasoning control and the model answers, instead of the reply
  being cut off. An **Answer now** button does the
  same by hand. Falls back to stopping if the model keeps thinking.
- **Prompt cache** reuse across turns (first token 39 ms on a follow-up).
- Flash attention, batch / micro-batch, mlock, extra arguments, vision
  projector (mmproj) on/off.
- **Models in Ollama's store are used in place** (no copy), with the sampling
  defaults from their params layer. gpt-oss blobs from Ollama carry no chat
  template; Kestrel supplies the official one (bundled from llama.cpp's
  `models/templates`, Apache-2.0).
- **Add file…**: any GGUF on disk, used in place.
- **Downloads without Ollama**: Hugging Face quants (all split parts plus the
  vision projector) and Ollama-library models straight from the registry, 8
  ranged connections per file, resumable chunk by chunk, sha256-verified.
- Idle models are unloaded after *Keep models loaded for*; *Models loaded at
  once* evicts the least recently used.
- The server log (load included) is one click away; load failures open it.

## Which llama-server

Kestrel looks for, in order: the path in Settings,
`~/.local/opt/llama.cpp-kestrel/bin/llama-server`, `llama-server` on `PATH`,
and the copy the Ollama package installs (`/usr/lib/ollama/llama-server`). For
that copy it starts the server inside `cuda_v13/` so ggml finds the CUDA backend
(without this it silently ran on the CPU at 10 tok/s instead of 120).

The memory preview uses llama.cpp's own placement only with `llama-fit-params`
next to the server. Ollama's package doesn't ship it, so Kestrel uses its own
estimator then. Installed (2026-11-23): a current build (af5c5834, CUDA sm_120)
in `~/.local/opt/llama.cpp-kestrel/bin`, built from `~/clones/llama.cpp`
(`build-kestrel/`). To update: rebuild there and copy `build-kestrel/bin/.`
over it again.

Dry run vs. a real load (NVML per process, which also counts the CUDA context):

| Model, context | Dry run | Predicted VRAM | Measured |
|---|---|---|---|
| qwen3:8b, Auto → 40k | 0.9 s | 11.29 GB | 11.33 GB (+0.3%) |
| qwen3:8b, 16k | 0.7 s | 7.65 GB | 7.68 GB (+0.4%) |
| gpt-oss:20b, Auto | 1.2 s | 13.92 GB at 33k | 14.19 GB at 46k |

On gpt-oss the dry run projects ~325 MiB more than the server's own fit step,
so it previews a smaller Auto context than the load then picks (33k vs 46k);
it is never optimistic. The preview says "at least" for that reason. When
another model is loaded and would be unloaded first, the dry run would see
too little free VRAM, so Kestrel uses its estimate with that model's memory
counted as free, and says so.

## Measured (RTX 5070 Ti 16 GB)

| | Ollama 0.40.17 | Kestrel on llama-server |
|---|---|---|
| qwen3:8b generation | 123 tok/s | 120–132 tok/s |
| qwen3:8b first token, first message | 1633 ms | 219 ms |
| qwen3:8b first token, follow-up (cached prompt) | 39 ms | 39 ms |
| qwen3:8b load | — | 1.1 s |
| gpt-oss:20b, tool round trip (2 rounds) | — | 0.75 s, 151 tok/s |

n-gram speculative decoding (`ngram-mod`, llama.cpp defaults), qwen3:8b,
greedy, 1.1k-token code answers:

| Task | Off | On | Drafts accepted |
|---|---|---|---|
| Add one line at the top, keep the rest | 133 tok/s | 1515 tok/s (11.4×) | 1011 / 1024 |
| Rename a function everywhere (a change every ~25 tokens) | 134 tok/s | 132 tok/s | 0 |

A shorter match (`--spec-ngram-mod-n-match 8 --spec-ngram-mod-n-min 2
--spec-ngram-mod-n-max 16`, via the model's extra arguments) gets 1.33× on the
rename but only 4.3× on the copy, so the defaults stay.

## Tests

- `cargo test -p kestrel-core`: unit tests (GGUF reader, library, fit rules,
  SSE→chunk translation, downloader with dropped connections and checksum
  failures), the mock safeguard suite, live Ollama tests, and live llama.cpp
  tests (`tests/live_llama.rs`: forced loop stopped, thinking + prompt cache,
  memory tool, gpt-oss from Ollama's store, thinking budget → answer, memory
  plans, placement from the log).
- `tools/autotest.sh`: the UI scenarios on llama.cpp;
  `KESTREL_AUTOTEST_BACKEND=ollama tools/autotest.sh chat` runs them on Ollama.
