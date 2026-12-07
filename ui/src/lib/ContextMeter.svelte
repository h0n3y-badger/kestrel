<script>
  // How full the model's context is ("12.3k / 40k" with a ring), next to the
  // composer. Past ~80% it turns amber/red and offers Compact (the model
  // summarises older messages). The popover has the numbers and the compaction.
  import Icon from './Icon.svelte';
  import { ktok } from './harness.js';

  let { used = 0, limit = 0, elided = 0, compaction = null, compactAt = 0, compacting = false, canCompact = true, oncompact, onviewsummary, onundo } = $props();
  let open = $state(false);
  let root = $state();

  let pct = $derived(limit > 0 ? Math.min(1, used / limit) : 0);
  let level = $derived(pct >= 0.95 ? 'bad' : pct >= 0.8 ? 'warn' : 'ok');
  const R = 6;
  const C = 2 * Math.PI * R;

  function outside(e) {
    if (open && root && !root.contains(e.target)) open = false;
  }
  function key(e) {
    if (open && e.key === 'Escape') open = false;
  }
  function compact() {
    open = false;
    oncompact();
  }
</script>

<svelte:window onclick={outside} onkeydown={key} />

<div class="ctxm row" bind:this={root}>
  {#if compacting}
    <span class="pill busy"><span class="spin"></span>Compacting…</span>
  {:else if level !== 'ok' && canCompact}
    <button class="pill {level}" onclick={compact} title="Summarise older messages so the conversation fits again"><Icon name="compact" size={13} />Compact</button>
  {/if}
  <button class="meter {level}" onclick={() => (open = !open)} aria-expanded={open} aria-label="Context" title={limit > 0 ? `Context: ${used.toLocaleString()} of ${limit.toLocaleString()} tokens (${Math.round(pct * 100)}%)` : 'Context size is known once the model is loaded'}>
    <svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true">
      <circle cx="8" cy="8" r={R} class="track" />
      <circle cx="8" cy="8" r={R} class="fill" stroke-dasharray="{pct * C} {C}" transform="rotate(-90 8 8)" />
    </svg>
    <span class="num">{ktok(used)} / {limit > 0 ? ktok(limit) : '–'}</span>
  </button>
  {#if open}
    <div class="pop card col" role="dialog" aria-label="Context">
      <div class="row"><b class="grow">Context</b>{#if limit > 0}<span class="faint small">{Math.round(pct * 100)}%</span>{/if}</div>
      {#if limit > 0}
        <div class="bar {level}"><span style="width:{pct * 100}%"></span></div>
        <div class="small muted">{used.toLocaleString()} of {limit.toLocaleString()} tokens: system prompt, tools, this conversation.</div>
      {:else}
        <div class="small muted">~{used.toLocaleString()} tokens. The limit is known once the model is loaded.</div>
      {/if}
      {#if compactAt > 0}<div class="small faint">Auto-compacts at {Math.round(compactAt * 100)}%{limit > 0 ? ` (~${ktok(Math.round(limit * compactAt))})` : ''}. Change it in Settings → Harness → Context.</div>{/if}
      {#if elided > 0}<div class="small faint">{elided} old tool result{elided > 1 ? 's were' : ' was'} dropped from the model's context to make room (marked in the transcript).</div>{/if}
      {#if compaction}
        <div class="sub col">
          <div class="small">Earlier messages ({compaction.messages_covered}) are summarized for the model.</div>
          <div class="row">
            <button class="small" onclick={() => ((open = false), onviewsummary())}><Icon name="eye" size={13} /> View summary</button>
            <button class="ghost small" onclick={() => ((open = false), onundo())} disabled={!canCompact}>Undo</button>
          </div>
        </div>
      {/if}
      <div class="sub col">
        <button class="small" onclick={compact} disabled={!canCompact || compacting}><Icon name="compact" size={13} /> Compact now</button>
        <span class="faint small">The model writes a summary of everything before your last two messages (or, when the last reply is big on its own, of its earlier steps); the summary replaces them in its context. The transcript stays as it is.</span>
      </div>
    </div>
  {/if}
</div>

<style>
  .ctxm { position: relative; gap: 6px; }
  .meter {
    display: inline-flex; align-items: center; gap: 6px; padding: 3px 9px 3px 7px; font-size: 12px; border-radius: var(--radius-pill);
    background: transparent; border: 1px solid transparent; color: var(--text-3); font-variant-numeric: tabular-nums;
  }
  .meter:hover:not(:disabled) { background: var(--bg-3); border-color: var(--line-2); color: var(--text-2); }
  .meter.warn { color: var(--warn); }
  .meter.bad { color: var(--bad); }
  .track { fill: none; stroke: var(--bg-5); stroke-width: 2.2; }
  .fill { fill: none; stroke: var(--text-2); stroke-width: 2.2; stroke-linecap: round; transition: stroke-dasharray .3s; }
  .warn .fill { stroke: var(--warn); }
  .bad .fill { stroke: var(--bad); }
  .pill.warn { color: var(--warn); border-color: var(--warn-line); background: var(--warn-bg); }
  .pill.bad { color: var(--bad); border-color: var(--bad-line); background: var(--bad-bg); }
  .pill.busy { display: inline-flex; align-items: center; gap: 6px; padding: 3px 11px; font-size: 12.5px; border: 1px solid var(--info-line); border-radius: var(--radius-pill); color: var(--interactive-text); background: var(--info-bg); }
  .spin { width: 11px; height: 11px; border-radius: 50%; border: 2px solid currentColor; border-right-color: transparent; animation: spin .8s linear infinite; }
  @keyframes spin { to { transform: rotate(360deg); } }
  .pop {
    position: absolute; bottom: calc(100% + 8px); right: 0; width: 320px; padding: 12px 14px; gap: 8px; z-index: 40;
    background: var(--bg-2); border: 1px solid var(--line-2); border-radius: var(--radius-xl); box-shadow: var(--shadow);
  }
  .bar { height: 6px; border-radius: 3px; background: var(--bg-4); overflow: hidden; }
  .bar span { display: block; height: 100%; background: var(--text-2); border-radius: 3px; }
  .bar.warn span { background: var(--warn); }
  .bar.bad span { background: var(--bad); }
  .sub { border-top: 1px solid var(--line); padding-top: 8px; gap: 6px; }
  .sub button { align-self: flex-start; display: inline-flex; align-items: center; gap: 5px; }
</style>
