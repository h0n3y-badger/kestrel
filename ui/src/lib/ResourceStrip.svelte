<script>
  // Live VRAM / RAM meters and the loaded models (measured), at the foot of the sidebar.
  import { app, isLlama } from './state.svelte.js';
  import { gb } from './format.js';

  let gpu = $derived(app.snapshot?.gpus?.[0]);
  let ram = $derived(app.snapshot?.ram);
  const pct = (u, t) => (t ? Math.min(100, (u / t) * 100) : 0);
  const level = (p) => (p > 92 ? 'bad' : p > 80 ? 'warn' : 'ok');
  const lmTitle = (m) =>
    m.backend === 'basalt'
      ? `${m.name}: loaded by basalt, context ${m.ctx}`
      : `${m.name}: ${gb(m.vram)} VRAM, ${gb(m.ram)} RAM (measured), context ${m.ctx}${m.offloaded ? `, ${m.offloaded[0]}/${m.offloaded[1]} layers on GPU` : ''}`;
</script>

<div class="strip col">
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
  <div class="loaded">
    {#if app.ollamaDown}
      <span class="tag bad">Ollama unreachable</span>
    {:else if app.basaltDown}
      <span class="tag bad">Basalt unreachable</span>
    {:else if isLlama() && app.backend && !app.backend.server}
      <span class="tag bad" title={app.backend.runtime_error || 'Install a runtime in Settings → General'}>no llama-server</span>
    {:else}
      {#each app.running as m (m.name)}
        {@const split = m.offloaded ? m.offloaded[0] < m.offloaded[1] : m.ram > m.vram && m.backend === 'ollama'}
        <div class="lm {split ? 'warn' : 'ok'}" title={lmTitle(m)}>
          <span class="led"></span>
          <span class="nm">{m.name.split('/').pop()}</span>
          <span class="sz">{m.backend === 'basalt' ? (m.ctx ? `${Math.round(m.ctx / 1024)}k ctx` : 'loaded') : `${gb(m.vram)}${m.ram > 0.5e9 ? ` + ${gb(m.ram)}` : ''}`}</span>
        </div>
      {:else}
        <span class="faint small idle">no model loaded</span>
      {/each}
    {/if}
  </div>
</div>

<style>
  .strip { gap: 5px; font-size: 11.5px; padding: 2px 10px 4px; }
  .meter { display: grid; grid-template-columns: 36px 1fr 68px; align-items: center; gap: 8px; }
  .lbl { color: var(--text-3); font-weight: 600; letter-spacing: .04em; font-size: 10.5px; }
  .bar { height: 4px; background: var(--bg-4); border-radius: 2px; overflow: hidden; }
  .fill { display: block; height: 100%; border-radius: 2px; transition: width .4s; }
  .fill.ok { background: var(--accent); }
  .fill.warn { background: var(--warn); }
  .fill.bad { background: var(--bad); }
  .val { color: var(--text-2); font-variant-numeric: tabular-nums; text-align: right; white-space: nowrap; }
  .loaded { display: flex; flex-direction: column; gap: 2px; padding-top: 2px; }
  .lm { display: flex; align-items: center; gap: 7px; color: var(--text-2); min-width: 0; }
  .led { width: 6px; height: 6px; border-radius: 50%; flex: none; }
  .lm.ok .led { background: var(--ok); box-shadow: 0 0 6px var(--ok); }
  .lm.warn .led { background: var(--warn); }
  .nm { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .sz { color: var(--text-3); font-variant-numeric: tabular-nums; white-space: nowrap; }
  .idle { font-size: 11.5px; }
</style>
