<script>
  // Settings → Harness: what Kestrel wraps around the model (docs/harness.md).
  // Edits go into `s` (the Settings view's copy) and are written by its Save button.
  // Modes: built-ins are listed with the user's edits applied; editing a built-in
  // stores a full copy in harness.modes (same id), Reset removes that copy.
  import { onMount } from 'svelte';
  import { api } from '../lib/api.js';
  import { toast } from '../lib/state.svelte.js';
  import { TOOL_GROUPS, BUDGET_FIELDS } from '../lib/harness.js';
  import Icon from '../lib/Icon.svelte';

  let { s } = $props();

  let builtins = $state(null); // ModeConfig[] (factory)
  let defaultBase = $state('');
  let loadError = $state('');
  let sel = $state('');
  let showDefault = $state(false);

  let h = $derived(s.harness);
  let mcpServers = $derived((s.mcp_servers ?? []).filter((m) => m.enabled));

  // Stable JSON (sorted keys), to tell an edited built-in from an untouched copy.
  function canon(v) {
    if (Array.isArray(v)) return `[${v.map(canon).join(',')}]`;
    if (v && typeof v === 'object') return `{${Object.keys(v).sort().map((k) => JSON.stringify(k) + ':' + canon(v[k])).join(',')}}`;
    return JSON.stringify(v ?? null);
  }

  let list = $derived.by(() => {
    if (!builtins || !h) return [];
    const mine = h.modes ?? [];
    const out = builtins.map((b) => {
      const e = mine.find((m) => m.id === b.id);
      return { mode: e ?? b, builtin: true, stored: !!e, edited: !!e && canon(e) !== canon(b) };
    });
    for (const m of mine) if (m.id && !builtins.some((b) => b.id === m.id)) out.push({ mode: m, builtin: false, stored: true, edited: false });
    return out;
  });
  let cur = $derived(list.find((v) => v.mode.id === sel) ?? null);
  let m = $derived(cur?.mode);

  onMount(async () => {
    try {
      [builtins, defaultBase] = await Promise.all([api.builtinModes(), api.defaultBasePrompt()]);
      sel = h?.default_mode && list.some((v) => v.mode.id === h.default_mode) ? h.default_mode : (builtins[0]?.id ?? '');
    } catch (e) {
      loadError = String(e);
    }
  });

  // The stored entry for a mode, creating the copy of a built-in on its first edit.
  function entry(id) {
    let e = h.modes.find((x) => x.id === id);
    if (!e) {
      const b = builtins.find((x) => x.id === id);
      h.modes = [...h.modes, JSON.parse(JSON.stringify(b))];
      e = h.modes.find((x) => x.id === id);
    }
    return e;
  }
  function setField(k, v) {
    entry(sel)[k] = v;
  }
  function setTool(k, v) {
    const e = entry(sel);
    e.tools = { ...(e.tools ?? {}), [k]: v };
  }
  function setMcp(name, v) {
    const e = entry(sel);
    const mcp = { ...(e.tools?.mcp ?? {}) };
    if (v == null) delete mcp[name];
    else mcp[name] = v;
    e.tools = { ...(e.tools ?? {}), mcp };
  }
  function setBudget(k, raw) {
    const e = entry(sel);
    const v = String(raw).trim() === '' ? null : Math.max(0, Math.round(Number(raw)));
    e.budgets = { ...(e.budgets ?? {}), [k]: Number.isFinite(v) ? v : null };
  }

  function resetMode(id) {
    h.modes = h.modes.filter((x) => x.id !== id);
  }

  function addMode() {
    let n = 1;
    let id;
    do id = `custom-${n++}`;
    while (list.some((v) => v.mode.id === id));
    const tools = Object.fromEntries(TOOL_GROUPS.map((g) => [g.key, null]));
    h.modes = [
      ...h.modes,
      { id, name: 'New mode', description: '', prompt: '', tools: { ...tools, mcp: {} }, budgets: { tool_calls: null, total_tokens: null, thinking_tokens: null, wall_seconds: null }, shell_writable: false },
    ];
    sel = id;
  }

  function deleteMode(id) {
    h.modes = h.modes.filter((x) => x.id !== id);
    if (h.default_mode === id) h.default_mode = 'chat';
    sel = 'chat';
  }

  function renameId(old, raw) {
    const id = raw.trim().toLowerCase().replace(/[^a-z0-9_-]+/g, '-').replace(/^-+|-+$/g, '');
    if (id === old) return;
    if (!id) return toast('A mode id needs letters or digits.');
    if (list.some((v) => v.mode.id === id)) return toast(`There is already a mode “${id}”.`);
    h.modes.find((x) => x.id === old).id = id;
    if (h.default_mode === old) h.default_mode = id;
    sel = id;
  }

  const appTool = (g) => !!g.app(s);
  const share = (v) => Math.round((v ?? 0.2) * 100);
</script>

{#snippet tri(value, inheritLabel, onset)}
  <div class="seg3" role="radiogroup">
    <button class:on={value == null} role="radio" aria-checked={value == null} onclick={() => onset(null)}>inherit <span class="il">{inheritLabel}</span></button>
    <button class:on={value === true} role="radio" aria-checked={value === true} onclick={() => onset(true)}>on</button>
    <button class:on={value === false} role="radio" aria-checked={value === false} onclick={() => onset(false)}>off</button>
  </div>
{/snippet}

{#if s.permission_mode != null}
  <div class="card pad col" data-card="permissions">
    <div class="section-title">Permissions</div>
    <span class="faint small">Who answers the tool calls that would ask: edits, shell commands, note changes, unlisted web pages, MCP tools that need approval. Each chat can pick its own in the composer.</span>
    <div class="seg3 perm" role="radiogroup" aria-label="Default permissions">
      <button class:on={s.permission_mode === 'normal'} role="radio" aria-checked={s.permission_mode === 'normal'} onclick={() => (s.permission_mode = 'normal')}>Normal</button>
      <button class:on={s.permission_mode === 'auto'} role="radio" aria-checked={s.permission_mode === 'auto'} onclick={() => (s.permission_mode = 'auto')}>Auto</button>
      <button class:on={s.permission_mode === 'unbound'} role="radio" aria-checked={s.permission_mode === 'unbound'} onclick={() => (s.permission_mode = 'unbound')}>Unbound</button>
    </div>
    <span class="faint small">
      {#if s.permission_mode === 'auto'}
        jess, Kestrel's built-in safety model (rules plus a small classifier, on the CPU), lets routine calls run, refuses dangerous ones and tells the model why, and asks you about the rest. Note changes always ask. After a web page or MCP result is in the chat it gets stricter. Calls it ran show an “auto” tag with its reason.
      {:else if s.permission_mode === 'unbound'}
        <span class="warnline">Every call runs without asking.</span> The path policy, always-denied paths and the shell sandbox (no network, writes only in the workspace) still apply.
      {:else}
        Asks you every time, as before.
      {/if}
    </span>
  </div>
{/if}

{#if !h}
  <div class="card pad faint">This version of the core has no harness settings.</div>
{:else}
  <div class="card pad col">
    <div class="section-title">Harness</div>
    <label class="chk"><input type="checkbox" bind:checked={h.enabled} /> Wrap the model in Kestrel's harness (system prompt, modes, tool guidance)</label>
    <span class="faint small">Off: chats get only your own system prompt and the app's tool settings, as before. The context management below works either way.</span>
    <div class="grid2">
      <label>Default mode for chats
        <select bind:value={h.default_mode} disabled={!list.length}>
          {#each list as v (v.mode.id)}<option value={v.mode.id}>{v.mode.name || v.mode.id}</option>{/each}
          {#if !list.some((v) => v.mode.id === h.default_mode)}<option value={h.default_mode}>{h.default_mode}</option>{/if}
        </select>
      </label>
      <label>Pinned notes: at most (characters) <input type="number" min="200" step="500" bind:value={h.pinned_max_chars} /></label>
    </div>
    <div class="row wrap">
      <label class="chk"><input type="checkbox" bind:checked={h.environment} /> Today's date, OS and home folder</label>
      <label class="chk"><input type="checkbox" bind:checked={h.pinned_notes} /> Pinned notes</label>
      <label class="chk"><input type="checkbox" bind:checked={h.project_files} /> Workspace project file (AGENTS.md, CLAUDE.md, .kestrel.md)</label>
      <label class="chk"><input type="checkbox" bind:checked={h.parallel_tools} /> Run calls that need no approval in parallel</label>
    </div>
  </div>

  <div class="card pad col">
    <div class="section-title">Context</div>
    <label class="chk"><input type="checkbox" bind:checked={h.context.auto_compact} /> Summarise older messages automatically (auto-compact)</label>
    <div class="grid2">
      <label>Auto-compact when the context is this full (%)
        <input type="number" min="30" max="95" step="5" disabled={!h.context.auto_compact} value={Math.round((h.context.compact_at ?? 0.75) * 100)} oninput={(e) => { const v = Number(e.currentTarget.value); if (v >= 30 && v <= 95) h.context.compact_at = v / 100; }} />
      </label>
      <div class="faint small note">Checked before every step, so it also catches one prompt that keeps working: its earlier steps are summarised, your request and the latest steps stay word for word. It skips a summary that would free less than about 10% of what is in the context.</div>
    </div>
    <label class="chk"><input type="checkbox" bind:checked={h.context.split_summaries} /> Summarise in parts when the messages don't fit in one request: each part on its own, then the parts merged (auto and "Compact now")</label>
    <div class="grid2">
      <label>One tool result may take at most (% of the context)
        <input type="number" min="5" max="60" step="5" value={share(h.context.tool_result_share)} oninput={(e) => { const v = Number(e.currentTarget.value); if (v > 0) h.context.tool_result_share = Math.min(0.9, v / 100); }} />
      </label>
      <div class="faint small note">Longer results are cut when they're stored, with a note telling the model how to read on. The full output stays in the audit log. Old tool results are dropped from the model's context first; summarising comes after that.</div>
    </div>
  </div>

  <div class="card pad col">
    <div class="row">
      <div class="section-title grow">Base prompt</div>
      {#if h.base_prompt.trim()}
        <span class="tag accent">custom</span>
        <button class="ghost small" onclick={() => (h.base_prompt = '')} title="Use the built-in base prompt again">↺ Reset to built-in</button>
      {:else}
        <span class="tag">built-in</span>
        <button class="small" onclick={() => (h.base_prompt = defaultBase)} disabled={!defaultBase}>Copy default to edit</button>
      {/if}
    </div>
    <span class="faint small">First in every harness prompt: who the model is and how it should work. Mode, tools, workspace and pinned notes follow; your own system prompt comes last and takes precedence.</span>
    {#if h.base_prompt.trim()}
      <textarea rows="10" class="mono" bind:value={h.base_prompt} aria-label="Base prompt"></textarea>
      <details bind:open={showDefault}><summary class="small faint">Built-in prompt (for reference)</summary><pre class="ref">{defaultBase}</pre></details>
    {:else}
      <pre class="ref">{defaultBase || (loadError ? '(not available)' : 'Loading…')}</pre>
    {/if}
  </div>

  <div class="card pad col">
    <div class="row">
      <div class="section-title grow">Modes</div>
      <button class="small" onclick={addMode} disabled={!builtins}><Icon name="plus" size={13} /> Add mode</button>
    </div>
    <span class="faint small">A mode is a prompt section, tool defaults and budgets for the chats that use it (Mode button in the composer). Budgets left blank use Settings → General.</span>
    {#if loadError}<div class="error-box small">{loadError}</div>{/if}
    <div class="modes">
      <nav class="mlist col">
        {#each list as v (v.mode.id)}
          <button class="mitem" class:on={sel === v.mode.id} onclick={() => (sel = v.mode.id)} data-mode={v.mode.id}>
            <span class="row"><span class="mn grow">{v.mode.name || v.mode.id}</span>
              {#if v.mode.id === h.default_mode}<span class="tag">default</span>{/if}
              {#if v.edited}<span class="tag accent">edited</span>{:else if !v.builtin}<span class="tag think">custom</span>{/if}
            </span>
            {#if v.mode.description}<span class="mdesc faint">{v.mode.description}</span>{/if}
          </button>
        {/each}
      </nav>

      {#if m}
        <div class="medit col">
          <div class="row">
            <input class="mname grow" value={m.name} oninput={(e) => setField('name', e.currentTarget.value)} aria-label="Mode name" placeholder="Name" />
            {#if cur.builtin}
              <code title="Chats refer to a mode by its id">{m.id}</code>
              {#if cur.stored}<button class="ghost small" onclick={() => resetMode(m.id)} title="Back to the factory version of this mode">↺ Reset</button>{/if}
            {:else}
              <input class="mid mono" value={m.id} onchange={(e) => renameId(m.id, e.currentTarget.value)} aria-label="Mode id" title="Id (chats refer to a mode by it): lowercase letters, digits, - and _" />
              <button class="danger small" onclick={() => deleteMode(m.id)}>Delete</button>
            {/if}
          </div>
          <label>Description (one line, shown in the Mode menu)
            <input value={m.description} oninput={(e) => setField('description', e.currentTarget.value)} />
          </label>
          <label>Prompt
            <textarea rows="7" class="mono" value={m.prompt} oninput={(e) => setField('prompt', e.currentTarget.value)}></textarea>
          </label>
          {#if m.id === 'plain'}<span class="faint small">Plain sends no harness prompt: chats in it get only your own system prompt, so this prompt isn't used.</span>{/if}

          <div class="sub col">
            <b class="small">Tools</b>
            <span class="faint small">A mode works within Settings → General: it can turn groups off, but not on where they're off there. A chat's own switch wins either way.</span>
            {#each TOOL_GROUPS as g}
              <div class="trirow row" class:capped={!appTool(g)}>
                <span class="grow">{g.label} <span class="faint small">{g.hint}</span></span>
                {#if !appTool(g)}<span class="tag warn" title="Settings → General is the ceiling: chats in this mode only get it when switched on per chat">off in Settings</span>{/if}
                {@render tri(m.tools?.[g.key] ?? null, `(${appTool(g) ? 'on' : 'off'})`, (v) => setTool(g.key, v))}
              </div>
            {/each}
            {#each mcpServers as srv}
              <div class="trirow row">
                <span class="grow mono">{srv.name} <span class="faint small">MCP</span></span>
                {@render tri(m.tools?.mcp?.[srv.name] ?? null, '(on)', (v) => setMcp(srv.name, v))}
              </div>
            {/each}
          </div>

          <div class="sub col">
            <b class="small">Budgets per reply <span class="faint small normal">(blank = Settings → General)</span></b>
            <div class="grid4">
              {#each BUDGET_FIELDS as f}
                <label>{f.label}
                  <input type="number" min="0" value={m.budgets?.[f.key] ?? ''} placeholder="inherit: {s.budgets?.[f.key] ?? '–'}" oninput={(e) => setBudget(f.key, e.currentTarget.value)} />
                </label>
              {/each}
            </div>
          </div>

          <label class="chk"><input type="checkbox" checked={!!m.shell_writable} onchange={(e) => setField('shell_writable', e.currentTarget.checked)} /> The shell may write inside the chat's workspace (only if it's in the write allowlist; still asks each time)</label>
        </div>
      {/if}
    </div>
  </div>
{/if}

<style>
  .pad { padding: 14px 16px; gap: 10px; }
  .sub { border-top: 1px solid var(--line); padding-top: 10px; gap: 6px; }
  .grid2 { display: grid; grid-template-columns: 1fr 1fr; gap: 10px 22px; align-items: start; }
  .grid4 { display: grid; grid-template-columns: repeat(auto-fit, minmax(120px, 1fr)); gap: 10px 14px; align-items: end; }
  .grid4 input, .grid2 input, .grid2 select { width: 100%; min-width: 0; }
  .normal { font-weight: 400; }
  label { display: flex; flex-direction: column; gap: 4px; font-size: 13px; }
  label.chk { flex-direction: row; align-items: center; gap: 7px; }
  .wrap { flex-wrap: wrap; gap: 6px 22px; }
  .note { padding-top: 20px; }
  textarea { width: 100%; resize: vertical; }
  pre.ref { margin: 0; padding: 10px 12px; background: var(--bg); border: 1px solid var(--line); border-radius: var(--radius); white-space: pre-wrap; word-break: break-word; max-height: 260px; overflow: auto; color: var(--text-2); font-size: 12px; }
  details summary { cursor: pointer; margin-bottom: 6px; }
  code { padding: 3px 8px; background: var(--bg); border-radius: 5px; color: var(--text-2); }

  .modes { display: flex; gap: 16px; align-items: flex-start; border-top: 1px solid var(--line); padding-top: 12px; }
  .mlist { width: 220px; flex: none; gap: 2px; }
  .mitem { display: flex; flex-direction: column; align-items: stretch; gap: 1px; text-align: left; background: none; border: none; padding: 7px 10px; border-radius: var(--radius-lg); }
  .mitem:hover:not(:disabled) { background: var(--bg-3); }
  .mitem.on { background: var(--bg-3); box-shadow: inset 2px 0 0 var(--accent); }
  .mitem .row { gap: 5px; }
  .mn { font-weight: 550; font-size: 13.5px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .mdesc { font-size: 11.5px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .medit { flex: 1; min-width: 0; gap: 10px; }
  .mname { font-size: 15px; font-weight: 600; }
  .mid { width: 150px; }
  .trirow { gap: 10px; font-size: 13px; padding: 1px 0; }
  .trirow.capped > .grow { color: var(--text-3); }
  .seg3 { display: flex; border: 1px solid var(--line-2); border-radius: var(--radius-pill); overflow: hidden; flex: none; }
  .seg3 button { border: none; border-radius: 0; padding: 2px 10px; font-size: 12px; background: transparent; color: var(--text-2); }
  .seg3 button:hover:not(:disabled) { background: var(--bg-4); border: none; }
  .seg3 button.on { background: var(--accent-bg); color: var(--accent); font-weight: 600; box-shadow: inset 0 0 0 1px rgba(250, 178, 131, .35); border-radius: var(--radius-pill); }
  .seg3 .il { color: var(--text-3); font-weight: 400; }
  .seg3 button.on .il { color: inherit; opacity: .7; }
  .seg3.perm { align-self: flex-start; }
  .seg3.perm button { padding: 4px 14px; font-size: 13px; }
  .warnline { color: var(--warn); }
  button.small { display: inline-flex; align-items: center; gap: 5px; }
</style>
