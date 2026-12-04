<script>
  // Named presets: sampling values and a system prompt, picked per chat.
  import { onMount } from 'svelte';
  import { api } from '../lib/api.js';
  import { toast } from '../lib/state.svelte.js';
  import Dial from '../lib/Dial.svelte';

  let presets = $state([]);
  let edit = $state(null); // {id, name, value}

  const samp = [
    { key: 'temperature', label: 'Temperature', min: 0, max: 2, step: 0.05, fmt: (v) => Number(v).toFixed(2) },
    { key: 'top_p', label: 'Top P', min: 0, max: 1, step: 0.01, fmt: (v) => Number(v).toFixed(2) },
    { key: 'top_k', label: 'Top K', min: 0, max: 200, step: 1, fmt: (v) => v },
    { key: 'min_p', label: 'Min P', min: 0, max: 0.5, step: 0.01, fmt: (v) => Number(v).toFixed(2) },
    { key: 'repeat_penalty', label: 'Repeat penalty', min: 0.8, max: 2, step: 0.01, fmt: (v) => Number(v).toFixed(2) },
    { key: 'presence_penalty', label: 'Presence penalty', min: 0, max: 2, step: 0.05, fmt: (v) => Number(v).toFixed(2) },
  ];

  async function load() {
    presets = await api.presets();
  }

  function newPreset() {
    edit = { id: null, name: 'New preset', value: { sampling: {}, system_prompt: '' } };
  }

  async function save() {
    if (!edit.name.trim()) return toast('Give the preset a name.');
    try {
      const id = await api.savePreset(edit.id, edit.name.trim(), $state.snapshot(edit.value));
      edit.id = id;
      await load();
      toast('Preset saved.');
    } catch (e) {
      toast(String(e));
    }
  }

  async function remove() {
    if (edit.id != null) await api.deletePreset(edit.id);
    edit = null;
    load();
  }

  onMount(load);
</script>

<section class="presets row">
  <div class="plist col">
    <button class="primary" onclick={newPreset}>New preset</button>
    {#each presets as p (p.id)}
      <button class="item" class:active={edit?.id === p.id} onclick={() => (edit = structuredClone($state.snapshot(p)))}>{p.name}</button>
    {:else}
      <p class="faint small">Presets bundle sampling values and a system prompt, e.g. “Precise code”, “Creative”. Pick one per chat.</p>
    {/each}
  </div>
  {#if edit}
    <div class="editor col grow">
      <input class="name" bind:value={edit.name} aria-label="Preset name" />
      <div class="grid3">
        {#each samp as d}
          <Dial {...d} value={edit.value.sampling[d.key] ?? null} source="model" onchange={(v) => (edit.value.sampling[d.key] = v)} onreset={() => delete edit.value.sampling[d.key]} />
        {/each}
      </div>
      <label for="psys">System prompt</label>
      <textarea id="psys" rows="6" bind:value={edit.value.system_prompt}></textarea>
      <p class="faint small">Unset values fall through to the model's settings. A chat can still override any of them with its dials.</p>
      <div class="row end">
        <button class="danger" onclick={remove}>Delete</button>
        <button class="primary" onclick={save}>Save preset</button>
      </div>
    </div>
  {/if}
</section>

<style>
  .presets { flex: 1; align-items: stretch; padding: 18px 22px; gap: 24px; }
  .plist { width: 220px; }
  .item { text-align: left; background: none; }
  .item.active { background: var(--bg-4); }
  .editor { max-width: 720px; gap: 12px; }
  .name { font-size: 16px; font-weight: 600; }
  .grid3 { display: grid; grid-template-columns: repeat(3, 1fr); gap: 10px 22px; }
  .end { justify-content: flex-end; }
  textarea { width: 100%; }
</style>
