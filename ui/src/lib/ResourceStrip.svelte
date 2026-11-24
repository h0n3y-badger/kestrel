<script>
  // Live VRAM / RAM meters and the loaded models (measured), for the top bar.
  import { app, isLlama } from './state.svelte.js';
  import { gb } from './format.js';

  let gpu = $derived(app.snapshot?.gpus?.[0]);
  let ram = $derived(app.snapshot?.ram);
  const pct = (u, t) => (t ? Math.min(100, (u / t) * 100) : 0);
  const level = (p) => (p > 92 ? 'bad' : p > 80 ? 'warn' : 'ok');
</script>

<div class="strip row">
  {#if gpu}
    {@const p = pct(gpu.used, gpu.total)}
    <div class="meter" title="{gpu.name}: {gb(gpu.used, 2)} of {gb(gpu.total, 2)} VRAM in use{gpu.util_percent != null ? `, ${gpu.util_percent}% busy` : ''}">
      <span class="lbl">VRAM</span>
      <span class="bar"><span class="fill {level(p)}" style="width:{p}%"></span></span>
      <span class="val">{(gpu.used / 1e9).toFixed(1)}/{(gpu.total / 1e9).toFixed(0)} GB</span>
    </div>
  {:else}
    <div class="meter faint small">no GPU stats</div>
  {/if}
  {#if ram}
    {@const p = pct(ram.used, ram.total)}
    <div class="meter" title="RAM: {gb(ram.used, 2)} of {gb(ram.total, 2)} in use">
      <span class="lbl">RAM</span>
      <span class="bar"><span class="fill {level(p)}" style="width:{p}%"></span></span>
      <span class="val">{(ram.used / 1e9).toFixed(1)}/{(ram.total / 1e9).toFixed(0)} GB</span>
    </div>
  {/if}
  <div class="loaded row">
    {#if app.ollamaDown}
      <span class="tag bad">Ollama unreachable</span>
    {:else if isLlama() && app.backend && !app.backend.server}
      <span class="tag bad" title="Set the llama-server path in Settings">no llama-server</span>
    {:else}
      {#each app.running as m (m.name)}
        {@const split = m.offloaded ? m.offloaded[0] < m.offloaded[1] : m.ram > m.vram && m.backend === 'ollama'}
        <span class="tag {split ? 'warn' : 'ok'}" title="{m.name}: {gb(m.vram)} VRAM, {gb(m.ram)} RAM (measured), context {m.ctx}{m.offloaded ? `, ${m.offloaded[0]}/${m.offloaded[1]} layers on GPU` : ''}">
          ● {m.name.split('/').pop()} · {gb(m.vram)}{m.ram > 0.5e9 ? ` + ${gb(m.ram)} RAM` : ''}
        </span>
      {:else}
        <span class="faint small">no model loaded</span>
      {/each}
    {/if}
  </div>
</div>

<style>
  .strip { gap: 14px; font-size: 12px; }
  .meter { display: flex; align-items: center; gap: 6px; }
  .lbl { color: var(--text-3); font-weight: 600; letter-spacing: .04em; }
  .bar { width: 90px; height: 7px; background: var(--bg-4); border-radius: 4px; overflow: hidden; }
  .fill { display: block; height: 100%; border-radius: 4px; transition: width .4s; }
  .fill.ok { background: var(--accent); }
  .fill.warn { background: var(--warn); }
  .fill.bad { background: var(--bad); }
  .val { color: var(--text-2); font-variant-numeric: tabular-nums; min-width: 72px; }
  .loaded { gap: 6px; max-width: 360px; overflow: hidden; }
</style>
