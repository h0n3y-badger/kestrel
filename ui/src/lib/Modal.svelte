<script>
  let { title, onclose = null, wide = false, children, actions } = $props();

  function key(e) {
    if (e.key === 'Escape' && onclose) onclose();
  }
</script>

<svelte:window onkeydown={key} />

<div class="backdrop" role="presentation">
  <div class="modal card" class:wide role="dialog" aria-modal="true" aria-label={title}>
    <header class="row">
      <h3 class="grow">{title}</h3>
      {#if onclose}<button class="ghost" onclick={onclose} aria-label="Close">✕</button>{/if}
    </header>
    <div class="body scroll">{@render children()}</div>
    {#if actions}<footer class="row">{@render actions()}</footer>{/if}
  </div>
</div>

<style>
  .backdrop {
    position: fixed; inset: 0; background: rgba(8, 7, 10, .62); display: grid; place-items: center; z-index: 50;
  }
  .modal { width: min(560px, 92vw); max-height: 86vh; display: flex; flex-direction: column; box-shadow: 0 20px 60px #000a; }
  .modal.wide { width: min(980px, 94vw); }
  header { padding: 12px 14px 6px 18px; }
  h3 { margin: 0; font-size: 16px; }
  .body { padding: 6px 18px 12px; }
  footer { padding: 12px 18px; border-top: 1px solid var(--line); justify-content: flex-end; }
</style>
