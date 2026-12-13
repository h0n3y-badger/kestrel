<script>
  // Quick memory settings for the chat's model, opened from the chat header.
  // Per model (shared by every chat on it); the Models page has the rest.
  import { onMount } from 'svelte';
  import { api } from '../lib/api.js';
  import { app, refreshModels, toast, isLlama, isBasalt } from '../lib/state.svelte.js';
  import { gb, ctxLabel } from '../lib/format.js';
  import Modal from '../lib/Modal.svelte';
  import MemoryBar from '../lib/MemoryBar.svelte';
  import ModelLimits from './ModelLimits.svelte';

  let { model, modelInfo, running = false, onclose } = $props();

  let llama = $derived(isLlama());
  let basalt = $derived(isBasalt());
  // Kestrel runs basalt: context and KV go into the config it writes.
  let managed = $derived(basalt && app.settings?.basalt_managed !== false);
  let loaded = $derived(app.running.find((r) => r.name === model));
  let ms = $state(null);
  let saved = $state('');
  let plan = $state(null);
  let busy = $state('');
  let timer;
  let dirty = $derived(ms && JSON.stringify(ms) !== saved);

  onMount(() => {
    ms = structuredClone($state.snapshot(app.models.find((m) => m.name === model)?.settings ?? {}));
    saved = JSON.stringify(ms);
    replan(0);
    return () => clearTimeout(timer);
  });

  function replan(delay = 200) {
    clearTimeout(timer);
    if (basalt) return; // basalt places its own memory
    timer = setTimeout(async () => {
      plan = await api.memoryPlan(model, $state.snapshot(ms)).catch(() => null);
    }, delay);
  }

  function setLoad(k, v) {
    if (v === null || v === undefined || v === '') delete ms[k];
    else ms[k] = v;
    replan();
  }

  function setBudget(k, v) {
    ms.budgets = { ...(ms.budgets ?? {}), [k]: v ?? null };
  }

  async function save(reload) {
    busy = reload ? 'reload' : 'save';
    // Only memory (load) settings need a reload; limits don't.
    const before = JSON.parse(saved);
    const loadChanged = Object.keys({ ...before, ...ms }).some((k) => k !== 'budgets' && JSON.stringify(before[k] ?? null) !== JSON.stringify(ms[k] ?? null));
    try {
      await api.saveModelSettings(model, $state.snapshot(ms));
      saved = JSON.stringify(ms);
      await refreshModels();
      if (reload) {
        if (loaded) await api.unloadModel(model);
        const r = await api.loadModel(model);
        toast(basalt ? `Loaded ${model} in basalt, context ${ctxLabel(r.ctx)}.` : `Loaded ${model}: ${gb(r.vram)} VRAM, ${gb(r.ram)} RAM, context ${ctxLabel(r.ctx)}.`);
      } else {
        toast(!loadChanged ? 'Saved. Applies from the next message.' : loaded ? 'Saved. Reload the model to apply.' : 'Saved. Applies when the model next loads.');
      }
      onclose();
    } catch (e) {
      toast(`Failed: ${String(e).split('\n')[0]}`);
    } finally {
      busy = '';
    }
  }

  function allSettings() {
    onclose();
    app.view = 'models';
  }
</script>

<Modal title="Model settings: {model}" {onclose}>
  {#if ms}
    <div class="col body">
      <p class="faint small">Per model: every chat using {model} gets these. Memory settings reload the model; limits apply from the next message.</p>
      {#if managed}
        <div class="grid2">
          <div>
            <div class="row">
              <label class="grow" for="q-bctx">Context length</label>
              <label class="chk"><input type="checkbox" checked={ms.num_ctx == null} onchange={(e) => setLoad('num_ctx', e.currentTarget.checked ? null : 131072)} /> Default</label>
              <span class="mono">{ctxLabel(ms.num_ctx ?? 131072)}</span>
            </div>
            <input id="q-bctx" type="range" min="8192" max={1048576} step="8192" value={ms.num_ctx ?? 131072} disabled={ms.num_ctx == null} oninput={(e) => setLoad('num_ctx', Number(e.currentTarget.value))} />
          </div>
          <label class="stack">KV cache
            <select value={ms.kv_type ?? ''} onchange={(e) => setLoad('kv_type', e.currentTarget.value || null)}>
              <option value="">default (int8 on Qwen4)</option>
              {#each ['fp16', 'int8', 'nvfp4', 'k8v4', 'k8v5', 'fp8'] as k}<option value={k}>{k}</option>{/each}
            </select>
          </label>
        </div>
        <p class="faint small">Changing these restarts Kestrel's basalt server; basalt places experts in VRAM and RAM itself.</p>
      {:else if basalt}
        <p class="faint small">This basalt server is configured where it runs; only the limits below apply here.</p>
      {:else}
      <div>
        <div class="row">
          <label class="grow" for="q-ctx">Context length</label>
          <label class="chk"><input type="checkbox" checked={ms.num_ctx == null} onchange={(e) => setLoad('num_ctx', e.currentTarget.checked ? null : (plan?.ctx ?? 8192))} /> Auto</label>
          <span class="mono">{ms.num_ctx ? ctxLabel(ms.num_ctx) : llama ? `auto${plan ? ` (${ctxLabel(plan.ctx)})` : ''}` : 'default'}</span>
        </div>
        <input id="q-ctx" type="range" min="2048" max={modelInfo?.ctx_train || 131072} step="1024" value={ms.num_ctx ?? plan?.ctx ?? 8192} disabled={ms.num_ctx == null} oninput={(e) => setLoad('num_ctx', Number(e.currentTarget.value))} />
      </div>
      <div>
        <div class="row">
          <label class="grow" for="q-ngl">GPU layers</label>
          <label class="chk"><input type="checkbox" checked={ms.num_gpu == null} onchange={(e) => setLoad('num_gpu', e.currentTarget.checked ? null : (plan?.gpu_layers ?? modelInfo?.layers ?? 0))} /> Auto</label>
          <span class="mono">{ms.num_gpu == null ? `auto${plan ? ` (${plan.gpu_layers}/${plan.layers_total})` : ''}` : `${ms.num_gpu} / ${modelInfo?.layers ?? '?'}`}</span>
        </div>
        <input id="q-ngl" type="range" min="0" max={modelInfo?.layers ?? 100} step="1" value={ms.num_gpu ?? plan?.gpu_layers ?? 0} disabled={ms.num_gpu == null} oninput={(e) => setLoad('num_gpu', Number(e.currentTarget.value))} />
      </div>
      {#if llama}
        <div class="grid2">
          <label class="stack">KV cache type
            <select value={ms.kv_type ?? ''} onchange={(e) => setLoad('kv_type', e.currentTarget.value || null)}>
              <option value="">app default ({app.settings?.kv_type ?? 'f16'})</option>
              <option value="f16">f16 (exact)</option>
              <option value="q8_0">q8_0 (half the memory)</option>
              <option value="q4_0">q4_0 (quarter, lossy)</option>
            </select>
          </label>
          <label class="stack">Flash attention
            <select value={ms.flash_attn ?? ''} onchange={(e) => setLoad('flash_attn', e.currentTarget.value || null)}>
              <option value="">auto</option><option value="on">on</option><option value="off">off</option>
            </select>
          </label>
        </div>
      {/if}
      <MemoryBar {plan} {loaded} />
      {/if}
      <div class="section-title">Thinking and reply limits</div>
      <ModelLimits budgets={ms.budgets} set={setBudget} compact />
    </div>
  {/if}
  {#snippet actions()}
    <button class="ghost" onclick={allSettings}>All settings…</button>
    <div class="grow"></div>
    <button onclick={onclose}>Cancel</button>
    <button onclick={() => save(false)} disabled={!dirty || !!busy}>Save</button>
    <button class="primary" onclick={() => save(true)} disabled={!!busy || running || plan?.verdict === 'too_big'} title={running ? 'Stop the reply first' : ''}>
      {busy === 'reload' ? 'Loading…' : loaded ? 'Save & reload' : 'Save & load'}
    </button>
  {/snippet}
</Modal>

<style>
  .body { gap: 12px; }
  label { font-size: 13px; }
  label.chk { display: flex; align-items: center; gap: 5px; font-size: 12px; }
  label.stack { display: flex; flex-direction: column; gap: 4px; }
  input[type='range'] { width: 100%; }
  .grid2 { display: grid; grid-template-columns: 1fr 1fr; gap: 10px 18px; }
</style>
