<script>
  // Stacked estimate (weights / KV / compute) against the VRAM available now.
  import { gb } from './format.js';

  let { report } = $props();
  let e = $derived(report?.estimate);
  let scale = $derived(report ? Math.max(report.gpu_total, (e?.gpu_bytes ?? 0) + report.spill_bytes, 1) : 1);
  const w = (b) => `${Math.max(0, (b / scale) * 100)}%`;
</script>

{#if report && e}
  <div class="col vram">
    <div class="bar" title="GPU total {gb(report.gpu_total)}">
      <span class="seg weights" style="width:{w(e.weights_gpu)}"></span>
      <span class="seg kv" style="width:{w(e.kv_gpu)}"></span>
      <span class="seg compute" style="width:{w(e.compute_gpu)}"></span>
      <span class="avail" style="left:{w(report.available)}" title="available now: {gb(report.available)}"></span>
    </div>
    <div class="row small legend">
      <span><i class="weights"></i>weights {gb(e.weights_gpu)}</span>
      <span><i class="kv"></i>KV cache {gb(e.kv_gpu)} ({report.kv_type})</span>
      <span><i class="compute"></i>compute {gb(e.compute_gpu, 2)}</span>
      <span class="grow"></span>
      <span class="muted">≈ {gb(e.gpu_bytes)} of {gb(report.available)} free</span>
    </div>
    {#if report.fits}
      <div class="tag ok fit">Fits fully on the GPU · {e.layers_gpu}/{e.layers_total} layers</div>
    {:else}
      <div class="warnbox">
        <b>Will spill to CPU:</b> about {gb(report.spill_bytes)} won't fit in VRAM, so those layers run on the CPU and generation gets much slower.
        {#if report.max_ctx_that_fits > 0}<br />Fully on GPU up to <b>{Math.floor(report.max_ctx_that_fits / 1024)}k</b> context, or {report.max_layers_that_fit}/{e.layers_total} GPU layers at this context.{/if}
        {#if e.cpu_bytes > 0}<br /><span class="faint">CPU side: {gb(e.cpu_bytes)} (incl. token embeddings).</span>{/if}
      </div>
    {/if}
  </div>
{/if}

<style>
  .bar { position: relative; height: 14px; background: var(--bg-4); border-radius: 5px; overflow: visible; display: flex; }
  .seg { height: 100%; }
  .seg:first-child { border-radius: 5px 0 0 5px; }
  .weights { background: var(--accent); }
  .kv { background: var(--info); }
  .compute { background: var(--think); }
  .avail { position: absolute; top: -4px; bottom: -4px; width: 2px; background: var(--text); border-radius: 1px; }
  .legend { gap: 14px; color: var(--text-2); flex-wrap: wrap; }
  .legend i { display: inline-block; width: 9px; height: 9px; border-radius: 2px; margin-right: 5px; vertical-align: -1px; }
  .fit { align-self: flex-start; }
  .warnbox { background: #3a3020; border: 1px solid #6b5a2b; color: #f0d9a0; padding: 8px 10px; border-radius: 6px; line-height: 1.45; }
</style>
