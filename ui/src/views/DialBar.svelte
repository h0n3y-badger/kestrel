<script>
  // Sampling controls under the conversation. Moving a dial sets a per-chat
  // override (applies from the next message); ↺ falls back to preset/model value.
  import Dial from '../lib/Dial.svelte';
  import ToolsMenu from './ToolsMenu.svelte';

  let { chat, presets = [], modelSettings, modelInfo, onoverrides } = $props();
  let more = $state(false);

  const dials = [
    { key: 'temperature', label: 'Temperature', min: 0, max: 2, step: 0.05, fmt: (v) => Number(v).toFixed(2) },
    { key: 'top_p', label: 'Top P', min: 0, max: 1, step: 0.01, fmt: (v) => Number(v).toFixed(2) },
    { key: 'top_k', label: 'Top K', min: 0, max: 200, step: 1, fmt: (v) => v },
    { key: 'min_p', label: 'Min P', min: 0, max: 0.5, step: 0.01, fmt: (v) => Number(v).toFixed(2) },
    { key: 'repeat_penalty', label: 'Repeat penalty', min: 0.8, max: 2, step: 0.01, fmt: (v) => Number(v).toFixed(2) },
  ];

  let preset = $derived(presets.find((p) => p.id === chat?.preset_id)?.value?.sampling ?? {});
  function inherited(k) {
    if (preset[k] != null) return [preset[k], 'preset'];
    if (modelSettings?.sampling?.[k] != null) return [modelSettings.sampling[k], 'model'];
    if (modelInfo?.defaults?.[k] != null) return [modelInfo.defaults[k], 'ollama'];
    return [null, 'ollama'];
  }

  function set(k, v) {
    onoverrides({ ...(chat.overrides ?? {}), [k]: v });
  }
  function reset(k) {
    const o = { ...(chat.overrides ?? {}) };
    delete o[k];
    onoverrides(o);
  }

  let thinkValues = $derived(modelInfo?.thinking?.values ?? (modelInfo?.capabilities?.includes('thinking') ? [false, true] : null));
  let thinkNow = $derived(chat?.overrides?.think ?? inherited('think')[0] ?? modelInfo?.thinking?.default ?? null);
  let overriddenCount = $derived(Object.keys(chat?.overrides ?? {}).filter((k) => k !== 'tools').length);
</script>

{#if chat}
  <div class="dialbar">
    <div class="row main">
      <div class="first"><Dial {...dials[0]} value={chat.overrides?.temperature ?? null} inherited={inherited('temperature')[0]} source={inherited('temperature')[1]} onchange={(v) => set('temperature', v)} onreset={() => reset('temperature')} /></div>
      {#if thinkValues}
        <div class="think row">
          <span class="lbl">Thinking</span>
          <div class="seg">
            {#each thinkValues as v}
              <button class:on={thinkNow === v} onclick={() => set('think', v)}>{v === true ? 'on' : v === false ? 'off' : v}</button>
            {/each}
          </div>
          {#if chat.overrides?.think != null}<button class="ghost small" title="Use the model default" onclick={() => reset('think')}>↺</button>{/if}
        </div>
      {/if}
      <div class="grow"></div>
      {#if overriddenCount}<span class="tag accent" title="This chat overrides {overriddenCount} setting(s)">{overriddenCount} override{overriddenCount > 1 ? 's' : ''}</span>{/if}
      <ToolsMenu {chat} {modelInfo} {onoverrides} />
      <button class="ghost small" onclick={() => (more = !more)}>{more ? 'Fewer' : 'More'} controls</button>
    </div>
    {#if more}
      <div class="grid">
        {#each dials.slice(1) as d}
          <Dial {...d} value={chat.overrides?.[d.key] ?? null} inherited={inherited(d.key)[0]} source={inherited(d.key)[1]} onchange={(v) => set(d.key, v)} onreset={() => reset(d.key)} />
        {/each}
      </div>
    {/if}
  </div>
{/if}

<style>
  .dialbar { padding: 6px 2px 4px; }
  .main { gap: 18px; }
  .first { width: 240px; }
  .think { gap: 8px; }
  .lbl { font-size: 12px; color: var(--text-2); }
  .seg { display: flex; border: 1px solid var(--line); border-radius: 6px; overflow: hidden; }
  .seg button { border: none; border-radius: 0; padding: 3px 10px; font-size: 12px; background: var(--bg); }
  .seg button.on { background: var(--think); color: #17131f; font-weight: 600; }
  .grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(180px, 1fr)); gap: 6px 18px; padding-top: 6px; }
</style>
