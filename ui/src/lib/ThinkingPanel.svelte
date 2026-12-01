<script>
  // Collapsible reasoning, streaming live and kept apart from the answer.
  import { untrack } from 'svelte';
  import Icon from './Icon.svelte';

  let { item, hiddenByDefault = false } = $props();
  // The setting picks the initial state; after that the user's toggle wins.
  let open = $state(untrack(() => !hiddenByDefault));
  let box = $state();
  let tokens = $derived(item.tokens ?? Math.round(item.text.length / 4));

  $effect(() => {
    item.text;
    if (open && box && !item.done) box.scrollTop = box.scrollHeight;
  });
</script>

<div class="thinking" class:live={!item.done}>
  <button class="head row" onclick={() => (open = !open)} aria-expanded={open}>
    {#if item.done}
      <span>Thought{item.seconds ? ` for ${item.seconds.toFixed(1)} s` : ''}</span>
    {:else}
      <span class="shimmer">Thinking…</span>
    {/if}
    <span class="tok">{item.tokens ? '' : '~'}{tokens} tokens</span>
    <span class="chev" class:open><Icon name="chevronRight" size={14} /></span>
  </button>
  {#if open}
    <div class="text scroll" bind:this={box}>{item.text}</div>
  {/if}
</div>

<style>
  .thinking { margin: 2px 0 8px; }
  .head { background: none; border: none; padding: 3px 0; color: var(--text-2); gap: 8px; font-size: 13px; }
  .head:hover:not(:disabled) { background: none; color: var(--text); }
  .tok { color: var(--text-3); font-size: 12px; }
  .chev { display: inline-flex; color: var(--text-3); transition: transform .15s; }
  .chev.open { transform: rotate(90deg); }
  .text {
    white-space: pre-wrap; color: var(--text-3); font-size: 13px; line-height: 1.55; max-height: 300px;
    margin: 4px 0 2px; padding: 2px 0 2px 14px; border-left: 2px solid var(--think-line);
  }
  .live .text { border-left-color: var(--think); }
  .shimmer {
    background: linear-gradient(90deg, var(--text-3) 0%, var(--think) 50%, var(--text-3) 100%);
    background-size: 200% 100%; -webkit-background-clip: text; background-clip: text; color: transparent;
    animation: shimmer 1.6s linear infinite;
  }
  @keyframes shimmer { from { background-position: 200% 0; } to { background-position: -200% 0; } }
</style>
