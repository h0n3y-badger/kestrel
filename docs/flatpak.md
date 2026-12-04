# Kestrel as a Flatpak

`packaging/flatpak/` builds Kestrel as `io.github.h0n3y_badger.Kestrel` on the
GNOME 51 runtime (it has the WebKitGTK 4.1 Tauri needs). The point is that
nothing has to be installed by hand, so the Flatpak bundles:

| What | Why | Where |
|---|---|---|
| llama.cpp b12992, Vulkan + every CPU variant (`GGML_BACKEND_DL`) | default runtime, works on NVIDIA/AMD/Intel GPUs through the normal driver | `/app/llama.cpp/bin` |
| `kestrel-search` | web search MCP server | `/app/bin` |
| `kestrel-sandbox` | the shell tool's helper (below) | `/app/bin` |
| Node.js 24 (node, npm, npx) | `npx` MCP servers | `/app/node`, linked in `/app/bin` |
| uv / uvx 0.13.13 | `uvx` MCP servers (Python from the runtime, or one uv fetches) | `/app/bin` |
| git 2.56.1, ripgrep 16 | for the agent's shell tool | `/app/bin` |

CUDA isn't compiled in (no CUDA toolkit for Flatpak builds, and it would add
~700 MB for everyone). On NVIDIA, Settings → Runtimes offers the official
ggml-org CUDA 13 build (runtime libraries included) and installs it into the
app's data folder; the NVIDIA GL extension Flatpak installs for the host driver
provides `libcuda` and `libnvidia-ml`, and `--device=dri` exposes
`/dev/nvidia*` including `nvidia-uvm`. Auto then prefers CUDA over the bundled
Vulkan build. ROCm needs `/dev/kfd`, which `--device=dri` doesn't give:
`flatpak override --user --device=all io.github.h0n3y_badger.Kestrel`.

## Build

```sh
packaging/flatpak/build.sh            # build and install for this user
packaging/flatpak/build.sh --bundle   # also write packaging/flatpak/kestrel.flatpak
packaging/flatpak/build.sh --deps     # only the bundled dependencies (cached)
flatpak run io.github.h0n3y_badger.Kestrel
```

`build.sh` installs the GNOME 51 SDK and the rust-stable / node24 SDK
extensions from Flathub only when no installation (user or system) has them.
The state (downloads, ccache, built modules) lives in
`~/.cache/kestrel-flatpak`; dependency modules are rebuilt only when their
manifest entry changes. The Kestrel module builds with network access (crates
and npm packages), fine for local builds; Flathub would need offline sources
generated with `flatpak-cargo-generator` and `flatpak-node-generator`.

`kestrel.flatpak` is a single-file bundle: `flatpak install --user
kestrel.flatpak` pulls GNOME 51 from Flathub by itself.

## Permissions

- network (model downloads, web search, Ollama and Tor on localhost),
- Wayland / X11 fallback, GPU (`--device=dri`),
- the home folder: workspaces, `~/.ollama/models`, a models folder anywhere in
  home. Kestrel's own denylist (`~/.ssh`, keyrings, tokens, ...) applies to its
  tools exactly as outside Flatpak,
- `/var/lib/ollama` read-only: Ollama's system model store, used in place.

Data lives in `~/.var/app/io.github.h0n3y_badger.Kestrel/data/kestrel`
(database, HF token, installed runtimes, models by default), separate from a
host install's `~/.local/share/kestrel`. To reuse models already downloaded by
a host install, point Settings → Models folder at
`~/.local/share/kestrel/models`.

Not available inside: the host's own llama.cpp builds (they link host
libraries; `~/.local/opt/llama.cpp-kestrel` is skipped) and Ollama's copy in
`/usr/lib/ollama` (not visible). Stdio MCP servers run inside the Flatpak, so
they can use `npx`, `uvx`, `node`, `python3` and anything in home, but not
host programs (`/usr/bin/...`). HTTP MCP servers work as usual.

## The shell tool

Outside Flatpak, commands run in bubblewrap. Flatpak forbids nested user
namespaces, so bubblewrap fails there. Instead each command runs in a fresh
portal sub-sandbox:

```
flatpak-spawn --sandbox --no-network --clear-env --directory=<cwd>
  --sandbox-expose-path-ro=<cwd> --sandbox-expose-path=<workspace>
  --sandbox-expose-path-ro=<workspace>/.git
  /app/bin/kestrel-sandbox '<spec json>'
```

The portal mounts every read-write path before every read-only one,
whatever their depth: a read-only `.git` inside the workspace works, but a
read-only working folder would cover a workspace inside it. In that case the
working folder is exposed read-write too and Landlock (below) keeps all of it
except the workspace read-only.

The sub-sandbox has no network, no D-Bus/Wayland/PipeWire sockets and no
files except the runtime, `/app` and the exposed folders. The portal takes at
most ~13 folders per command (16 file descriptors per D-Bus message), so masks
can't be done with more mounts; `kestrel-sandbox` (crates/kestrel-sandbox)
does the rest inside:

- **Masks**: denylisted paths inside the exposed folders become unreadable
  through Landlock (kernel 5.13+, enabled on most distributions). Landlock
  only grants access, so the folders on the way to a masked path are "split":
  they get directory listing only, everything else in them full access. When
  there's something to mask (or a workspace inside the working folder to keep
  apart) and Landlock isn't available, the command is refused rather than run
  with more access.
- **Limits**: tasks, address space, CPU time, no core dumps.
- **Cleanup**: the helper holds the command's process group; when the command
  ends, or Kestrel closes the helper's stdin (timeout, Kestrel gone), it kills
  everything left in the sub-sandbox's pid namespace. Killing `flatpak-spawn`
  alone would leave the sandbox running.

Differences from bubblewrap, all stricter except the first two:

- a masked path's *name* is visible in listings (its contents aren't),
- `/tmp` is private but has no size cap,
- only the working and writable folders are visible, not the whole filesystem,
- new files can't be created directly in a writable folder that holds a masked
  path (`certs/server.key` blocks new files in the workspace root and in
  `certs/`, not in `src/`); the tool result says so when a command fails there,
- the tools are the runtime's and the Flatpak's (`/app/bin` first), not the host's.

Tests: `cargo test -p kestrel-sandbox` runs the helper for real (Landlock on the
host, without the pid-namespace cleanup) and `cargo test -p kestrel-core --lib
sandbox` covers the `flatpak-spawn` plan. Checked by hand in the installed
Flatpak (2026-12-04): `~/.ssh` and `*.key` unreadable, workspace writable,
working folder and `.git` read-only, no network, only `flatpak-info` and
`p11-kit` in `/run/user`, a `setsid` background job killed when the command
ends, a running command killed within the second stdin closes; the bundled
llama-server lists the RTX 5070 Ti as `Vulkan0`.
