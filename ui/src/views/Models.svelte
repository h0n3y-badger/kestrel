<script>
  import { onMount } from 'svelte';
  import { api } from '../lib/api.js';
  import { app, refreshModels, toast, isLlama, isBasalt } from '../lib/state.svelte.js';
  import { gb, ctxLabel } from '../lib/format.js';
  import Modal from '../lib/Modal.svelte';
  import MemoryBar from '../lib/MemoryBar.svelte';
  import Dial from '../lib/Dial.svelte';
  import Presets from './Presets.svelte';
  import ModelLimits from './ModelLimits.svelte';

  let selected = $state(null); // model name
  let info = $state(null);
  let s = $state(null); // ModelSettings being edited
  let saved = $state('');
  let plan = $state(null);
  let planning = $state(false);
  let busy = $state('');
  let del = $state(null); // delete preview
  let tab = $state('models');
  let showLog = $state(false);
  let log = $state([]);
  let importing = $state(null); // path being typed
  let filter = $state('');
  let timer;
  let logTimer;

  const LOAD_KEYS = ['num_ctx', 'num_gpu', 'num_batch', 'num_ubatch', 'num_cpu_moe', 'kv_type', 'flash_attn', 'spec_ngram', 'use_mmproj', 'mlock', 'extra_args'];

  let llama = $derived(isLlama());
  let basalt = $derived(isBasalt());
  // Kestrel runs basalt itself: context and KV go into the config it writes.
  let managedBasalt = $derived(basalt && app.settings?.basalt_managed !== false);
  let row = $derived(app.models.find((m) => m.name === selected));
  let loaded = $derived(app.running.find((r) => r.name === selected));
  let dirty = $derived(s && JSON.stringify(s) !== saved);
  let loadParamsChanged = $derived(s && saved && LOAD_KEYS.some((k) => JSON.stringify(JSON.parse(saved)[k] ?? null) !== JSON.stringify(s[k] ?? null)));
  let shown = $derived(app.models.filter((m) => !filter || m.name.toLowerCase().includes(filter.toLowerCase())));

  async function pick(name) {
    selected = name;
    info = null;
    plan = null;
    showLog = false;
    const m = app.models.find((x) => x.name === name);
    s = structuredClone($state.snapshot(m.settings));
    s.sampling ??= {};
    saved = JSON.stringify(s);
    info = await api.modelInfo(name).catch((e) => (toast(String(e)), null));
    replan(0);
  }

  function replan(delay = 200) {
    clearTimeout(timer);
    if (basalt) return; // basalt places its own memory: no plan to show
    timer = setTimeout(async () => {
      if (!selected || !s) return;
      planning = true;
      const want = selected;
      const p = await api.memoryPlan(selected, $state.snapshot(s)).catch((e) => (toast(String(e)), null));
      if (want === selected) plan = p;
      planning = false;
    }, delay);
  }

  function setLoad(k, v) {
    if (v === null || v === undefined || v === '') delete s[k];
    else s[k] = v;
    replan();
  }

  function setBudget(k, v) {
    s.budgets = { ...(s.budgets ?? {}), [k]: v ?? null };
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
      if (basalt) toast(`Loaded in basalt, context ${ctxLabel(r.ctx)}.`);
      else toast(`Loaded: ${gb(r.vram)} VRAM, ${gb(r.ram)} RAM, context ${ctxLabel(r.ctx)}${r.offloaded ? `, ${r.offloaded[0]}/${r.offloaded[1]} layers on GPU` : ''}.`);
      await refreshModels();
      replan(0);
    } catch (e) {
      toast(`Load failed: ${String(e).split('\n')[0]}`);
      if (llama || managedBasalt) openLog();
    } finally {
      busy = '';
    }
  }

  async function unload() {
    busy = 'unload';
    await api.unloadModel(selected).catch((e) => toast(String(e)));
    busy = '';
    replan(300);
  }

  async function askDelete(name) {
    del = await api.deletePreview(name).catch((e) => (toast(String(e)), null));
  }

  async function doDelete() {
    const name = del.model;
    busy = 'delete';
    try {
      await api.deleteModel(name);
      toast(del.action === 'forget' ? `Removed ${name} from the list (the file stays).` : `Deleted ${name}, freed ${gb(del.freed_bytes, 2)}.`);
      if (selected === name || `${selected}:latest` === name) selected = null;
      del = null;
      await refreshModels();
    } catch (e) {
      toast(`Delete failed: ${e}`);
    } finally {
      busy = '';
    }
  }

  async function openLog() {
    showLog = true;
    const poll = async () => {
      if (!showLog) return;
      log = await api.serverLog(selected).catch(() => []);
      logTimer = setTimeout(poll, 1000);
    };
    poll();
  }
  function closeLog() {
    showLog = false;
    clearTimeout(logTimer);
  }

  async function doImport() {
    try {
      const id = await api.importGguf(importing);
      importing = null;
      await refreshModels();
      pick(id);
    } catch (e) {
      toast(String(e));
    }
  }

  const samp = [
    { key: 'temperature', label: 'Temperature', min: 0, max: 2, step: 0.05, fmt: (v) => Number(v).toFixed(2) },
    { key: 'top_p', label: 'Top P', min: 0, max: 1, step: 0.01, fmt: (v) => Number(v).toFixed(2) },
    { key: 'top_k', label: 'Top K', min: 0, max: 200, step: 1, fmt: (v) => v },
    { key: 'min_p', label: 'Min P', min: 0, max: 0.5, step: 0.01, fmt: (v) => Number(v).toFixed(2) },
    { key: 'repeat_penalty', label: 'Repeat penalty', min: 0.8, max: 2, step: 0.01, fmt: (v) => Number(v).toFixed(2) },
    { key: 'presence_penalty', label: 'Presence penalty', min: 0, max: 2, step: 0.05, fmt: (v) => Number(v).toFixed(2) },
  ];
  const fitTag = { gpu: ['ok', 'GPU'], split: ['warn', 'GPU+RAM'], cpu: ['warn', 'CPU'], too_big: ['bad', 'too big'] };
  const sourceLabel = { ollama: 'Ollama store', import: 'file' };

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
      <div class="row">
        <input class="grow" placeholder="Filter" bind:value={filter} />
        {#if llama}<button class="small" onclick={() => (importing = '')} title="Use a GGUF file from anywhere on disk, in place">Add file…</button>{/if}
      </div>
      <div class="scroll grow col">
        {#each shown as m (m.name)}
          {@const r = app.running.find((x) => x.name === m.name)}
          <button class="item" class:active={selected === m.name} onclick={() => pick(m.name)}>
            <div class="row">
              <span class="n grow" title={m.name}>{m.name}</span>
              {#if r}<span class="tag ok">loaded</span>{:else if m.fit}<span class="tag {fitTag[m.fit][0]}" title="With its saved settings: {gb(m.fit_vram)} VRAM + {gb(m.fit_ram)} RAM">{fitTag[m.fit][1]}</span>{/if}
            </div>
            <div class="faint small">
              {m.details.parameter_size} · {m.details.quantization_level || 'gguf'} · {gb(m.disk?.total_bytes ?? m.size)}{sourceLabel[m.source] ? ` · ${sourceLabel[m.source]}` : ''}{m.has_mmproj ? ' · vision' : ''}
            </div>
          </button>
        {:else}
          <p class="faint small">No models yet. Use <b>Get models</b>{llama ? ', or Add file…' : ''}.</p>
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
          <h2 class="grow" title={info?.path ?? ''}>{selected}</h2>
          {#if loaded}
            {#if basalt}
              <span class="tag ok" title="loaded by basalt">loaded{loaded.ctx ? ` · ctx ${ctxLabel(loaded.ctx)}` : ''}</span>
            {:else}
              <span class="tag ok" title="measured">loaded · {gb(loaded.vram)} VRAM · {gb(loaded.ram)} RAM · ctx {ctxLabel(loaded.ctx)}</span>
            {/if}
            <button onclick={unload} disabled={!!busy}>Unload</button>
          {/if}
          {#if llama}<button onclick={openLog} title="What llama-server printed">Log</button>{:else if managedBasalt}<button onclick={openLog} title="What Kestrel's basalt server printed">Log</button>{/if}
          <button class="primary" onclick={load} disabled={!!busy || plan?.verdict === 'too_big'}>{busy === 'load' ? 'Loading…' : loaded ? (loadParamsChanged ? 'Save & reload' : 'Reload') : 'Load'}</button>
          {#if !basalt}<button class="danger" onclick={() => askDelete(selected)} disabled={!!busy}>{row?.source === 'import' ? 'Remove…' : 'Delete…'}</button>{/if}
        </div>
        {#if info}
          <div class="row tags">
            {#each info.capabilities as c}<span class="tag {c === 'thinking' ? 'think' : c === 'tools' ? 'accent' : ''}">{c}</span>{/each}
            {#if info.mmproj}<span class="tag">vision</span>{/if}
            {#if basalt}
              <span class="faint small">basalt pack{info.ctx_train ? ` · context ${ctxLabel(info.ctx_train)}` : ''}</span>
            {:else}
              <span class="faint small">{info.family} · {info.parameter_size} · {info.quantization} · {info.layers} layers · trained context {ctxLabel(info.ctx_train)}{info.is_moe ? ' · mixture of experts' : ''}{info.swa_window ? ` · sliding window ${info.swa_window}` : ''}</span>
            {/if}
          </div>
        {/if}

        {#if managedBasalt}
          <div class="card pad col">
            <div class="section-title">Memory (changes restart basalt and reload the model)</div>
            <div class="grid2">
              <div>
                <div class="row">
                  <label class="grow" for="bctx">Context length</label>
                  <label class="chk"><input type="checkbox" checked={s.num_ctx == null} onchange={(e) => setLoad('num_ctx', e.currentTarget.checked ? null : 131072)} /> Default</label>
                  <span class="mono">{ctxLabel(s.num_ctx ?? 131072)}</span>
                </div>
                <input id="bctx" type="range" min="8192" max={1048576} step="8192" value={s.num_ctx ?? 131072} disabled={s.num_ctx == null} oninput={(e) => setLoad('num_ctx', Number(e.currentTarget.value))} />
                <div class="faint small">Every token of context holds KV cache on the GPU; basalt moves experts to RAM to make room.</div>
              </div>
              <div>
                <label for="bkv">KV cache</label>
                <select id="bkv" value={s.kv_type ?? ''} onchange={(e) => setLoad('kv_type', e.currentTarget.value || null)}>
                  <option value="">default (int8 on Qwen4, else the model's)</option>
                  {#each ['fp16', 'int8', 'nvfp4', 'k8v4', 'k8v5', 'fp8'] as k}<option value={k}>{k}</option>{/each}
                </select>
                <div class="faint small">Each model takes its own formats; basalt names them if it refuses one (see Log).</div>
              </div>
            </div>
            <p class="faint small">Basalt places experts in VRAM and RAM itself. Kestrel writes these into the config of the basalt server it runs.</p>
          </div>
        {:else if basalt}
          <div class="card pad col">
            <div class="section-title">Memory</div>
            <p class="faint small">This basalt server is configured where it runs (its config file) — memory settings here don't apply. Sampling and limits below do.</p>
          </div>
        {:else}
        <div class="card pad col">
          <div class="row"><div class="section-title grow">Memory (changes reload the model)</div>{#if planning}<span class="faint small">checking…</span>{/if}</div>
          <div class="grid2">
            <div>
              <div class="row">
                <label class="grow" for="ctx">Context length</label>
                <label class="chk"><input type="checkbox" checked={s.num_ctx == null} onchange={(e) => setLoad('num_ctx', e.currentTarget.checked ? null : (plan?.ctx ?? 8192))} /> Auto</label>
                <span class="mono">{s.num_ctx ? ctxLabel(s.num_ctx) : llama ? `largest that fits${plan ? ` (${ctxLabel(plan.ctx)})` : ''}` : 'Ollama default (4k)'}</span>
              </div>
              <input id="ctx" type="range" min="2048" max={info?.ctx_train || 131072} step="1024" value={s.num_ctx ?? plan?.ctx ?? 8192} disabled={s.num_ctx == null} oninput={(e) => setLoad('num_ctx', Number(e.currentTarget.value))} />
              <div class="faint small">{llama ? `Auto: llama.cpp fills the GPU, down to ${ctxLabel(app.settings?.fit_ctx_min ?? 8192)} before it moves layers to RAM.` : ''}</div>
            </div>
            <div>
              <div class="row">
                <label class="grow" for="ngl">GPU layers</label>
                <label class="chk"><input type="checkbox" checked={s.num_gpu == null} onchange={(e) => setLoad('num_gpu', e.currentTarget.checked ? null : (plan?.gpu_layers ?? info?.layers ?? 0))} /> Auto</label>
                <span class="mono">{s.num_gpu == null ? `auto${plan ? ` (${plan.gpu_layers}/${plan.layers_total})` : ''}` : `${s.num_gpu} / ${info?.layers ?? '?'}`}</span>
              </div>
              <input id="ngl" type="range" min="0" max={info?.layers ?? 100} step="1" value={s.num_gpu ?? plan?.gpu_layers ?? 0} disabled={s.num_gpu == null} oninput={(e) => setLoad('num_gpu', Number(e.currentTarget.value))} />
              <div class="faint small">Auto balances VRAM and RAM for you. Manual turns llama.cpp's balancing off.</div>
            </div>
            {#if info?.is_moe}
              <div>
                <div class="row">
                  <label class="grow" for="moe">Expert layers in RAM</label>
                  {#if llama}<label class="chk"><input type="checkbox" checked={s.num_cpu_moe == null} onchange={(e) => setLoad('num_cpu_moe', e.currentTarget.checked ? null : (plan?.expert_layers_on_cpu || 1))} /> Auto</label>{/if}
                  <span class="mono">{s.num_cpu_moe == null ? `auto${plan ? ` (${plan.expert_layers_on_cpu})` : ''}` : s.num_cpu_moe}</span>
                </div>
                <input id="moe" type="range" min="0" max={(info?.layers ?? 2) - 1} step="1" value={s.num_cpu_moe ?? plan?.expert_layers_on_cpu ?? 0} disabled={llama && s.num_cpu_moe == null} oninput={(e) => setLoad('num_cpu_moe', Number(e.currentTarget.value))} />
                <div class="faint small">Keeps attention on the GPU and moves only expert weights to RAM: 19–25% faster than moving whole layers (measured).{llama ? '' : ' Needs the patched Ollama.'}</div>
              </div>
            {/if}
            {#if llama}
              <div>
                <label for="kv">KV cache type</label>
                <select id="kv" value={s.kv_type ?? ''} onchange={(e) => setLoad('kv_type', e.currentTarget.value || null)}>
                  <option value="">app default ({app.settings?.kv_type ?? 'f16'})</option>
                  <option value="f16">f16 (exact)</option>
                  <option value="q8_0">q8_0 (half the memory, near-exact)</option>
                  <option value="q4_0">q4_0 (quarter, lossy)</option>
                </select>
                <div class="faint small">q8_0 roughly doubles the context that fits. It is a few % slower when everything already fits.</div>
              </div>
              <div>
                <label for="fa">Flash attention</label>
                <select id="fa" value={s.flash_attn ?? ''} onchange={(e) => setLoad('flash_attn', e.currentTarget.value || null)}>
                  <option value="">auto</option><option value="on">on</option><option value="off">off</option>
                </select>
              </div>
              <div>
                <label class="chk"><input type="checkbox" checked={s.spec_ngram ?? app.settings?.spec_ngram ?? true} onchange={(e) => setLoad('spec_ngram', e.currentTarget.checked)} /> n-gram speculative decoding</label>
                <div class="faint small">Lossless. 1.6–10× faster when the answer repeats the prompt (code edits, rewrites); no cost otherwise.</div>
              </div>
              {#if row?.has_mmproj}
                <div>
                  <label class="chk"><input type="checkbox" checked={s.use_mmproj ?? false} onchange={(e) => setLoad('use_mmproj', e.currentTarget.checked)} /> Load the vision projector</label>
                  <div class="faint small">Needed for images; costs some VRAM.</div>
                </div>
              {/if}
            {/if}
            <div>
              <label for="nb">Batch size (prompt processing)</label>
              <select id="nb" value={s.num_batch ?? ''} onchange={(e) => setLoad('num_batch', e.currentTarget.value === '' ? null : Number(e.currentTarget.value))}>
                <option value="">automatic</option>
                {#each [256, 512, 1024, 2048, 4096] as b}<option value={b}>{b}</option>{/each}
              </select>
            </div>
            {#if llama}
              <div>
                <label for="ub">Micro-batch (compute buffer size)</label>
                <select id="ub" value={s.num_ubatch ?? ''} onchange={(e) => setLoad('num_ubatch', e.currentTarget.value === '' ? null : Number(e.currentTarget.value))}>
                  <option value="">automatic (512)</option>
                  {#each [128, 256, 512, 1024, 2048] as b}<option value={b}>{b}</option>{/each}
                </select>
              </div>
              <div>
                <label class="chk"><input type="checkbox" checked={s.mlock ?? false} onchange={(e) => setLoad('mlock', e.currentTarget.checked)} /> Lock weights in RAM (mlock)</label>
                <div class="faint small">Stops the RAM part from being swapped out.</div>
              </div>
              <div class="span2">
                <label for="xa">Extra llama-server arguments</label>
                <input id="xa" class="mono" placeholder="e.g. --swa-full" value={s.extra_args ?? ''} onchange={(e) => setLoad('extra_args', e.currentTarget.value.trim() || null)} />
              </div>
            {/if}
          </div>
          <MemoryBar {plan} {loaded} />
        </div>
        {/if}

        <div class="card pad col">
          <div class="section-title">Default sampling (chats and presets can override)</div>
          <div class="grid3">
            {#each samp as d}
              <Dial {...d} value={s.sampling[d.key] ?? null} inherited={info?.defaults?.[d.key] ?? null} source="model" onchange={(v) => (s.sampling[d.key] = v)} onreset={() => delete s.sampling[d.key]} />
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

        <div class="card pad col">
          <div class="section-title">Thinking and reply limits</div>
          <ModelLimits budgets={s.budgets} set={setBudget} />
        </div>

        <div class="row end">
          {#if dirty}<span class="faint small">Unsaved changes</span>{/if}
          <button onclick={() => pick(selected)} disabled={!dirty}>Revert</button>
          <button class="primary" onclick={save} disabled={!dirty}>Save settings</button>
        </div>
      </div>
    </section>
  {:else}
    <section class="detail empty col"><p class="muted">Pick a model to see its settings and where it will go in memory.</p></section>
  {/if}
</div>

{#if del}
  <Modal title="{del.action === 'forget' ? 'Remove' : 'Delete'} {del.model}?" onclose={() => (del = null)}>
    <div class="col">
      <div class="row big"><span class="grow">Size on disk</span><b>{gb(del.total_bytes, 2)}</b></div>
      <div class="row big"><span class="grow">Space freed by {del.action === 'forget' ? 'removing' : 'deleting'}</span><b class="freed">{gb(del.freed_bytes, 2)}</b></div>
      {#if del.action === 'forget'}
        <p class="faint small">This file was added by path. It is only removed from Kestrel's list; the file stays where it is.</p>
      {:else if del.action === 'ollama'}
        <p class="faint small">This model lives in Ollama's store, so Ollama deletes it (Ollama must be running).</p>
      {/if}
      {#if del.shared_with.length}
        <p class="faint small">Some files are shared with {del.shared_with.join(', ')} and stay on disk.</p>
      {/if}
      {#if del.files?.length && del.action === 'delete'}
        <div class="faint small">Files: {#each del.files as f}<div class="mono">{f}</div>{/each}</div>
      {/if}
      <p class="faint small">Its saved settings are removed too. Chats that use it stay, but need another model.</p>
    </div>
    {#snippet actions()}
      <button onclick={() => (del = null)}>Cancel</button>
      <button class="danger" onclick={doDelete} disabled={busy === 'delete'}>
        {busy === 'delete' ? 'Deleting…' : del.action === 'forget' ? 'Remove from list' : `Delete and free ${gb(del.freed_bytes, 1)}`}
      </button>
    {/snippet}
  </Modal>
{/if}

{#if showLog}
  <Modal title="llama-server log: {selected}" onclose={closeLog}>
    {#if loaded?.command_line}<pre class="logcmd">{loaded.command_line}</pre>{/if}
    <pre class="log">{log.length ? log.join('\n') : 'Not running. The log of the last start shows here while it runs, and on a failed load.'}</pre>
    {#snippet actions()}
      <button onclick={() => navigator.clipboard?.writeText(log.join('\n'))} disabled={!log.length}>Copy</button>
      <button onclick={closeLog}>Close</button>
    {/snippet}
  </Modal>
{/if}

{#if importing !== null}
  <Modal title="Add a GGUF file" onclose={() => (importing = null)}>
    <p class="faint small">The file is used where it is (not copied). For split models, give the first part (…-00001-of-0000N.gguf).</p>
    <input class="mono" style="width:100%" placeholder="/path/to/model.gguf" bind:value={importing} onkeydown={(e) => e.key === 'Enter' && doImport()} />
    {#snippet actions()}
      <button onclick={() => (importing = null)}>Cancel</button>
      <button class="primary" onclick={doImport} disabled={!importing?.trim()}>Add</button>
    {/snippet}
  </Modal>
{/if}

<style>
  .models { display: flex; height: 100%; }
  .list { width: 320px; flex: none; border-right: 1px solid var(--line); padding: 12px 10px; background: var(--bg); }
  .tabs { gap: 0; border: 1px solid var(--line); border-radius: 6px; overflow: hidden; }
  .tabs button { flex: 1; border: none; border-radius: 0; background: var(--bg); }
  .tabs button.on { background: var(--bg-4); }
  .item { display: block; text-align: left; background: none; border: 1px solid transparent; padding: 8px 10px; border-radius: var(--radius-lg); }
  .item.active { background: var(--bg-3); border-color: var(--line-2); }
  .n { font-weight: 500; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .detail { flex: 1; min-width: 0; }
  .inner { max-width: 960px; margin: 0 auto; padding: 18px 22px 40px; gap: 14px; }
  .head h2 { margin: 0; font-size: 18px; overflow: hidden; text-overflow: ellipsis; }
  .tags { flex-wrap: wrap; }
  .pad { padding: 14px 16px; gap: 12px; }
  .grid2 { display: grid; grid-template-columns: 1fr 1fr; gap: 14px 26px; }
  .span2 { grid-column: span 2; }
  .grid3 { display: grid; grid-template-columns: repeat(3, 1fr); gap: 10px 22px; }
  .grid2 input[type='range'], .grid2 input.mono, .grid2 select { width: 100%; }
  .chk { display: inline-flex; align-items: center; gap: 5px; font-size: 12.5px; color: var(--text-2); margin-right: 8px; }
  .end { justify-content: flex-end; }
  .empty { align-items: center; justify-content: center; }
  .big { font-size: 15px; }
  .freed { color: var(--ok); }
  textarea { width: 100%; }
  .log { max-height: 60vh; overflow: auto; font-size: 11.5px; background: var(--bg); padding: 8px; border-radius: 6px; white-space: pre-wrap; word-break: break-all; user-select: text; }
  .logcmd { font-size: 11.5px; white-space: pre-wrap; word-break: break-all; color: var(--text-2); user-select: text; }
</style>
