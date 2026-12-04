<script>
  // Right-hand "Controls" panel (Open WebUI's chat controls): preset, system
  // prompt, workspace and sampling for this chat. Moving a dial sets a per-chat
  // override (applies from the next message); ↺ falls back to the preset/model value.
  import { untrack } from 'svelte';
  import Dial from '../lib/Dial.svelte';
  import Icon from '../lib/Icon.svelte';
  import { inherited as inh } from '../lib/overrides.js';
  import WorkspaceEditor from './WorkspaceEditor.svelte';
  import PromptPreview from './PromptPreview.svelte';

  let { chat, presets = [], modelSettings, modelInfo, onoverrides, onpreset, onsystem, onclose } = $props();
  let preview = $state(false);
  // Keys in overrides that aren't sampling parameters.
  const NOT_SAMPLING = ['tools', 'think', 'mode', 'workspace'];

  const dials = [
    { key: 'temperature', label: 'Temperature', min: 0, max: 2, step: 0.05, fmt: (v) => Number(v).toFixed(2) },
    { key: 'top_p', label: 'Top P', min: 0, max: 1, step: 0.01, fmt: (v) => Number(v).toFixed(2) },
    { key: 'top_k', label: 'Top K', min: 0, max: 200, step: 1, fmt: (v) => v },
    { key: 'min_p', label: 'Min P', min: 0, max: 0.5, step: 0.01, fmt: (v) => Number(v).toFixed(2) },
    { key: 'repeat_penalty', label: 'Repeat penalty', min: 0.8, max: 2, step: 0.01, fmt: (v) => Number(v).toFixed(2) },
    { key: 'presence_penalty', label: 'Presence penalty', min: 0, max: 2, step: 0.05, fmt: (v) => Number(v).toFixed(2) },
  ];

  let ctx = $derived({ chat, presets, modelSettings, modelInfo });
  // The chat view re-creates this panel per chat ({#key}), so this starts from the open chat.
  let system = $state(untrack(() => chat?.system_prompt ?? ''));
  let systemDirty = $derived(system !== (chat?.system_prompt ?? ''));
  let sampled = $derived(Object.keys(chat?.overrides ?? {}).filter((k) => !NOT_SAMPLING.includes(k)));

  function set(k, v) {
    onoverrides({ ...(chat.overrides ?? {}), [k]: v });
  }
  function reset(k) {
    const o = { ...(chat.overrides ?? {}) };
    delete o[k];
    onoverrides(o);
  }
  function resetAll() {
    const o = { ...(chat.overrides ?? {}) };
    for (const k of sampled) delete o[k];
    onoverrides(o);
  }
</script>

{#if chat}
  <aside class="controls">
    <header class="row">
      <h3 class="grow">Controls</h3>
      <button class="icon sm" onclick={onclose} aria-label="Close controls" title="Close"><Icon name="x" size={16} /></button>
    </header>
    <div class="body scroll col">
      <button class="viewprompt" onclick={() => (preview = true)} disabled={chat.id == null} title={chat.id == null ? 'Available once the chat has its first message' : 'The assembled system prompt and the tools offered'}>
        <Icon name="eye" size={15} /><span class="grow">View system prompt</span><Icon name="chevronRight" size={14} />
      </button>

      <section class="col">
        <div class="section-title">Preset</div>
        <select value={chat.preset_id ?? ''} onchange={(e) => onpreset(e.currentTarget.value)} aria-label="Preset">
          <option value="">No preset</option>
          {#each presets as p}<option value={p.id}>{p.name}</option>{/each}
        </select>
      </section>

      <section class="col">
        <div class="row"><div class="section-title grow">System prompt</div>{#if chat.system_prompt}<span class="tag accent">set</span>{/if}</div>
        <textarea rows="6" placeholder="Overrides the preset's and the model's system prompt" bind:value={system} aria-label="System prompt"></textarea>
        {#if systemDirty}
          <div class="row end">
            <button class="ghost small" onclick={() => (system = chat.system_prompt ?? '')}>Cancel</button>
            <button class="primary small" onclick={() => onsystem(system)}>Save prompt</button>
          </div>
          <p class="faint small">Changing it mid-chat means the next reply re-reads the whole conversation (no prompt cache).</p>
        {/if}
      </section>

      <section class="col workspace">
        <div class="row"><div class="section-title grow">Workspace</div>{#if chat.overrides?.workspace}<span class="tag accent">set</span>{/if}</div>
        <WorkspaceEditor {chat} {onoverrides} />
      </section>

      <section class="col dialbar">
        <div class="row">
          <div class="section-title grow">Advanced params</div>
          {#if sampled.length}<button class="ghost small" onclick={resetAll} title="Drop this chat's {sampled.length} override(s)">↺ Reset {sampled.length}</button>{/if}
        </div>
        <div class="first"><Dial {...dials[0]} value={chat.overrides?.temperature ?? null} inherited={inh('temperature', ctx)[0]} source={inh('temperature', ctx)[1]} onchange={(v) => set('temperature', v)} onreset={() => reset('temperature')} /></div>
        {#each dials.slice(1) as d}
          <Dial {...d} value={chat.overrides?.[d.key] ?? null} inherited={inh(d.key, ctx)[0]} source={inh(d.key, ctx)[1]} onchange={(v) => set(d.key, v)} onreset={() => reset(d.key)} />
        {/each}
        <p class="faint small">Applies from the next message, to this chat only.</p>
      </section>
    </div>
  </aside>
  {#if preview && chat.id != null}<PromptPreview chatId={chat.id} onclose={() => (preview = false)} />{/if}
{/if}

<style>
  .controls { width: 320px; flex: none; height: 100%; display: flex; flex-direction: column; border-left: 1px solid var(--line); background: var(--bg); }
  header { padding: 12px 12px 8px 18px; }
  h3 { margin: 0; font-size: 15px; }
  .body { flex: 1; padding: 6px 18px 20px; gap: 22px; }
  section { gap: 8px; }
  textarea { width: 100%; resize: vertical; font-size: 13px; }
  .end { justify-content: flex-end; }
  .dialbar { gap: 14px; }
  .viewprompt { display: flex; align-items: center; gap: 9px; width: 100%; text-align: left; padding: 8px 10px 8px 12px; border-radius: var(--radius-lg); background: var(--bg-2); border-color: var(--line-2); color: var(--text); font-size: 13px; }
  .viewprompt :global(.ic) { color: var(--text-3); }
  p { margin: 0; }
</style>
