# Kestrel

A desktop app for running local LLMs, in the spirit of LM Studio, on
[llama.cpp](https://github.com/ggml-org/llama.cpp)'s `llama-server` (or
optionally Ollama, or [basalt](docs/basalt.md) on Blackwell GPUs, which Kestrel bundles and runs itself). Tauri 2 + Svelte 5, with a Rust core. Linux; developed on
Artix with an RTX 5070 Ti.

## What it does

**Memory, before you load anything.** For every model, Kestrel shows where it
will go: a VRAM bar and a RAM bar (weights / KV cache / compute against what is
free right now), a verdict (all on the GPU, split, too big) and the exact
llama.cpp command. With context, GPU layers and MoE expert offload on *Auto*,
llama.cpp's `--fit` balances VRAM and RAM by itself: largest context that fits,
then experts to RAM (MoE), then whole layers. The preview is llama.cpp's own
placement as a dry run (`llama-fit-params`, within 0.3–2% of a real load) or
Kestrel's per-tensor estimate. After loading, measured VRAM (NVML, per process)
and RAM are shown on the same bars.

**Models.** Download Hugging Face GGUF quants (split files and vision projector
included) and Ollama-library models directly: 8 ranged connections per file,
resumable, sha256-checked. Models already in Ollama's store and any GGUF on disk
are used in place, without copying. Deleting asks first and shows how much disk
it frees.

**Chat.** Streaming thinking panel (collapsible, hidden by default if you like),
quick sampling dials with per-chat overrides over model defaults and named
presets, prompt-cache reuse (~40 ms to first token on follow-ups), n-gram
speculative decoding (lossless, up to 11× on code that repeats the prompt).

**A harness built for small models.** Modes for chat, research, code and notes,
each with its own prompt, a focused tool set and budgets (editable, or add your
own; "plain" is the bare model). The system prompt is assembled from short,
tested blocks (date, tool guidance for the tools actually offered, the mode,
the chat's workspace and its `AGENTS.md`, pinned notes, your own prompt last)
and stays byte-identical between replies so the prompt cache keeps hitting.
Long chats are fitted into the context: big tool results are cut with a note
on how to read on, old ones dropped, and older messages summarised by the model
when needed, with a context meter and "Compact" in the composer. In the tool
loop: read-only calls run in parallel, reasoning carries across the rounds of a
reply, a tool-call cap ends in an answer instead of a cut-off, and calls a small
model writes into its thinking or as text still run. Added tools: `edit_file`
(exact replacements with whitespace- and line-number-tolerant matching),
`find_files`, `calculate`, `update_plan` (a checklist in the chat),
`list_notes`, `append_note`. A live eval runs real models through all of it.

**Tools, with consent.** Read-only file access with an editable denylist
(`~/.ssh`, `~/.config/age`, browser profiles, `.env` files, ...); writes only
inside allowlisted folders, each approved in a dialog showing path and diff;
shell commands approved one by one and run in a bubblewrap sandbox (read-only
filesystem, home hidden, repositories read-only, no network, time and output
limits, never doas/sudo). Permission modes: normal asks every time, auto lets
the embedded [jess](crates/jess) safety model answer the routine and the
dangerous, unbound says yes. Every call is in a viewable audit log.

**Web search and MCP.** Built-in `web_search` / `web_fetch` from
`kestrel-search`, a small Rust metasearch engine (DuckDuckGo Lite + Bing +
Wikipedia, merged; ~12 MB RAM, no SearXNG needed). It refuses local and LAN
addresses, asks before opening URLs the model made up, pops up when an engine
shows a captcha, and has proxy presets (Tor, I2P). Settings → MCP servers
connects any stdio or HTTP MCP server, and `kestrel-search mcp` serves the same
search to other MCP clients.

**Notes and memory.** Notes you and the model can write (model edits need your
approval); `search_memory` / `read_note` tools over SQLite FTS5 plus optional
embeddings, with every lookup shown in the chat.

**Runaway safeguards.** Streaming repetition detection ("stopped: repetition
detected"), a thinking budget per thinking block and a total token budget per
reply (when the thinking budget runs out the model is told to answer instead of
being cut off), tool-call caps and duplicate-call detection, a Stop button and
a wall-clock limit. Models that think well can get their own, larger limits (or
none) in their settings.

## Build

Needs Rust (edition 2024), Node, the Tauri 2 Linux prerequisites (webkit2gtk
4.1), `bubblewrap` for the shell sandbox, and a `llama-server`.

```sh
npm --prefix ui install
npm --prefix ui run build
cargo build --release -p kestrel --features tauri/custom-protocol
./target/release/kestrel
```

`packaging/kestrel.desktop` is a desktop entry for `/usr/local/bin/kestrel`.

### llama-server

Kestrel uses, in order: the path set in Settings,
`~/.local/opt/llama.cpp-kestrel/bin/llama-server`, `llama-server` on `PATH`, or
the copy the Ollama package ships. For the exact memory preview, build
llama.cpp with `llama-fit-params` next to the server, e.g. for CUDA:

```sh
cmake -S llama.cpp -B build -DGGML_CUDA=ON -DCMAKE_BUILD_TYPE=Release
cmake --build build -j --target llama-server llama-fit-params
mkdir -p ~/.local/opt/llama.cpp-kestrel/bin
cp -a build/bin/. ~/.local/opt/llama.cpp-kestrel/bin/
```

## Tests

```sh
cargo test -p kestrel-core     # unit, mock safeguard suite, live tests (skip if no server/model)
tools/autotest.sh              # UI scenarios in a hidden debug build, fresh data dir each
```

The safeguard tests include a forced repetition loop being stopped, a write
outside the allowlist being refused, and a shell that cannot reach the network.

## Docs

- [docs/harness.md](docs/harness.md): modes, the assembled system prompt, context management, the tool loop, the live eval and its results.
- [docs/llamacpp.md](docs/llamacpp.md): the llama.cpp backend, memory balancing, what was learned from Jan, measurements.
- [docs/basalt.md](docs/basalt.md): the basalt backend: the bundled runtime (`packaging/install-basalt.sh`), the config Kestrel writes from the `.basalt` packs it finds, an external server.
- [docs/web-search.md](docs/web-search.md): kestrel-search (why not SearXNG, speed, safety), web_fetch, the captcha dialog, proxies, MCP servers, standalone use.
- [docs/phase1-report.md](docs/phase1-report.md): which llama.cpp/Ollama settings actually change speed, measured.

## License

MIT. See [THIRD_PARTY.md](THIRD_PARTY.md) for bundled third-party material.
