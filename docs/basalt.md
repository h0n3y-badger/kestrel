# Basalt backend

[Basalt](https://github.com/jesdga95/basalt) (MIT) is a local inference engine
for NVIDIA Blackwell GPUs (sm_120/121). It runs mixture-of-experts models with
the experts that don't fit in VRAM held in RAM. It has its own model format, the
`.basalt` pack. Kestrel can use it as a third backend, beside llama.cpp and
Ollama: Settings → Backend → **Basalt**.

## Bundled: Kestrel runs basalt (default)

1. Install the runtime with `packaging/install-basalt.sh`. It clones the basalt
   revision Kestrel was tested with, builds it, and installs it in basalt's
   release layout, plus the `.venv` that `uv sync` makes, at
   `~/.local/opt/basalt-kestrel`.
   - `--models qwen4exp` builds only some engines, which is faster.
   - `--src DIR` builds a checkout you already have.
   - The previous install is kept as `basalt-kestrel.prev`.
2. Get a pack, for example
   `hf download jesdga/Qwen4-35B-A3B-Basalt Qwen4-35B-A3B-NVFP4.basalt`.
   Kestrel finds `*.basalt` files in two places:
   - Kestrel's models folder.
   - The Hugging Face cache, in the snapshot `refs/main` names.

   Files added with Import are found too. A pack's name in Kestrel is its file
   name, lowercased, without `.basalt` (for example `qwen4-35b-a3b-nvfp4`).
3. Pick the model and chat. When Kestrel needs the server (listing models, a
   chat, Load), it starts `bin/basalt serve` itself, with no model loaded until
   a chat or Load asks for one (crates/kestrel-core/src/basalt_server.rs):
   - It listens on a free `127.0.0.1` port, with a random API key passed
     through `--api-key-file` (mode 0600).
   - It runs in its own process group and stops when Kestrel exits.
   - It also stops when the backend is switched away from basalt, and with
     Settings → Stop.

Kestrel writes the server's config to
`~/.local/share/kestrel/basalt/basalt_config.json`, with one entry per pack:

| Config key | Value | Where it comes from |
| --- | --- | --- |
| `max-context` | `num_ctx`, or 131072 | the model's Context length (Models page) |
| `kv` | `kv_type`, or `int8` on the `qwen4exp` engine | the model's KV cache |
| `vision` | `dynamic` | added when the pack has a vision projector |
| `fit-max-tokens` | `true` | always (see below) |
| `idle-unload` | seconds | "Keep models loaded for" (`-1` = never) |
| `server.lazy` | `true` | always: the server starts without loading a model |

When this config changes, Kestrel restarts the server on the next chat or Load.
It never restarts while a reply is streaming or a load is running. The Log
button (Models page, Settings) shows what the server printed. The engine's own
log is in `~/.cache/basalt/<model>/engine.log`.

## External: connect to a running server

Settings → Basalt → "Connect to a running server" takes a URL and an API key.
That server's own config file decides context, KV and placement. Give it
`"fit-max-tokens": true`.

## Notes

- **Reply budget vs. context.** Kestrel sends its reply budget (the mode's
  total-token limit) as `max_tokens`. Basalt refuses (400) a request whose
  prompt plus `max_tokens` exceeds the context: it never truncates. Two things
  handle this:
  - Kestrel's own server runs with `fit-max-tokens`, which clamps the cap to
    the room left.
  - Against an external server, the client retries once with the room basalt
    names in its error.
- **Sampling.** Values llama.cpp accepts but basalt refuses are mapped to what
  they mean:
  - `top_p` 0 becomes keep-the-top-token.
  - A negative temperature becomes greedy.
  - `top_k` -1 becomes off.
  - `repeat_last_n` -1 becomes basalt's largest window, 4096.
- **Thinking.** The choices are off (`reasoning_effort: none`) plus the
  model's effort tiers. A model with only an on/off switch (Gemma 4) gets
  off/on. "Answer now" uses `/v1/answer_now` for the model's current reply.
- **Memory.** Basalt places experts itself, so the Models page shows no
  placement preview for basalt models.
- **Embeddings.** Basalt has no embeddings endpoint. Memory search uses Ollama's
  embedding model if one is set.
- **Downloads.** Get Models searches GGUF repos. Download `.basalt` packs with
  `hf download`, or put them in the models folder.
