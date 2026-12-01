<script>
  // Where a model will go before it is loaded: VRAM and RAM, each split into
  // weights / KV cache / compute, against what is free right now.
  import { gb, ctxLabel } from './format.js';

  let { plan, loaded = null } = $props();
  let showCmd = $state(false);

  let vScale = $derived(plan ? Math.max(plan.gpu_total, plan.vram_bytes, 1) : 1);
  let rScale = $derived(plan ? Math.max(plan.ram_available, plan.ram_bytes, 1) * 1.15 : 1);
  const w = (b, s) => `${Math.max(0, Math.min(100, (b / s) * 100))}%`;
  const verdictText = { gpu: 'All on the GPU', split: 'Split between GPU and RAM', cpu: 'CPU only', too_big: "Won't fit" };
  const verdictCls = { gpu: 'ok', split: 'warn', cpu: 'warn', too_big: 'bad' };
</script>

{#if plan}
  <div class="col mem">
    <div class="row">
      <span class="tag {verdictCls[plan.verdict]}">{verdictText[plan.verdict]}</span>
      <span class="small muted grow">
        context {ctxLabel(plan.ctx)}{plan.ctx_auto ? ' (auto)' : ''} ·
        {plan.gpu_layers}/{plan.layers_total} layers on GPU{plan.gpu_layers_auto ? ' (auto)' : ''}
        {#if plan.is_moe} · experts of {plan.expert_layers_on_cpu} layers in RAM{/if}
        · KV {plan.kv_type}
      </span>
      <span class="faint small" title={plan.source === 'llama-fit-params' ? "llama.cpp's own placement, as a dry run (no weights loaded)" : "Kestrel's estimate of llama.cpp's placement"}>
        {plan.source === 'llama-fit-params' ? `llama.cpp dry run · ${plan.elapsed_ms} ms` : 'estimate'}
      </span>
    </div>

    <div class="meter">
      <span class="lbl">VRAM</span>
      <div class="bar" title="{plan.gpu_name || 'GPU'}: {gb(plan.gpu_total)} total, {gb(plan.vram_available)} free for this model">
        <span class="seg weights" style="width:{w(plan.vram.weights, vScale)}"></span>
        <span class="seg kv" style="width:{w(plan.vram.kv, vScale)}"></span>
        <span class="seg compute" style="width:{w(plan.vram.compute, vScale)}"></span>
        <span class="avail" style="left:{w(plan.vram_available, vScale)}"></span>
        {#if loaded}<span class="actual" style="left:{w(loaded.vram, vScale)}" title="measured now: {gb(loaded.vram)}"></span>{/if}
      </div>
      <span class="val"><b>{gb(plan.vram_bytes)}</b> of {gb(plan.vram_available)} free</span>
    </div>
    <div class="meter">
      <span class="lbl">RAM</span>
      <div class="bar" title="{gb(plan.ram_available)} RAM free for this model">
        <span class="seg weights" style="width:{w(plan.ram.weights, rScale)}"></span>
        <span class="seg kv" style="width:{w(plan.ram.kv, rScale)}"></span>
        <span class="seg compute" style="width:{w(plan.ram.compute, rScale)}"></span>
        <span class="avail" style="left:{w(plan.ram_available, rScale)}"></span>
        {#if loaded}<span class="actual" style="left:{w(loaded.ram, rScale)}" title="measured now: {gb(loaded.ram)}"></span>{/if}
      </div>
      <span class="val"><b>{gb(plan.ram_bytes)}</b> of {gb(plan.ram_available)} free</span>
    </div>
    <div class="row small legend">
      <span><i class="weights"></i>weights</span>
      <span><i class="kv"></i>KV cache</span>
      <span><i class="compute"></i>compute</span>
      <span><i class="availkey"></i>free now</span>
      {#if loaded}<span><i class="actualkey"></i>measured: {gb(loaded.vram)} VRAM, {gb(loaded.ram)} RAM</span>{/if}
    </div>

    <div class="summary {verdictCls[plan.verdict]}">{plan.summary}</div>
    {#each plan.warnings as wmsg}<div class="faint small">⚠ {wmsg}</div>{/each}

    {#if plan.command_line}
      <button class="ghost small cmdtoggle" onclick={() => (showCmd = !showCmd)}>{showCmd ? '▾' : '▸'} llama.cpp command</button>
      {#if showCmd}<pre class="cmd">{plan.command_line}</pre>{/if}
    {/if}
  </div>
{/if}

<style>
  .mem { gap: 8px; }
  .meter { display: grid; grid-template-columns: 44px 1fr 170px; align-items: center; gap: 10px; }
  .lbl { color: var(--text-3); font-weight: 600; font-size: 12px; letter-spacing: .04em; }
  .val { font-size: 12px; color: var(--text-2); text-align: right; font-variant-numeric: tabular-nums; }
  .bar { position: relative; height: 10px; background: var(--bg-4); border-radius: 5px; display: flex; }
  .seg { height: 100%; }
  .seg:first-child { border-radius: 5px 0 0 5px; }
  .weights { background: var(--accent); }
  .kv { background: var(--interactive-text); }
  .compute { background: var(--think); }
  .avail { position: absolute; top: -4px; bottom: -4px; width: 2px; background: var(--text); border-radius: 1px; }
  .actual { position: absolute; top: -6px; width: 0; height: 0; border-left: 5px solid transparent; border-right: 5px solid transparent; border-top: 6px solid var(--ok); margin-left: -5px; }
  .legend { gap: 14px; color: var(--text-2); flex-wrap: wrap; }
  .legend i { display: inline-block; width: 9px; height: 9px; border-radius: 2px; margin-right: 5px; vertical-align: -1px; }
  .legend .availkey { width: 2px; background: var(--text); }
  .legend .actualkey { background: var(--ok); }
  .summary { padding: 8px 10px; border-radius: 6px; line-height: 1.45; font-size: 13px; }
  .summary.ok { background: var(--ok-bg); color: var(--ok); border: 1px solid var(--ok-line); }
  .summary.warn { background: var(--warn-bg); color: var(--warn); border: 1px solid var(--warn-line); }
  .summary.bad { background: var(--bad-bg); color: var(--bad); border: 1px solid var(--bad-line); }
  .cmdtoggle { align-self: flex-start; }
  .cmd { margin: 0; padding: 8px 10px; background: var(--bg); border: 1px solid var(--line); border-radius: 6px; font-size: 11.5px; white-space: pre-wrap; word-break: break-all; user-select: text; }
</style>
