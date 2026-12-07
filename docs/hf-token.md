# Hugging Face token

Gated repos (you must accept terms) and private repos answer `401 Unauthorized`
without an account token. Kestrel can use one for listing and downloading them.

## Where the token comes from

1. **Kestrel's own** (Settings → General → Hugging Face token), stored in
   `<data dir>/hf_token` (`~/.local/share/kestrel/hf_token`), mode 0600, plain
   or encrypted with a passphrase.
2. `HF_TOKEN`, then `HUGGING_FACE_HUB_TOKEN`.
3. The HF CLI login (`hf auth login`): `$HF_TOKEN_PATH`, else `$HF_HOME/token`,
   else `$XDG_CACHE_HOME/huggingface/token`, else `~/.cache/huggingface/token`.

While Kestrel's own token is encrypted and **locked, no token is used at all**:
not even the env/CLI ones. Encrypting means "ask me first".

Tokens of the wrong shape (not `hf_` + letters/digits) are ignored, so a
damaged or unknown file is never put into a request header.

## When it is sent

- Requests go out **anonymously first**. Only when huggingface.co itself
  answers 401/403 is the request repeated with the token. Searches are always
  anonymous, so they aren't tied to your account, and a stale env token can't
  break public downloads.
- Only to `https://huggingface.co` (exact host, default port). A download
  redirects to a CDN (`cdn-lfs.hf.co`, `cas-bridge.xethub.hf.co`): reqwest drops
  `Authorization` on cross-host redirects, and the parallel chunk requests to
  the CDN are never authorized.
- With the Ollama backend, downloads go through Ollama, which doesn't use it.

## Encryption

Argon2id (256 MiB, 4 passes, ≈0.35 s on this desktop) derives a key from the
passphrase with a fresh 16-byte salt; ChaCha20-Poly1305 (ring) with a fresh
12-byte nonce seals the token. The file is JSON (`kestrel-hf-token-v1`) with
the KDF settings; files asking for more than 512 MiB / 8 passes / 1 lane are
refused. Unlock once per app run (Settings, or the banner on Get models); the
token then stays in memory until "Lock now", quitting or removing it.

What it protects: the file at rest: backups and snapshots taken after
encrypting, other users, a stolen disk, a model that gets past the deny list.

What it does **not** protect against:
- anything while unlocked, or code running as you (it can read other token
  files, swap the binary, keylog the passphrase); root;
- plaintext copies from before you encrypted (btrfs/snapper snapshots,
  backups): **replace the token on huggingface.co after encrypting**;
- a plaintext CLI token in `~/.cache/huggingface/token` if you also use the CLI;
- swap, core dumps, hibernation. Kestrel zeroes its own copies, but HTTP
  headers, IPC and the webview keep theirs.
- weak passphrases (8 characters minimum).

A forgotten passphrase can't be recovered: remove the token and add it again.

## The model can't read it

The file tools and the shell sandbox always deny Kestrel's data dir and the HF
home (`token`, `stored_tokens`), even if your saved deny list predates them,
using the real paths (XDG/HF env overrides included). They are masked as
directories (tmpfs), because a bind-mounted file would reappear after an atomic
save. Stdio MCP servers get only an allowlist of the environment (so no
`HF_TOKEN`/`HUGGING_FACE_HUB_TOKEN`) plus their own configured env. But MCP
servers run unsandboxed, so a filesystem-type MCP server could still read the
file: only add MCP servers you trust.

## Tests

- `cargo test -p kestrel-core --lib hf_` (unit)
- `cargo test -p kestrel-core --lib hf_live -- --ignored` (live: gated repo
  without a token gives the actionable message; skipped when a token is set)
- `cargo test --release -p kestrel-core --lib hf_auth::timing -- --ignored --nocapture`
