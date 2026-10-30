# ollama-0.40.11-kestrel

A local patch for Ollama v0.40.11. It is never meant to go upstream. It changes only
the Go server binary. llama-server and the GPU backends still come from the
installed `ollama` and `ollama-cuda` packages in `/usr/lib/ollama`, which must be
version 0.40.11.

- `ollama-0.40.11-kestrel.patch` applies to a clean `v0.40.11` tree.
- `build-ollama.sh [--test]` exports `v0.40.11` from `~/clones/ollama` with
  `git archive`, applies the patch, runs the tests of the touched packages
  if you pass `--test`, and builds `~/.local/opt/ollama-kestrel/bin/ollama` with
  version 0.40.11 and release mode set through ldflags. It also creates the symlink
  `~/.local/opt/ollama-kestrel/lib/ollama -> /usr/lib/ollama`. The binary finds
  its runners at `<exe dir>/../lib/ollama`, after resolving symlinks.

## Changes

### 1. Model load and switch latency

| What | Where | Default | Kill-switch |
|---|---|---|---|
| (b) Fast free-VRAM refresh | `discover/fastvram*.go`, `discover/nvml_linux.go`, hook in `discover/runner.go` (refresh path) | on | `OLLAMA_FAST_VRAM_REFRESH=0` |
| (a) No slow VRAM-recovery wait after unloading a llama-server runner | `server/sched.go` (`waitForVRAMRecovery`, `waitForReapedRunnerVRAM`), `llm/llama_server.go` (`ReapsProcessOnClose`) | on | `OLLAMA_VRAM_RECOVERY_WAIT=1` |
| (c) Readiness poll every 20 ms instead of 250 ms | `llm/llama_server.go` (`WaitUntilRunning`) | on | none |

**(b) Fast refresh.** Stock Ollama refreshes free VRAM whenever no loaded runner can
report it, which is every load when nothing is resident. It does this by spawning
`llama-server` twice plus `ollama gpu-discover`, about 0.65 s in total. The patched
build first reads free VRAM in-process. It matches devices by **PCI address and PCI
vendor**, so the backend library (CUDA, ROCm or Vulkan) does not matter:

- NVIDIA (`0x10de`): NVML `nvmlDeviceGetMemoryInfo`. NVML is dlopen'ed, initialised
  once and looked up by PCI bus id.
- AMD (`0x1002`): amdgpu sysfs,
  `/sys/bus/pci/devices/<pci>/mem_info_vram_total - mem_info_vram_used`. These
  counters include every VRAM user, such as the display and other processes.

Some devices are not covered: integrated GPUs, devices without a PCI id, other
vendors, a missing NVML, and AMD cards not bound to amdgpu. Those are left
un-updated and go through the stock bootstrap discovery unchanged. The first
discovery at server start is also stock.

**(a) Recovery wait.** After evicting a model, stock Ollama polls free VRAM every
250 ms, doing one full subprocess discovery per tick, until 75% of the model's VRAM
is back. That costs about 0.9 s per model switch. A llama-server runner is
SIGKILLed and reaped inside `unload()`, and on NVIDIA its memory is free when
`wait()` returns. amdgpu can release buffers a little later, from a kernel
workqueue or after TTM fences. So the patched build does not skip the wait
blindly. It polls the fast reading from (b) every 10 ms until the same 75%
threshold is met, with the same 5 s cap. If any device of the runner has no fast
reading, it uses the stock loop. That keeps it correct on ROCm and Vulkan, at
the cost of only a few ms.

### 2. `num_cpu_moe` (per-model option)

- New field `api.Runner.NumCPUMoE`, json `num_cpu_moe`, int, default 0 = off.
  When it is above 0, llama-server gets `--n-cpu-moe N`. That keeps the MoE expert
  weights of the first N layers in system RAM (`appendCPUMoEArgs` in
  `llm/llama_server.go`).
- The option is part of `Runner`, so changing it reloads the model. Repeating the
  same value does not.
- It works from request `options`, from a Modelfile (`PARAMETER num_cpu_moe 3`),
  and from `/api/create` `"parameters": {"num_cpu_moe": 3}`. All of these go through
  the reflection-based option parser.
- **Caveat:** when tensor overrides are set, llama.cpp's automatic fit gives up
  (`tensor_buft_overrides already set by user, abort`). It will not reduce layers or
  context for you, so a value of N that does not fit fails with an out-of-memory
  error. Pick N for the context you use. The scheduler's own VRAM prediction
  ignores `num_cpu_moe`. It overestimates VRAM, which can evict another loaded
  model when that isn't needed.

**`/api/ps` accounting fixes** (`llm/llama_server.go`, memory parsing writer and
`MemorySize`):

1. llama.cpp prints one buffer line per backend buffer. With `--n-cpu-moe` or `-ot`
   there is one `CPU_Mapped model buffer` line per contiguous file range, 41 for
   gpt-oss with `--n-cpu-moe 20`. With iSWA there are two `CUDA0 KV buffer`
   lines. Stock Ollama kept only the last line per (component, backend, kind).
   gpt-oss therefore reported 18 MiB of KV instead of 3090 MiB, and about 1.1 GB of
   CPU weights instead of about 9 GB. The patched build sums lines with the same
   key that form an unbroken run. A key that reappears after a different key still
   replaces the old value, which keeps the stock fit-probe-to-final-load behaviour.
2. On a full layer offload, stock Ollama forced `size = size_vram`, so CPU showed
   as 0%, even when expert weights were pinned to the CPU. It no longer does that
   when `num_cpu_moe > 0`, when any of `LLAMA_ARG_N_CPU_MOE`, `LLAMA_ARG_N_CPU_FFN`,
   `LLAMA_ARG_CPU_MOE` or `LLAMA_ARG_OVERRIDE_TENSOR` is set in the server
   environment, or when llama.cpp logs `buffer type overridden to CPU`.

### 3. Speculative-decoding stats

`draft_count` and `draft_accepted_count` are added to the final chunk of
`/api/generate` and `/api/chat`. They are copied from llama-server's
`timings.draft_n` and `timings.draft_n_accepted`, and are left out when no drafting
happened (`api.Metrics`, `llm.CompletionResponse`, `llm.ChatResponse`,
`server/routes.go`).

## Install as the dinit service (run as root, via doas)

The service runs as user `ollama`, which cannot read the home directory, so copy the
binary under `/usr/local`. The `lib/ollama` symlink next to `bin/` is what points
the binary at the packaged runners. pacman never touches `/usr/local`.

```sh
~/Projects/kestrel/patches/build-ollama.sh --test        # as your user

doas install -d -m 0755 /usr/local/lib/ollama-kestrel/bin /usr/local/lib/ollama-kestrel/lib
doas install -m 0755 ~/.local/opt/ollama-kestrel/bin/ollama /usr/local/lib/ollama-kestrel/bin/ollama
doas ln -sfn /usr/lib/ollama /usr/local/lib/ollama-kestrel/lib/ollama
doas ln -sfn /usr/local/lib/ollama-kestrel/bin/ollama /usr/local/bin/ollama-kestrel

doas cp -a /etc/dinit.d/ollama /root/ollama.dinit.stock   # backup, kept outside dinit.d
doas sed -i 's|^command[[:space:]]*=[[:space:]]*/usr/bin/ollama serve$|command         = /usr/local/bin/ollama-kestrel serve|' /etc/dinit.d/ollama
grep '^command' /etc/dinit.d/ollama                         # expect /usr/local/bin/ollama-kestrel serve
doas dinitctl restart ollama
```

Check that it is running:

```sh
curl -s 127.0.0.1:11434/api/version                         # {"version":"0.40.11"}
doas tail -n 50 /var/log/dinit/ollama.log | grep -E 'Listening|inference compute'
```

For a one-off debug check, add `OLLAMA_DEBUG=1` to `/etc/dinit.d/config/ollama.conf`,
restart, and load a model. The log should show `fast free VRAM refresh` and
`converged after ... (fast)`, and no `bootstrap discovery took` after the startup
lines. Remove `OLLAMA_DEBUG=1` afterwards.

Kill-switches go in `/etc/dinit.d/config/ollama.conf`, followed by
`doas dinitctl restart ollama`:

```sh
OLLAMA_FAST_VRAM_REFRESH=0     # back to subprocess discovery for every refresh
OLLAMA_VRAM_RECOVERY_WAIT=1    # back to the stock 250 ms recovery polling
```

To roll back to the stock binary:

```sh
doas cp -a /root/ollama.dinit.stock /etc/dinit.d/ollama
doas dinitctl restart ollama
```

## Upgrades and the AMD swap

- **A pacman upgrade of `ollama`/`ollama-cuda` past 0.40.11 needs a rebuild.** The
  kestrel binary still says 0.40.11 and drives the new `/usr/lib/ollama/llama-server`.
  Its flags, log formats and the compat layer can drift. After the upgrade, run
  `git -C ~/clones/ollama fetch --tags` and check out the new tag. Port the patch,
  bump `TAG` and `VERSION` in `build-ollama.sh`, rebuild, and re-run the install
  commands above. Until then, either keep using the stock `/usr/bin/ollama` by
  rolling back as shown, or hold the packages with
  `IgnorePkg = ollama ollama-cuda` in `/etc/pacman.conf`.
- **Moving to the AMD card:** install the matching `ollama-rocm` or `ollama-vulkan`
  backend at the same version. It lands in `/usr/lib/ollama`, which the symlink
  already covers. The fast refresh and recovery paths switch to amdgpu sysfs on
  their own. If something looks wrong, `OLLAMA_FAST_VRAM_REFRESH=0` brings back the
  stock behaviour.
