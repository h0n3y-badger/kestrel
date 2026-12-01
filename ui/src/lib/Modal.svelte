<script>
  import Icon from './Icon.svelte';

  let { title, onclose = null, wide = false, children, actions } = $props();

  function key(e) {
    if (e.key === 'Escape' && onclose) onclose();
  }
</script>

<svelte:window onkeydown={key} />

<div class="backdrop" role="presentation">
  <div class="modal" class:wide role="dialog" aria-modal="true" aria-label={title}>
    <header class="row">
      <h3 class="grow">{title}</h3>
      {#if onclose}<button class="icon sm" onclick={onclose} aria-label="Close"><Icon name="x" size={16} /></button>{/if}
    </header>
    <div class="body scroll">{@render children()}</div>
    {#if actions}<footer class="row">{@render actions()}</footer>{/if}
  </div>
</div>

<style>
  .backdrop {
    position: fixed; inset: 0; background: rgba(0, 0, 0, .6); backdrop-filter: blur(2px); display: grid; place-items: center; z-index: 50;
    animation: fade .12s ease-out;
  }
  .modal {
    width: min(560px, 92vw); max-height: 86vh; display: flex; flex-direction: column;
    background: var(--bg-2); border: 1px solid var(--line-2); border-radius: var(--radius-xl); box-shadow: var(--shadow);
    animation: pop .14s ease-out;
  }
  .modal.wide { width: min(980px, 94vw); }
  header { padding: 14px 14px 6px 20px; }
  h3 { margin: 0; font-size: 16px; }
  .body { padding: 6px 20px 14px; }
  footer { padding: 12px 20px; border-top: 1px solid var(--line); justify-content: flex-end; }
  @keyframes fade { from { opacity: 0; } }
  @keyframes pop { from { opacity: 0; transform: translateY(6px) scale(.985); } }
</style>
