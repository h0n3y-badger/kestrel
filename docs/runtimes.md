# Runtimes and compute backends

Kestrel runs models with llama.cpp's `llama-server`. A **runtime** is one
`llama-server` install; the **compute backend** is what it runs on. Like LM
Studio, you can switch both in Settings → General, and nothing is tied to NVIDIA.

## Where runtimes come from

Found automatically, in this order of preference (when several can do the job):

1. **Custom path** (Settings → Advanced): always wins when set.
2. **Local build**: `~/.local/opt/llama.cpp-kestrel/bin/llama-server`.
3. **Kestrel-installed**: official ggml-org builds, installed from Settings into
   `<data dir>/runtimes/<tag>-<variant>/` (newest first).
4. `llama-server` on **PATH**.
5. **Ollama's** bundled copy: one runtime per backend folder (`cuda_v13`,
   `vulkan`, `rocm`, plus a CPU one).

Each is probed once with `llama-server --list-devices` (cached until the binary
changes; Refresh re-probes) to learn which devices it can drive.

## Compute backend

- **Auto** (default): the best backend any runtime offers on this PC:
  CUDA > ROCm > Vulkan > SYCL > OpenVINO > CPU. On NVIDIA that's CUDA, on AMD
  ROCm if a ROCm runtime is installed (else Vulkan), on Intel Vulkan.
- **CUDA / ROCm / Vulkan / SYCL / OpenVINO**: only that backend.
- **CPU only**: no GPU at all (`--device none`, `-ngl 0`); an Auto context
  becomes 16k, because with no GPU llama.cpp would keep the model's full trained
  context (up to 1M tokens for Qwen4) in RAM.
- **Choose devices**: specific GPUs (`CUDA0`, `Vulkan1`, ...).

Builds with every backend as a plugin (`GGML_BACKEND_DL`, like the official ones
and the local build) see one NVIDIA card twice, as `CUDA0` and `Vulkan0`.
Kestrel picks one backend and passes `--device` whenever the choice is narrower
than everything the runtime sees, and hides the backends that weren't chosen
(`CUDA_VISIBLE_DEVICES=""`, `HIP_VISIBLE_DEVICES=""`) so they don't even create
a context: Vulkan on an RTX 5070 Ti went from 575 to 342 MB of VRAM, and CPU
mode uses none.

Changing the runtime or backend reloads a loaded model with the new choice
(the load spec includes `--device`).

## Official builds

Settings → Runtimes → Get more lists the newest llama.cpp release's Linux
builds for this CPU architecture, with one recommended for this PC:

| Build | For | Size (b12992) |
|---|---|---|
| CUDA 13 (+ CUDA runtime libs) | NVIDIA, driver 580+ | ~680 MB |
| CUDA 12 (+ CUDA runtime libs) | NVIDIA, older drivers | ~820 MB |
| Vulkan | AMD, Intel, NVIDIA, through the graphics driver | ~37 MB |
| CPU | any PC | ~24 MB |
| ROCm | AMD; needs ROCm installed | ~310 MB |
| SYCL (fp16) | Intel; needs oneAPI | ~70 MB |
| OpenVINO | Intel; needs OpenVINO | ~120 MB |

Downloads are checked against the sha256 GitHub publishes for each file (no
checksum, no install), resumable, and only from
`github.com/ggml-org/llama.cpp/releases/download/`. Archives are unpacked
refusing absolute paths, `..`, and links that point outside the folder.
Remove only deletes folders inside the runtimes dir, after unloading models
running on it.

## Building the local runtime (all backends)

```
cmake -S . -B build-kestrel-dl -G Ninja -DCMAKE_BUILD_TYPE=Release \
  -DGGML_BACKEND_DL=ON -DGGML_CPU_ALL_VARIANTS=ON -DGGML_NATIVE=OFF \
  -DGGML_CUDA=ON -DCMAKE_CUDA_ARCHITECTURES=120 -DGGML_VULKAN=ON \
  -DLLAMA_BUILD_TESTS=OFF -DLLAMA_BUILD_EXAMPLES=OFF -DLLAMA_CURL=OFF \
  -DCMAKE_INSTALL_RPATH='$ORIGIN' -DCMAKE_BUILD_WITH_INSTALL_RPATH=ON
cmake --build build-kestrel-dl -j 12
```

Vulkan needs `vulkan-headers`, `shaderc` and `spirv-headers`. Copy
`llama-server`, `llama-fit-params` (memory preview) and every `lib*.so*` into
`~/.local/opt/llama.cpp-kestrel/bin/`. Leave out `-DGGML_CUDA=ON` on non-NVIDIA
machines; add `-DGGML_HIP=ON` for ROCm.

## Tests

- `cargo test -p kestrel-core --lib runtime` (unit: parsing, selection, archive safety)
- `cargo test -p kestrel-core --lib runtime::live -- --ignored --nocapture --test-threads=1`
  (probe this PC; install, probe and remove the official CPU build in a temp dir)
- `KESTREL_TEST_GGUF=small.gguf cargo test -p kestrel-core --test live_runtimes -- --ignored --nocapture`
  (load and generate on auto/cuda/vulkan/cpu, check GPU memory and offload)
