<script>
  // Collapsible reasoning, streaming live and kept apart from the answer.
  import { untrack } from 'svelte';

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
    <span class="chev">{open ? '▾' : '▸'}</span>
    {#if item.done}
      <span>Thought{item.seconds ? ` for ${item.seconds.toFixed(1)} s` : ''}</span>
    {:else}
      <span class="pulse">Thinking…</span>
    {/if}
    <span class="faint small">{item.tokens ? '' : '~'}{tokens} tokens</span>
  </button>
  {#if open}
    <div class="text scroll" bind:this={box}>{item.text}</div>
  {/if}
</div>

<style>
  .thinking { border-left: 2px solid var(--think); margin: 6px 0; padding-left: 10px; }
  .head { background: none; border: none; padding: 2px 0; color: var(--think); gap: 6px; font-size: 13px; }
  .head:hover { background: none !important; color: #c3b6ea; }
  .chev { width: 10px; }
  .text { white-space: pre-wrap; color: var(--text-2); font-size: 13px; line-height: 1.5; max-height: 280px; padding: 4px 0 6px; }
  .pulse { animation: pulse 1.4s ease-in-out infinite; }
  @keyframes pulse { 50% { opacity: .45; } }
</style>
