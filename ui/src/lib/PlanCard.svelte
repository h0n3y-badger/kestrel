<script>
  // An update_plan call as a checklist. The latest plan of a reply is open; earlier
  // ones start folded to one line (the user can still open them).
  import { untrack } from 'svelte';
  import Icon from './Icon.svelte';
  import { planSteps } from './harness.js';

  let { item, latest = true } = $props();
  let open = $state(untrack(() => latest));
  // A newer plan arriving folds this one, unless the user opened it themselves.
  let touched = false;
  $effect(() => {
    const l = latest;
    if (!touched) untrack(() => (open = l));
  });

  let steps = $derived(planSteps(item));
  let done = $derived(steps.filter((s) => s.status === 'done').length);
  let current = $derived(steps.find((s) => s.status === 'in_progress'));
  let failed = $derived(item.result && (!item.result.ok || item.result.decision === 'denied'));

  function toggle() {
    touched = true;
    open = !open;
  }
</script>

<div class="plan card" class:folded={!open}>
  <button class="head row" onclick={toggle} aria-expanded={open}>
    <span class="ic"><Icon name="listChecks" size={15} /></span>
    <span class="name">{latest ? 'Plan' : 'Earlier plan'}</span>
    <span class="count">{done}/{steps.length} done</span>
    {#if !open && current}<span class="now grow">now: {current.step}</span>{:else}<span class="grow"></span>{/if}
    {#if failed}<span class="tag bad">{item.result.decision === 'denied' ? 'denied' : 'refused'}</span>{:else if !item.result}<span class="tag">updating</span>{/if}
    <span class="chev" class:open><Icon name="chevronRight" size={14} /></span>
  </button>
  {#if open}
    {#if steps.length}
      <ol class="steps">
        {#each steps as s}
          {@const st = s.status === 'done' || s.status === 'in_progress' ? s.status : 'pending'}
          <li class={st}>
            <span class="mark" role="img" aria-label={st.replace('_', ' ')}>{#if st === 'done'}<Icon name="check" size={13} stroke={2.4} />{:else}<span class="dot"></span>{/if}</span>
            <span class="txt">{s.step}</span>
          </li>
        {/each}
      </ol>
    {:else if failed}
      <div class="faint small out">{item.result.output}</div>
    {/if}
  {/if}
</div>

<style>
  .plan { margin: 6px 0; overflow: hidden; background: var(--bg-2); }
  .head { width: 100%; background: none; border: none; border-radius: 0; padding: 7px 10px 7px 12px; gap: 9px; text-align: left; }
  .head:hover:not(:disabled) { background: var(--bg-3); border: none; }
  .ic { color: var(--accent); display: inline-flex; }
  .folded .ic { color: var(--text-3); }
  .name { font-weight: 600; font-size: 13px; }
  .count { font-size: 12px; color: var(--text-3); font-variant-numeric: tabular-nums; }
  .now { font-size: 12px; color: var(--text-2); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .chev { display: inline-flex; color: var(--text-3); transition: transform .15s; }
  .chev.open { transform: rotate(90deg); }
  .steps { list-style: none; margin: 0; padding: 2px 8px 8px; display: flex; flex-direction: column; gap: 1px; }
  .steps li { display: flex; gap: 9px; align-items: baseline; padding: 3px 8px; border-radius: var(--radius); font-size: 13.5px; }
  .steps li { align-items: center; }
  .mark { width: 14px; height: 14px; flex: none; display: grid; place-items: center; color: var(--text-3); }
  /* ○ pending, ◐ in progress, ✓ done */
  .dot { width: 11px; height: 11px; border-radius: 50%; border: 1.6px solid var(--text-3); }
  li.in_progress .dot { border-color: var(--accent); background: linear-gradient(90deg, var(--accent) 50%, transparent 50%); }
  li.done .txt { text-decoration: line-through; color: var(--text-3); }
  li.done .mark { color: var(--ok); }
  li.in_progress { background: var(--accent-bg); }
  li.in_progress .txt { color: var(--text); font-weight: 550; }
  li.pending .txt { color: var(--text-2); }
  .out { padding: 0 12px 8px 36px; white-space: pre-wrap; }
</style>
