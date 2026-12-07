# Permission modes

Who answers the tool calls that would ask for approval: `edit_file`,
`write_file`, `run_shell`, note changes, `web_fetch` of an unlisted URL, and
MCP tools whose server rule asks. Calls that never ask (reads, searches,
`update_plan`, …) are the same in every mode.

| mode | what happens to a call that would ask |
|------|----------------------------------------|
| **normal** | the approval dialog, every time (Kestrel's behaviour before modes) |
| **auto** | [jess](../crates/jess) decides: *allow* runs it without a prompt, *deny* refuses it and tells the model why, *ask* shows the dialog with jess's reason |
| **unbound** | runs without a prompt |

The app default is in Settings → Harness → Permissions (`permission_mode`,
default `normal`); each chat can pick its own in the composer's Permissions
menu (`overrides.permissions`). A switch takes effect from the next call, also
in the middle of a running reply (the engine reads the mode at every call).

What no mode changes: the path policy (read denylist, write allowlist,
always-denied paths such as Kestrel's data dir, key stores and credential
files), writes into any `.git` directory (file tools refuse them; in the shell
every repository is read-only and a new `.git` is renamed to
`.git-kestrel-blocked` after the command), and the bwrap shell sandbox (no
network, no user namespaces, home hidden except toolchains and the workspace,
denylisted files masked, writes only in the workspace, size-limited private
`/tmp`, time and output limits). Those refuse with an error; they never ask,
so no mode can say yes to them. `sandbox::check_command` (doas/sudo) is only a
hint for the model: the sandbox is what actually stops them.

Some calls ask even in auto and unbound:

* a tool call recovered from the model's *text* (not a real tool call) when a
  web page, search result or MCP result in the chat contained `<tool_call>`
  markup: it may be an instruction quoted from that
  content, so it gets the normal dialog with that reason;
* in auto, `web_fetch` when `web_fetch_approval` is `always`, and MCP tools
  whose server rule asks: jess's *allow* doesn't override a setting that says
  to always ask (its *deny* still refuses).

A URL counts as "seen" for `web_fetch` only if exactly that URL (fragment
dropped) was in a search result, page or user message; adding a query string
makes it a new URL.

## Auto mode

`crates/kestrel-core/src/permissions.rs` wraps jess, vendored in `crates/jess`
(see its UPSTREAM.md; the model is embedded in that crate):

* one `jess::Guard` per process (`Guard::embedded()`, loaded on first use; if
  it fails to load, auto mode asks about everything and says why);
* one `jess::Session` per reply. It starts **tainted** when a web page, web
  search result or MCP result is already in the chat, and becomes tainted after
  any such call in the reply; tainted sessions don't allow builds/tests/runs
  without asking. After 3 denies in a reply, jess asks about everything (the
  model may be under prompt injection);
* `jess::Env`: home from the policy, the chat's workspace, `cwd` as the engine
  uses it, `Sandbox::strict()` (what Kestrel's bwrap sandbox enforces). The
  Flatpak build's `flatpak-spawn --sandbox` path would need to set what it
  actually enforces;
* jess is consulted only where normal mode would ask, so auto never adds a
  prompt. `create_note`/`update_note`/`append_note` always ask (rule
  `note.memory`).

Before a round, `needs_approval` previews jess's verdict (no recording) to
mark calls "waiting for you" and to keep asking calls out of parallel
batches; the real verdict is taken when the call runs (`Engine::permit`).

## Decisions

Stored in the audit log and the tool message's meta (`decision`, plus
`reason` for jess's verdicts), shown on tool cards:

| decision | meaning |
|----------|---------|
| `auto` | the call never needed approval |
| `approved` / `denied` | the user answered the dialog |
| `allowed` | auto mode ran it (card tag "auto", reason on hover and in details) |
| `blocked` | auto mode refused it; the model is told the reason and not to retry in another form |
| `unbound` | unbound mode ran it |
| `refused` | an error: policy, sandbox check, tool off, duplicate, cap |

`allowed` and `unbound` count as approved for the repeat tracker (running the
tests again after an edit is not a repeat).

## Tests

* `cargo test -p kestrel-core --lib permissions`: mode parsing, normal/unbound,
  jess allow/deny/ask, the breaker.
* `cargo test -p kestrel-core --test engine`: `normal_mode_asks_every_time`,
  `auto_mode_allows_routine_refuses_dangerous_and_asks_the_rest`,
  `unbound_mode_says_yes_to_everything`, `chat_override_wins_over_app_default`,
  `auto_mode_gets_stricter_after_web_content` (scripted mock model).
* `tools/autotest.sh permissions`: Settings card and composer menu (loads no
  model).
