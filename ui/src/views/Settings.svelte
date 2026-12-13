<script>
  import { onMount } from 'svelte';
  import { api } from '../lib/api.js';
  import { app, refreshSettings, refreshModels, toast } from '../lib/state.svelte.js';
  import WebSettings from './WebSettings.svelte';
  import McpSettings from './McpSettings.svelte';
  import HarnessSettings from './HarnessSettings.svelte';
  import HfTokenCard from './HfTokenCard.svelte';
  import RuntimeSettings from './RuntimeSettings.svelte';
  import BasaltSettings from './BasaltSettings.svelte';

  import Icon from '../lib/Icon.svelte';

  const TABS = [['general', 'General', 'settings'], ['harness', 'Harness', 'layers'], ['web', 'Web search', 'globe'], ['mcp', 'MCP servers', 'plug']];

  let s = $state(null);
  let saved = $state('');
  let denyText = $state('');
  let newDir = $state('');
  let dirty = $derived(s && (JSON.stringify(s) !== saved || denyText !== s.policy.read_deny.join('\n')));
  let embedModels = $derived(app.models.filter((m) => /embed|bge|nomic|minilm|e5/i.test(m.name)));

  async function load() {
    s = await api.settings();
    saved = JSON.stringify(s);
    denyText = s.policy.read_deny.join('\n');
  }

  async function save() {
    s.policy.read_deny = denyText.split('\n').map((l) => l.trim()).filter(Boolean);
    try {
      await api.saveSettings($state.snapshot(s));
      saved = JSON.stringify(s);
      await refreshSettings();
      refreshModels();
      toast('Settings saved.');
    } catch (e) {
      toast(String(e));
    }
  }

  /** The backend already saved `patch` (e.g. removing the selected runtime): apply it without making the page dirty. */
  function externallySaved(patch) {
    Object.assign(s, patch);
    saved = JSON.stringify(Object.assign(JSON.parse(saved), patch));
  }

  async function resetDeny() {
    denyText = (await api.defaultDenylist()).join('\n');
  }

  function addDir() {
    const d = newDir.trim();
    if (d && !s.policy.write_allow.includes(d)) s.policy.write_allow = [...s.policy.write_allow, d];
    newDir = '';
  }

  onMount(load);
</script>

{#if s}
  <div class="settings scroll">
    <div class="layout">
      <nav class="tabs col">
        <h2>Settings</h2>
        {#each TABS as [id, label, icon]}
          <button class="tab" class:on={(app.settingsTab ?? 'general') === id} onclick={() => (app.settingsTab = id)}><Icon name={icon} size={16} />{label}</button>
        {/each}
      </nav>
    <div class="inner col">
      <div class="row head">
        <h3 class="grow">{TABS.find((t) => t[0] === (app.settingsTab ?? 'general'))?.[1]}</h3>
        {#if dirty}<span class="faint small">Unsaved changes</span>{/if}
        <button class="primary" onclick={save} disabled={!dirty}>Save</button>
      </div>

      {#if app.settingsTab === 'web'}
        <WebSettings {s} />
      {:else if app.settingsTab === 'mcp'}
        <McpSettings {s} />
      {:else if app.settingsTab === 'harness'}
        <HarnessSettings {s} />
      {:else}

      <div class="card pad col">
        <div class="section-title">Backend</div>
        <div class="row seg">
          <button class:on={s.backend === 'llamacpp'} onclick={() => (s.backend = 'llamacpp')}>llama.cpp (llama-server)</button>
          <button class:on={s.backend === 'ollama'} onclick={() => (s.backend = 'ollama')}>Ollama</button>
          <button class:on={s.backend === 'basalt'} onclick={() => (s.backend = 'basalt')}>Basalt</button>
        </div>
        <div class="grid2">
          <label>Keep models loaded for <input bind:value={s.keep_alive} placeholder="30m, 2h, -1 = forever" /></label>
          <label>VRAM to keep free (MiB) <input type="number" min="0" step="128" bind:value={s.vram_headroom_mib} /></label>
        </div>
        {#if s.backend === 'llamacpp'}
          <div class="sub"><RuntimeSettings {s} onremoved={externallySaved} /></div>
          <div class="grid2 sub">
            <label>Download models to <input class="mono" bind:value={s.models_dir} placeholder={app.backend?.models_dir ?? ''} /></label>
            <label>Models loaded at once <input type="number" min="1" max="8" bind:value={s.max_loaded_models} /></label>
            <label>Auto context: never below (tokens) <input type="number" min="512" step="1024" bind:value={s.fit_ctx_min} /></label>
            <label>Default KV cache type
              <select bind:value={s.kv_type}><option value="f16">f16 (exact)</option><option value="q8_0">q8_0 (half the memory)</option><option value="q4_0">q4_0 (quarter, lossy)</option></select>
            </label>
            <label>When the thinking budget runs out
              <select bind:value={s.thinking_budget_action}><option value="answer">end thinking, let it answer</option><option value="stop">stop the reply</option></select>
            </label>
          </div>
          <div class="row wrap">
            <label class="chk"><input type="checkbox" bind:checked={s.spec_ngram} /> n-gram speculative decoding by default (lossless)</label>
            <label class="chk"><input type="checkbox" bind:checked={s.use_ollama_store} /> Also use models from Ollama's store (in place, no copy)</label>
          </div>
        {:else if s.backend === 'ollama'}
          <div class="grid2">
            <label>Ollama server <input bind:value={s.ollama_host} /></label>
            <div class="faint small">Ollama {app.ollamaVersion || app.backend?.ollama || '(not reachable)'}</div>
          </div>
        {:else}
          <BasaltSettings {s} />
        {/if}
        <div class="faint small">The headroom covers the desktop and is llama.cpp's fit margin.</div>
      </div>

      <HfTokenCard ollama={s.backend === 'ollama'} />

      <div class="card pad col">
        <div class="section-title">Model tools (offered only to models with tool support)</div>
        <div class="row wrap">
          <label class="chk"><input type="checkbox" bind:checked={s.tools_memory} /> Search notes (memory)</label>
          <label class="chk"><input type="checkbox" bind:checked={s.tools_notes_write} /> Create/edit notes (asks each time)</label>
          <label class="chk"><input type="checkbox" bind:checked={s.tools_fs_read} /> Read files</label>
          <label class="chk"><input type="checkbox" bind:checked={s.tools_fs_write} /> Write files (asks each time, allowlist only)</label>
          <label class="chk"><input type="checkbox" bind:checked={s.shell.enabled} /> Shell commands (asks each time, sandboxed)</label>
          <label class="chk"><input type="checkbox" bind:checked={s.tools_web} /> Web search and page reading (<a href="#web" onclick={(e) => { e.preventDefault(); app.settingsTab = 'web'; }}>settings</a>)</label>
          {#if s.tools_core !== undefined}<label class="chk"><input type="checkbox" bind:checked={s.tools_core} /> Planning and calculator (update_plan, calculate)</label>{/if}
        </div>
        {#if s.harness}<span class="faint small">These are the defaults. Each mode can turn groups on or off for its chats (<a href="#harness" onclick={(e) => { e.preventDefault(); app.settingsTab = 'harness'; }}>Harness</a>), and each chat can too (Tools button).</span>{/if}

        <div class="sub col">
          <b>Write allowlist</b>
          <span class="faint small">Files can only be written inside these directories, and each write needs your approval after seeing the diff.</span>
          {#each s.policy.write_allow as d, i}
            <div class="row"><code class="grow">{d}</code><button class="ghost small" onclick={() => (s.policy.write_allow = s.policy.write_allow.filter((_, j) => j !== i))}>Remove</button></div>
          {:else}
            <span class="tag warn">empty: every write is refused</span>
          {/each}
          <div class="row"><input class="grow" placeholder="~/Projects/scratch" bind:value={newDir} onkeydown={(e) => e.key === 'Enter' && addDir()} /><button onclick={addDir}>Add</button></div>
        </div>

        <div class="sub col">
          <div class="row"><b class="grow">Read denylist</b><button class="ghost small" onclick={resetDeny}>Reset to defaults</button></div>
          <span class="faint small">One path or glob per line; ~ is your home. A plain path also covers everything inside it. Denied paths are hidden from listings and searches, can't be read or written, and are masked inside the shell sandbox.</span>
          <textarea rows="12" class="mono" bind:value={denyText}></textarea>
        </div>

        <div class="sub col">
          <b>Shell sandbox</b>
          <span class="faint small">bubblewrap: read-only filesystem, no network, private /tmp, /run hidden, no privilege escalation (doas/sudo are refused).</span>
          <div class="grid3">
            <label>Working directory <input bind:value={s.shell.cwd} /></label>
            <label>Time limit (s) <input type="number" min="1" bind:value={s.shell.timeout_secs} /></label>
            <label>Output cap (bytes) <input type="number" min="1024" step="1024" bind:value={s.shell.max_output_bytes} /></label>
            <label>Private /tmp (MB) <input type="number" min="1" bind:value={s.shell.tmp_size_mb} /></label>
            <label>Memory limit (MB) <input type="number" min="64" bind:value={s.shell.max_memory_mb} /></label>
            <label>Extra processes <input type="number" min="8" bind:value={s.shell.max_extra_processes} /></label>
          </div>
        </div>
      </div>

      <div class="card pad col">
        <div class="section-title">Runaway safeguards</div>
        <div class="grid3">
          <label>Thinking budget per block (0 = none) <input type="number" min="0" step="256" bind:value={s.budgets.thinking_tokens} /></label>
          <label>Reply budget (tokens, 0 = none) <input type="number" min="0" step="256" bind:value={s.budgets.total_tokens} /></label>
          <label>Tool calls per reply <input type="number" min="0" bind:value={s.budgets.tool_calls} /></label>
          <label>Time limit per reply (s, 0 = none) <input type="number" min="0" bind:value={s.budgets.wall_seconds} /></label>
        </div>
        <span class="faint small">The thinking budget applies to each thinking block (each tool round starts a new one); the reply budget counts thinking and answer across all rounds. Models can set their own limits (Models → Thinking and reply limits, or ⚙ in the chat header), and so can modes.</span>
        {#if s.budgets.total_tokens > 0 && (s.budgets.thinking_tokens === 0 || s.budgets.thinking_tokens >= s.budgets.total_tokens)}
          <span class="tag warn">The reply budget ({s.budgets.total_tokens}) stops a reply before the thinking budget ({s.budgets.thinking_tokens || 'unlimited'}) runs out.</span>
        {/if}
        <label class="chk"><input type="checkbox" bind:checked={s.repetition.enabled} /> Stop on repetition (loops, repeated sentences, restating the same opening)</label>
        <div class="grid3">
          <label>Loop: min repeats <input type="number" min="2" bind:value={s.repetition.min_loop_repeats} /></label>
          <label>Loop: min length (words) <input type="number" min="8" bind:value={s.repetition.min_loop_units} /></label>
          <label>Same sentence (thinking) <input type="number" min="2" bind:value={s.repetition.max_same_sentence} /></label>
          <label>Same sentence (answer) <input type="number" min="2" bind:value={s.repetition.max_same_sentence_answer} /></label>
          <label>Same opening (thinking) <input type="number" min="2" bind:value={s.repetition.max_same_opening_thinking} /></label>
          <label>Same opening (answer) <input type="number" min="2" bind:value={s.repetition.max_same_opening_answer} /></label>
        </div>
      </div>

      <div class="card pad col">
        <div class="section-title">Memory and display</div>
        <label>Embedding model for memory search (optional; full-text search always runs)
          <select bind:value={s.embedding_model}>
            <option value="">none (full-text only)</option>
            {#each embedModels as m}<option value={m.name}>{m.name}</option>{/each}
            {#if s.embedding_model && !embedModels.some((m) => m.name === s.embedding_model)}<option value={s.embedding_model}>{s.embedding_model}</option>{/if}
          </select>
        </label>
        <label class="chk"><input type="checkbox" bind:checked={s.hide_thinking} /> Collapse thinking panels by default</label>
      </div>
      {/if}
    </div>
    </div>
  </div>
{/if}

<style>
  .settings { height: 100%; }
  .layout { display: flex; gap: 28px; max-width: 1180px; margin: 0 auto; padding: 22px 26px 50px; align-items: flex-start; }
  .tabs { width: 200px; flex: none; gap: 2px; position: sticky; top: 0; }
  .tabs h2 { margin: 2px 10px 14px; font-size: 20px; }
  .tab { display: flex; align-items: center; gap: 10px; text-align: left; background: none; border: none; color: var(--text-2); padding: 7px 10px; border-radius: var(--radius-lg); }
  .tab:hover:not(:disabled) { background: var(--bg-3); color: var(--text); }
  .tab.on { background: var(--bg-3); color: var(--text); }
  .inner { flex: 1; min-width: 0; gap: 14px; }
  .head { min-height: 38px; }
  .head h3 { margin: 0; font-size: 17px; }
  .pad { padding: 14px 16px; gap: 10px; }
  .sub { border-top: 1px solid var(--line); padding-top: 10px; gap: 6px; }
  .grid2 { display: grid; grid-template-columns: 1fr 1fr; gap: 10px 22px; }
  .grid3 { display: grid; grid-template-columns: repeat(3, 1fr); gap: 10px 22px; }
  label { display: flex; flex-direction: column; gap: 4px; font-size: 13px; }
  label.chk { flex-direction: row; align-items: center; gap: 7px; }
  .wrap { flex-wrap: wrap; gap: 6px 22px; }
  textarea { width: 100%; }
  code { padding: 4px 8px; background: var(--bg); border-radius: 5px; }
  .seg { gap: 0; border: 1px solid var(--line); border-radius: 6px; overflow: hidden; align-self: flex-start; }
  .seg button { border: none; border-radius: 0; background: var(--bg); }
  .seg button.on { background: var(--accent); color: var(--accent-ink); font-weight: 600; }
  .tabs { align-self: flex-start; }
</style>
