<script>
  // The chat's workspace folder (overrides.workspace): set / clear, checked by the
  // core (canonical ~-path, project file, inside the write allowlist or not).
  // Used in the Controls panel and in the composer's workspace chip.
  import { untrack } from 'svelte';
  import { api } from '../lib/api.js';
  import { app, patchSettings, toast } from '../lib/state.svelte.js';
  import Icon from '../lib/Icon.svelte';

  let { chat, onoverrides, autofocus = false } = $props();

  let ws = $derived(chat.overrides?.workspace ?? '');
  let text = $state(untrack(() => chat.overrides?.workspace ?? ''));
  let check = $state(null); // WorkspaceCheck of `checked`
  let checked = $state('');
  let busy = $state(false);
  let allowing = $state(false);
  let typed = $derived(text.trim() !== ws);

  // Re-check whenever the stored workspace changes (another editor, chat switch).
  $effect(() => {
    const w = ws;
    untrack(() => {
      text = w;
      if (!w) (check = null), (checked = '');
      else if (w !== checked) run(w);
    });
  });

  async function run(path) {
    busy = true;
    try {
      check = await api.checkWorkspace(path);
      checked = path;
    } catch (e) {
      check = { path, exists: false, writable: false, project_file: null, error: String(e) };
      checked = path;
    } finally {
      busy = false;
    }
    return check;
  }

  function problem(c) {
    if (!c) return '';
    if (c.error) return c.error;
    if (!c.exists) return 'No such folder.';
    return '';
  }

  async function set() {
    const p = text.trim();
    if (!p) return clear();
    const c = await run(p);
    if (problem(c)) return;
    const o = { ...(chat.overrides ?? {}), workspace: c.path };
    text = checked = c.path;
    onoverrides(o);
  }

  function clear() {
    const o = { ...(chat.overrides ?? {}) };
    delete o.workspace;
    text = '';
    check = null;
    checked = '';
    onoverrides(o);
  }

  async function allowWrites() {
    const p = check.path;
    allowing = true;
    try {
      await patchSettings((s) => {
        if (!s.policy.write_allow.includes(p)) s.policy.write_allow = [...s.policy.write_allow, p];
      });
      await run(checked);
      toast(`Added ${p} to the write allowlist. Each write still asks first.`);
    } catch (e) {
      toast(String(e));
    } finally {
      allowing = false;
    }
  }

  function key(e) {
    if (e.key === 'Enter') set();
    if (e.key === 'Escape' && typed) (text = ws), e.stopPropagation();
  }
  function focus(el) {
    if (autofocus) el.focus();
  }
</script>

<div class="wsed col">
  <div class="row">
    <input class="mono grow" placeholder="~/Projects/my-app" bind:value={text} onkeydown={key} use:focus aria-label="Workspace folder" />
    {#if typed || !ws}
      <button class="small" onclick={set} disabled={busy || (!text.trim() && !ws)}>{busy ? 'Checking…' : 'Set'}</button>
    {:else}
      <button class="ghost small" onclick={clear} title="This chat has no workspace">Clear</button>
    {/if}
  </div>
  {#if check && checked === text.trim()}
    {#if problem(check)}
      <div class="small bad">{problem(check)}</div>
    {:else}
      <div class="status row small">
        <Icon name="folder" size={13} />
        {#if check.path === text.trim()}<span class="grow">Folder found</span>{:else}<code class="grow" title={check.path}>{check.path}</code>{/if}
        {#if check.project_file}<span class="tag ok" title="Goes into the system prompt (capped)">{check.project_file}</span>{:else}<span class="tag" title="None of AGENTS.md, CLAUDE.md, .kestrel.md found">no project file</span>{/if}
        {#if check.writable}<span class="tag ok" title="Inside the write allowlist: edits still ask each time">writable</span>{/if}
      </div>
      {#if !check.writable}
        <div class="warnbox col small">
          <span>Edits there need the folder in the write allowlist (Settings → General). Reading works without it.</span>
          <button class="small" onclick={allowWrites} disabled={allowing || !app.settings}>{allowing ? 'Adding…' : 'Allow writes here'}</button>
        </div>
      {/if}
      {#if typed}<div class="faint small">Not set yet: press Set.</div>{/if}
    {/if}
  {/if}
  <p class="faint small">The model is told about this folder and gets its AGENTS.md, CLAUDE.md or .kestrel.md.</p>
</div>

<style>
  .wsed { gap: 7px; }
  input { min-width: 0; font-size: 12.5px; }
  .status { gap: 6px; color: var(--text-3); flex-wrap: wrap; }
  .status code { color: var(--text); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-size: 12px; }
  .bad { color: var(--bad); }
  .warnbox { gap: 6px; padding: 8px 10px; border-radius: var(--radius-lg); background: var(--warn-bg); border: 1px solid var(--warn-line); color: var(--warn); }
  .warnbox button { align-self: flex-start; }
  p { margin: 0; }
</style>
