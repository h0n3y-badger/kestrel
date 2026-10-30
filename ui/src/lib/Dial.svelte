<script>
  // A labelled slider whose value may be inherited. Shows where the value comes
  // from, and a reset that drops the override at this level.
  let { label, min, max, step, value = null, inherited = null, source = '', onchange, onreset = null, fmt = (v) => v } = $props();
  let shown = $derived(value ?? inherited);
</script>

<div class="dial" class:overridden={value != null}>
  <div class="row top">
    <span class="lbl grow">{label}</span>
    <span class="val mono">{shown == null ? 'model default' : fmt(shown)}</span>
    {#if value != null && onreset}
      <button class="ghost small reset" title="Use the {source || 'inherited'} value" onclick={onreset}>↺</button>
    {:else if source}
      <span class="src faint">{source}</span>
    {/if}
  </div>
  <input type="range" {min} {max} {step} value={shown ?? min} oninput={(e) => onchange(Number(e.currentTarget.value))} />
</div>

<style>
  .dial { min-width: 150px; }
  .top { gap: 6px; height: 22px; }
  .lbl { font-size: 12px; color: var(--text-2); }
  .val { font-size: 12px; }
  .overridden .val { color: var(--accent-2); }
  .src { font-size: 10px; text-transform: uppercase; letter-spacing: .06em; }
  .reset { padding: 0 5px; }
  input { width: 100%; }
</style>
