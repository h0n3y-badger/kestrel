# Web search, web_fetch and MCP servers

## Why not SearXNG

SearXNG is a large Python app (AGPL-3.0) built for people browsing in a web
browser: about 90 engines, templates, plugins, an optional Redis limiter, and a
uWSGI deployment. A local model needs a small slice of that: a handful of
reliable engines, merged results, and readable page text. The lighter existing
alternatives are copyleft too, or the wrong shape: Omnisearch (C, GPL-2.0),
4get and LibreY (PHP, AGPL). Bundling any of them would change Kestrel's MIT
license, or add a second runtime to install.

So `crates/kestrel-search` is written from scratch in Rust (MIT) and contains no
SearXNG or Omnisearch code. It runs inside Kestrel, and the same crate builds a
standalone `kestrel-search` binary for other apps.

| | kestrel-search |
|---|---|
| Install | part of Kestrel; standalone: one 11 MB binary |
| Memory | ~12.5 MB RSS (`serve`, after a search) |
| Cold search | ~0.6–0.8 s (3 engines in parallel) |
| Cached search | <1 ms |
| Engines | DuckDuckGo Lite, Bing, Wikipedia (default); Mojeek, Marginalia (opt-in) |

### What makes it fast

- One HTTP client per purpose, kept for the whole session, so keep-alive,
  HTTP/2 and TLS sessions are reused. The first search warms them up.
- Engines run concurrently. Once one answers, the rest get only `grace_ms`
  (700 ms by default), not the full timeout.
- An engine that shows a captcha or rate limit is skipped for `bench_secs`
  (10 min). The next searches don't keep waiting on it or poking it.
- Results are cached in memory for 15 min. Empty or failed results never are,
  which is the lesson from Omnisearch caching DDG's bot-check page.
- Bing's click-tracking links are decoded locally (`u=a1<base64>`), so there is
  no redirect hop per result.

Engines that didn't make the cut: Brave hides its result URLs behind `/go/`
redirects, and Startpage sits behind an Anubis proof-of-work wall. Getting
around that wall would mean defeating a bot check, which kestrel-search doesn't do.

## Tools for the model

- `web_search {query, page?, max_results?, engines?}` returns numbered results
  (title, URL, snippet).
- `web_fetch {url, query?, offset?, max_chars?, links?}` returns a page as light
  Markdown: main content only, with headings, lists, code blocks and table rows.
  With `query`, a long page is cut down to its relevant passages (BM25 over
  paragraphs, kept in page order), which helps small context windows. Without
  it, long pages come in parts via `offset`. Page text is wrapped in
  "untrusted web text" markers. `fetch_url` still works as an alias.

### Safety

- **Local addresses are off-limits** by default: loopback, RFC 1918 LAN,
  link-local, 100.64/10 (Tailscale), ULA, 200::/7 (Yggdrasil), `.lan`/`.local`
  names, and IPv6 forms that wrap a private IPv4 address. This is enforced in the
  DNS resolver and re-checked on every redirect, so a public name that resolves
  to 192.168.x is refused too. You can allow them in Settings → Web search.
  With a proxy set, the proxy resolves names, so the resolver never sees them:
  - **Proxies other than Tor** (HTTP proxies, `ssh -D`, i2pd): Kestrel looks
    each name up itself before the request and before every redirect (which it
    then follows itself), and refuses it if *any* address is private or if the
    name doesn't resolve on this computer. `.i2p` names are let through.
    With a `socks5://` proxy (local DNS) the connection then goes to the
    address the public-only resolver checked. Remaining gap with an HTTP
    proxy or a non-Tor `socks5h://` one: the proxy looks the name up again,
    so a name that resolves differently on the proxy's side (split-horizon
    DNS, or DNS rebinding between the two lookups) can still reach a private
    address the proxy can see. HTTPS through a proxy can't be pinned to the
    checked IP (the proxy needs the name for CONNECT, TLS for the certificate).
  - **Tor** ("This proxy is Tor" ticked on a `socks5h://` proxy): no local
    lookup, on purpose; it would send every fetched name to your normal DNS.
    Tor exits refuse private addresses by default, and anything an exit could
    reach is on its network, not yours. Literal addresses and local names are
    still refused. Ticking the box on an HTTP or plain `socks5://` proxy does
    not turn the name check off.
- **Approval for URLs the model wrote.** By default `web_fetch` asks first
  unless the URL appeared in a search result, a fetched page's links, or one of
  your messages. A model steered by a malicious page could otherwise send data
  out inside a URL it builds.
- Every call lands in the audit log, as with the other tools.

## Captcha pop-up

When an engine answers with a bot check, Kestrel shows a dialog with these options:

- **Retry now**: un-bench the engine.
- **Turn it off**: remove the engine from your list.
- **Set a proxy…**: open Settings → Web search.

Solving the captcha in a browser doesn't help, because the block is tied to
your IP. "Don't show again" mutes the dialog; the chat still shows a notice line.

## Proxy

Settings → Web search → Proxy has presets:

- Tor daemon (`socks5h://127.0.0.1:9050`)
- Tor Browser (`:9150`)
- i2pd's HTTP outproxy (`http://127.0.0.1:4444`)
- a SOCKS port on 1080
- Custom

**Test** makes one request to wikipedia.org through the proxy and shows the
HTTP status and latency. Proxy variables from the environment are ignored, so
searches behave the same however Kestrel was started.

A proxy given by name (`http://localhost:8118`) works too; only the proxy's own
name is exempt from the local-address check. Through a proxy the connect timeout
is 30 s instead of 4 s, since it includes the proxy handshake (a Tor circuit).

### Tor

**This proxy is Tor** (ticked by the Tor presets) makes Kestrel pick its circuit
with a SOCKS user name (`kestrel-<pid>-<n>`): Tor gives each user name its own
circuit (`IsolateSOCKSAuth`, on by default), so no control port or cookie is
needed and Kestrel's traffic doesn't share circuits with other apps. Needs a
plain `socks5h://host:port` URL; the box has no effect on an HTTP proxy.

**New Tor circuit when an engine shows a captcha** (only enabled while the Tor
box is ticked; on by default): an engine that answers with a bot check or rate
limit is asked once more on a new circuit (new exit address) before it is
benched. Engines benched on the old exit get another chance too. Two searches
hitting the same captcha at once switch circuits only once.

## MCP servers (Settings → MCP servers)

Kestrel is also an MCP client. Tools from configured servers are offered to
tool-capable models as `server__tool`.

- **Add server…**: presets for a custom command, a custom HTTP URL, filesystem
  (npx), git and time (uvx), and the bundled kestrel-search.
- **Import JSON…**: paste an `mcpServers` block from Claude Desktop, Cursor or
  VS Code.
- Each server has:
  - stdio command, arguments (shell-style quoting), environment, working directory
  - or a Streamable HTTP URL plus headers
  - per-server approval: always ask / ask unless the tool is marked read-only / never ask
  - per-tool on/off switches
  - **Test**: connects with the unsaved settings and lists the tools
  - **Reconnect**, connection status, and the server's stderr log
- Servers connect on the first chat turn that needs tools, then stay
  connected. Changing a server's settings reconnects it.

Command servers run as your user, outside the shell sandbox. Add only servers you trust.
They inherit only `PATH`, `HOME`, `USER`, `LOGNAME`, `SHELL`, `LANG`, `LANGUAGE`,
`LC_*`, `TERM`, `TMPDIR` and `XDG_*` from Kestrel, plus the variables set in the
server's own env (add `DISPLAY`, API keys and the like there). HTTP servers'
redirects are not followed (the configured headers would go along), and a
message over 8 MiB fails the server.

## Standalone use

```sh
packaging/install-kestrel-search.sh        # -> ~/.local/bin/kestrel-search
claude mcp add kestrel-search -- ~/.local/bin/kestrel-search mcp
kestrel-search serve                       # http://127.0.0.1:8484
kestrel-search search tokio vs smol        # one search in the terminal
kestrel-search fetch https://tokio.rs --query "what is tokio"
```

`serve` answers `/search?q=…&format=json` in SearXNG's response shape (`url`,
`title`, `content`, `engines`, `unresponsive_engines`), so SearXNG clients can
point at it unchanged. It also serves a plain results page, `/fetch?url=…`, and
`/healthz`. It has no authentication, so it answers only requests whose `Host`
is `127.0.0.1`, `localhost` or `[::1]` (or the listen address) with its port:
a web page can't reach it through a DNS name rebound to 127.0.0.1. Configuration lives in `~/.config/kestrel-search/config.json`; print
the defaults with `kestrel-search --print-config`.

## Tests

- `cargo test -p kestrel-search`: parsers against saved result pages, merging,
  the address guard, text extraction, passage focus, and the real binary over MCP
  stdio and HTTP. Offline.
- `cargo test -p kestrel-search -- --ignored`: one live search and fetch per surface.
- `tools/autotest.sh web`: the Settings tabs, a proxy test through Tor, adding
  and connecting the bundled MCP server, the captcha dialog, and qwen3:8b using
  `web_search` + `web_fetch`, including the approval prompt for a URL the model
  made up.
