<script>
  import { onMount } from 'svelte';
  import { api } from '../lib/api.js';
  import { app, refreshModels, toast } from '../lib/state.svelte.js';
  import { gb, ctxLabel } from '../lib/format.js';
  import Modal from '../lib/Modal.svelte';
  import VramBar from '../lib/VramBar.svelte';
  import Dial from '../lib/Dial.svelte';
  import Presets from './Presets.svelte';

  let selected = $state(null); // model name
  let info = $state(null);
  let s = $state(null); // ModelSettings being edited
  let saved = $state('');
  let report = $state(null);
  let busy = $state('');
  let del = $state(null); // DiskUsage preview
  let tab = $state('models');
  let timer;

  let row = $derived(app.models.find((m) => m.name === selected));
  let loaded = $derived(app.running.find((r) => r.name === selected));
  let dirty = $derived(s && JSON.stringify(s) !== saved);
  let loadParamsChanged = $derived(s && saved && ['num_ctx', 'num_gpu', 'num_batch', 'num_cpu_moe'].some((k) => JSON.parse(saved)[k] !== s[k]));

  async function pick(name) {
    selected = name;
    info = null;
    report = null;
    const m = app.models.find((x) => x.name === name);
    s = structuredClone($state.snapshot(m.settings));
    s.sampling ??= {};
    saved = JSON.stringify(s);
    info = await api.modelInfo(name).catch((e) => (toast(String(e)), null));
    estimate();
  }

  function estimate() {
    clearTimeout(timer);
    timer = setTimeout(async () => {
      if (!selected || !s) return;
      report = await api.estimateVram(selected, $state.snapshot(s)).catch(() => null);
    }, 150);
  }

  function setLoad(k, v) {
    s[k] = v;
    estimate();
  }

  async function save() {
    await api.saveModelSettings(selected, $state.snapshot(s));
    saved = JSON.stringify(s);
    await refreshModels();
    toast('Saved. Chats use these settings from their next message.');
  }

  async function load() {
    busy = 'load';
    try {
      if (dirty) await save();
      const r = await api.loadModel(selected);
      const cpu = r.size - r.size_vram;
      toast(cpu > 0 ? `Loaded with ${gb(cpu)} on the CPU.` : `Loaded fully on the GPU (${gb(r.size_vram)}).`);
      await refreshModels();
      estimate();
    } catch (e) {
      toast(`Load failed: ${e}`);
    } finally {
      busy = '';
    }
  }

  async function unload() {
    busy = 'unload';
    await api.unloadModel(selected).catch((e) => toast(String(e)));
    busy = '';
  }

  async function askDelete(name) {
    del = await api.deletePreview(name).catch((e) => (toast(String(e)), null));
  }

  async function doDelete() {
    const name = del.model;
    busy = 'delete';
    try {
      await api.deleteModel(name);
      toast(`Deleted ${name}, freed ${gb(del.freed_bytes, 2)}.`);
      if (selected === name || `${selected}:latest` === name) selected = null;
      del = null;
      await refreshModels();
    } catch (e) {
      toast(`Delete failed: ${e}`);
    } finally {
      busy = '';
    }
  }

  function fitMaxContext() {
    if (report?.max_ctx_that_fits) setLoad('num_ctx', report.max_ctx_that_fits);
  }

  const samp = [
    { key: 'temperature', label: 'Temperature', min: 0, max: 2, step: 0.05, fmt: (v) => Number(v).toFixed(2) },
    { key: 'top_p', label: 'Top P', min: 0, max: 1, step: 0.01, fmt: (v) => Number(v).toFixed(2) },
    { key: 'top_k', label: 'Top K', min: 0, max: 200, step: 1, fmt: (v) => v },
    { key: 'min_p', label: 'Min P', min: 0, max: 0.5, step: 0.01, fmt: (v) => Number(v).toFixed(2) },
    { key: 'repeat_penalty', label: 'Repeat penalty', min: 0.8, max: 2, step: 0.01, fmt: (v) => Number(v).toFixed(2) },
  ];

  onMount(refreshModels);
</script>

<div class="models">
  <aside class="list col">
    <div class="row tabs">
      <button class:on={tab === 'models'} onclick={() => (tab = 'models')}>Installed</button>
      <button class:on={tab === 'presets'} onclick={() => (tab = 'presets')}>Presets</button>
    </div>
    {#if tab === 'models'}
      {#if app.modelsError}<div class="error-box small">{app.modelsError}</div>{/if}
      <div class="scroll grow col">
        {#each app.models as m (m.name)}
          {@const r = app.running.find((x) => x.name === m.name)}
          <button class="item" class:active={selected === m.name} onclick={() => pick(m.name)}>
            <div class="row"><span class="n grow">{m.name}</span>{#if r}<span class="tag {r.size > r.size_vram ? 'warn' : 'ok'}">loaded</span>{/if}</div>
            <div class="faint small">{m.details.parameter_size} · {m.details.quantization_level || 'gguf'} · {gb(m.disk?.total_bytes ?? m.size)} on disk</div>
          </button>
        {:else}
          <p class="faint small">No models installed. Use <b>Get models</b>.</p>
        {/each}
      </div>
    {/if}
  </aside>

  {#if tab === 'presets'}
    <Presets />
  {:else if selected && s}
    <section class="detail scroll">
      <div class="inner col">
        <div class="row head">
          <h2 class="grow">{selected}</h2>
          {#if loaded}
            <span class="tag {loaded.size > loaded.size_vram ? 'warn' : 'ok'}">loaded · {gb(loaded.size_vram)} GPU{loaded.size > loaded.size_vram ? ` · ${gb(loaded.size - loaded.size_vram)} CPU` : ''} · ctx {ctxLabel(loaded.context_length)}</span>
            <button onclick={unload} disabled={!!busy}>Unload</button>
          {/if}
          <button class="primary" onclick={load} disabled={!!busy}>{busy === 'load' ? 'Loading…' : loaded ? (loadParamsChanged ? 'Save & reload' : 'Reload') : 'Load'}</button>
          <button class="danger" onclick={() => askDelete(selected)} disabled={!!busy}>Delete…</button>
        </div>
        {#if info}
          <div class="row tags">
            {#each info.capabilities as c}<span class="tag {c === 'thinking' ? 'think' : c === 'tools' ? 'accent' : ''}">{c}</span>{/each}
            <span class="faint small">{info.family} · {info.parameter_size} · {info.layers} layers · trained context {ctxLabel(info.ctx_train)}{info.is_moe ? ' · mixture of experts' : ''}{info.swa_window ? ` · sliding window ${info.swa_window}` : ''}</span>
          </div>
        {/if}

        <div class="card pad col">
          <div class="section-title">Memory (changes reload the model)</div>
          <div class="grid2">
            <div>
              <div class="row"><label class="grow" for="ctx">Context length</label><span class="mono">{s.num_ctx ? ctxLabel(s.num_ctx) : 'Ollama default (4k)'}</span></div>
              <input id="ctx" type="range" min="2048" max={info?.ctx_train || 131072} step="1024" value={s.num_ctx ?? 4096} oninput={(e) => setLoad('num_ctx', Number(e.currentTarget.value))} />
              <div class="row small">
                <button class="ghost small" onclick={() => setLoad('num_ctx', null)}>Default</button>
                <button class="ghost small" onclick={fitMaxContext} disabled={!report?.max_ctx_that_fits}>Largest that fits{report?.max_ctx_that_fits ? ` (${ctxLabel(report.max_ctx_that_fits)})` : ''}</button>
              </div>
            </div>
            <div>
              <div class="row"><label class="grow" for="ngl">GPU offload</label><span class="mono">{s.num_gpu == null ? 'automatic' : `${s.num_gpu} / ${info?.layers ?? '?'} layers`}</span></div>
              <input id="ngl" type="range" min="0" max={info?.layers ?? 100} step="1" value={s.num_gpu ?? info?.layers ?? 0} oninput={(e) => setLoad('num_gpu', Number(e.currentTarget.value))} />
              <div class="row small">
                <button class="ghost small" onclick={() => setLoad('num_gpu', null)}>Automatic</button>
                <span class="faint">0 = CPU only. Full + fits = fastest load.</span>
              </div>
            </div>
            <div>
              <label for="nb">Batch size (prompt processing)</label>
              <select id="nb" value={s.num_batch ?? ''} onchange={(e) => setLoad('num_batch', e.currentTarget.value === '' ? null : Number(e.currentTarget.value))}>
                <option value="">automatic</option>
                {#each [256, 512, 1024, 2048] as b}<option value={b}>{b}</option>{/each}
              </select>
            </div>
            {#if info?.is_moe}
              <div>
                <div class="row"><label class="grow" for="moe">Expert layers on CPU</label><span class="mono">{s.num_cpu_moe || 'none'}</span></div>
                <input id="moe" type="range" min="0" max={(info?.layers ?? 2) - 1} step="1" value={s.num_cpu_moe ?? 0} oninput={(e) => setLoad('num_cpu_moe', Number(e.currentTarget.value) || null)} />
                <div class="faint small">Faster than layer offload when a MoE model doesn't fit (+19–25% measured). Needs the patched Ollama; stock Ollama ignores it.</div>
              </div>
            {/if}
          </div>
          <VramBar {report} />
        </div>

        <div class="card pad col">
          <div class="section-title">Default sampling (chats and presets can override)</div>
          <div class="grid3">
            {#each samp as d}
              <Dial {...d} value={s.sampling[d.key] ?? null} inherited={info?.defaults?.[d.key] ?? null} source="ollama" onchange={(v) => (s.sampling[d.key] = v)} onreset={() => delete s.sampling[d.key]} />
            {/each}
            {#if info?.thinking?.values}
              <div>
                <label for="think">Thinking default</label>
                <select id="think" value={JSON.stringify(s.sampling.think ?? null)} onchange={(e) => { const v = JSON.parse(e.currentTarget.value); if (v === null) delete s.sampling.think; else s.sampling.think = v; }}>
                  <option value="null">model default ({String(info.thinking.default)})</option>
                  {#each info.thinking.values as v}<option value={JSON.stringify(v)}>{String(v)}</option>{/each}
                </select>
              </div>
            {/if}
          </div>
          <label for="sys">System prompt (used when the chat and preset have none)</label>
          <textarea id="sys" rows="3" value={s.system_prompt ?? ''} oninput={(e) => (s.system_prompt = e.currentTarget.value || null)}></textarea>
        </div>

        <div class="row end">
          {#if dirty}<span class="faint small">Unsaved changes</span>{/if}
          <button onclick={() => pick(selected)} disabled={!dirty}>Revert</button>
          <button class="primary" onclick={save} disabled={!dirty}>Save settings</button>
        </div>
      </div>
    </section>
  {:else}
    <section class="detail empty col"><p class="muted">Pick a model to see its settings and memory estimate.</p></section>
  {/if}
</div>

{#if del}
  <Modal title="Delete {del.model}?" onclose={() => (del = null)}>
    <div class="col">
      <div class="row big"><span class="grow">Size on disk</span><b>{gb(del.total_bytes, 2)}</b></div>
      <div class="row big"><span class="grow">Space freed by deleting</span><b class="freed">{gb(del.freed_bytes, 2)}</b></div>
      {#if del.shared_with.length}
        <p class="faint small">Some files are shared with {del.shared_with.join(', ')} and stay on disk.</p>
      {/if}
      <p class="faint small">Its saved settings are removed too. Chats that use it stay, but need another model.</p>
    </div>
    {#snippet actions()}
      <button onclick={() => (del = null)}>Cancel</button>
      <button class="danger" onclick={doDelete} disabled={busy === 'delete'}>{busy === 'delete' ? 'Deleting…' : `Delete and free ${gb(del.freed_bytes, 1)}`}</button>
    {/snippet}
  </Modal>
{/if}

<style>
  .models { display: flex; height: 100%; }
  .list { width: 300px; flex: none; border-right: 1px solid var(--line); padding: 10px; background: var(--bg-2); }
  .tabs { gap: 0; border: 1px solid var(--line); border-radius: 6px; overflow: hidden; }
  .tabs button { flex: 1; border: none; border-radius: 0; background: var(--bg); }
  .tabs button.on { background: var(--bg-4); }
  .item { display: block; text-align: left; background: none; border: 1px solid transparent; padding: 8px 9px; }
  .item.active { background: var(--bg-4); border-color: var(--line); }
  .n { font-weight: 500; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .detail { flex: 1; min-width: 0; }
  .inner { max-width: 940px; margin: 0 auto; padding: 18px 22px 40px; gap: 14px; }
  .head h2 { margin: 0; font-size: 18px; overflow: hidden; text-overflow: ellipsis; }
  .tags { flex-wrap: wrap; }
  .pad { padding: 14px 16px; gap: 12px; }
  .grid2 { display: grid; grid-template-columns: 1fr 1fr; gap: 14px 26px; }
  .grid3 { display: grid; grid-template-columns: repeat(3, 1fr); gap: 10px 22px; }
  .grid2 input[type='range'] { width: 100%; }
  .end { justify-content: flex-end; }
  .empty { align-items: center; justify-content: center; }
  .big { font-size: 15px; }
  .freed { color: var(--ok); }
  textarea { width: 100%; }
</style>
