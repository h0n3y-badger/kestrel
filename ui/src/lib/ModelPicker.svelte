<script>
  // Model selector in the chat navbar (Open WebUI style): the model name as a
  // button, a searchable list underneath with size, fit and loaded state.
  import { app } from './state.svelte.js';
  import { gb } from './format.js';
  import Icon from './Icon.svelte';

  let { value, models = [], disabled = false, onpick } = $props();
  let open = $state(false);
  let q = $state('');
  let root = $state();
  let hi = $state(0);

  const fitTag = { gpu: ['ok', 'GPU'], split: ['warn', 'GPU+RAM'], cpu: ['warn', 'CPU'], too_big: ['bad', 'too big'] };
  let shown = $derived(q.trim() ? models.filter((m) => m.name.toLowerCase().includes(q.trim().toLowerCase())) : models);
  let label = $derived(value ? value.split('/').pop() : 'Select a model');

  function toggle() {
    if (disabled) return;
    open = !open;
    q = '';
    hi = Math.max(0, models.findIndex((m) => m.name === value));
  }
  function pick(name) {
    open = false;
    if (name !== value) onpick(name);
  }
  function key(e) {
    if (e.key === 'ArrowDown') (hi = Math.min(shown.length - 1, hi + 1)), e.preventDefault();
    else if (e.key === 'ArrowUp') (hi = Math.max(0, hi - 1)), e.preventDefault();
    else if (e.key === 'Enter' && shown[hi]) pick(shown[hi].name);
    else if (e.key === 'Escape') open = false;
  }
  function outside(e) {
    if (open && root && !root.contains(e.target)) open = false;
  }
  function focus(el) {
    el.focus();
  }
</script>

<svelte:window onclick={outside} />

<div class="picker" bind:this={root}>
  <button class="trigger" onclick={toggle} {disabled} aria-haspopup="listbox" aria-expanded={open} aria-label="Model" title={value}>
    <span class="nm">{label}</span>
    <Icon name="chevronDown" size={16} />
  </button>
  {#if open}
    <div class="pop" role="listbox">
      <label class="search row">
        <Icon name="search" size={15} />
        <input placeholder="Search models" bind:value={q} onkeydown={key} oninput={() => (hi = 0)} use:focus />
      </label>
      <div class="list scroll">
        {#each shown as m, i (m.name)}
          {@const r = app.running.find((x) => x.name === m.name)}
          <button class="opt" class:sel={m.name === value} class:hi={i === hi} data-model={m.name} role="option" aria-selected={m.name === value} onclick={() => pick(m.name)} onmouseenter={() => (hi = i)}>
            <span class="av">{m.name.split('/').pop().slice(0, 1).toUpperCase()}</span>
            <span class="col txt">
              <span class="n">{m.name}</span>
              <span class="meta">{[m.details?.parameter_size, m.details?.quantization_level, gb(m.disk?.total_bytes ?? m.size)].filter(Boolean).join(' · ')}</span>
            </span>
            {#if r}<span class="tag ok">loaded</span>{:else if m.fit}<span class="tag {fitTag[m.fit][0]}">{fitTag[m.fit][1]}</span>{/if}
            {#if m.name === value}<span class="chk"><Icon name="check" size={15} /></span>{/if}
          </button>
        {:else}
          <p class="faint small none">{models.length ? 'No match.' : 'No models installed. Use Get models.'}</p>
        {/each}
      </div>
    </div>
  {/if}
</div>

<style>
  .picker { position: relative; min-width: 0; }
  .trigger {
    display: flex; align-items: center; gap: 6px; background: none; border: none; padding: 5px 8px 5px 10px;
    font-size: 16px; font-weight: 600; letter-spacing: -0.015em; border-radius: var(--radius-lg); max-width: 420px; color: var(--text);
  }
  .trigger:hover:not(:disabled) { background: var(--bg-3); }
  .trigger :global(.ic) { color: var(--text-3); }
  .nm { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .pop {
    position: absolute; top: calc(100% + 6px); left: 0; z-index: 45; width: 420px; max-width: 80vw;
    background: var(--bg-2); border: 1px solid var(--line-2); border-radius: var(--radius-xl); box-shadow: var(--shadow); padding: 6px;
  }
  .search { gap: 8px; padding: 2px 10px; color: var(--text-3); border-bottom: 1px solid var(--line); margin-bottom: 4px; }
  .search input { flex: 1; background: none; border: none; padding: 8px 0; }
  .list { max-height: 360px; display: flex; flex-direction: column; gap: 1px; }
  .opt {
    display: flex; align-items: center; gap: 10px; width: 100%; text-align: left; background: none; border: none;
    padding: 7px 10px; border-radius: var(--radius-lg);
  }
  .opt.hi, .opt:hover:not(:disabled) { background: var(--bg-4); }
  .av {
    width: 26px; height: 26px; border-radius: 50%; flex: none; display: grid; place-items: center;
    background: var(--accent-bg); color: var(--accent); font-weight: 650; font-size: 12px;
  }
  .txt { gap: 0; flex: 1; min-width: 0; }
  .n { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-size: 13.5px; }
  .meta { font-size: 11.5px; color: var(--text-3); }
  .chk { color: var(--accent); }
  .none { padding: 8px 10px; margin: 0; }
</style>
