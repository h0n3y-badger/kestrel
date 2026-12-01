<script>
  // A labelled slider whose value may be inherited. Shows where the value comes
  // from, and a reset that drops the override at this level.
  let { label, min, max, step, value = null, inherited = null, source = '', onchange, onreset = null, fmt = (v) => v } = $props();
  let shown = $derived(value ?? inherited);
  let pct = $derived(shown == null ? 0 : ((shown - min) / (max - min)) * 100);
</script>

<div class="dial" class:overridden={value != null}>
  <div class="row top">
    <span class="lbl grow">{label}</span>
    {#if value != null && onreset}
      <button class="ghost small reset" title="Use the {source || 'inherited'} value" onclick={onreset}>↺</button>
    {:else if source && shown != null}
      <span class="src">{source === 'ollama' ? 'default' : source}</span>
    {/if}
    <span class="val mono">{shown == null ? 'default' : fmt(shown)}</span>
  </div>
  <input type="range" {min} {max} {step} value={shown ?? min} style="--p:{pct}%" oninput={(e) => onchange(Number(e.currentTarget.value))} aria-label={label} />
</div>

<style>
  .dial { min-width: 150px; }
  .top { gap: 6px; height: 22px; }
  .lbl { font-size: 13px; color: var(--text); }
  .val { font-size: 12px; color: var(--text-2); min-width: 34px; text-align: right; }
  .overridden .val { color: var(--accent); }
  .src { font-size: 10.5px; color: var(--text-3); padding: 0 6px; border-radius: var(--radius-pill); background: var(--bg-3); }
  .reset { padding: 0 6px; }
  input {
    width: 100%; height: 18px; -webkit-appearance: none; appearance: none; background: transparent; cursor: pointer;
  }
  input::-webkit-slider-runnable-track {
    height: 4px; border-radius: 2px;
    background: linear-gradient(to right, var(--text-3) var(--p), var(--bg-4) var(--p));
  }
  .overridden input::-webkit-slider-runnable-track { background: linear-gradient(to right, var(--accent) var(--p), var(--bg-4) var(--p)); }
  input::-webkit-slider-thumb {
    -webkit-appearance: none; width: 14px; height: 14px; border-radius: 50%; margin-top: -5px;
    background: var(--text); border: 2px solid var(--bg);
  }
  .overridden input::-webkit-slider-thumb { background: var(--accent); }
  input::-moz-range-track { height: 4px; border-radius: 2px; background: linear-gradient(to right, var(--text-3) var(--p), var(--bg-4) var(--p)); }
  .overridden input::-moz-range-track { background: linear-gradient(to right, var(--accent) var(--p), var(--bg-4) var(--p)); }
  input::-moz-range-thumb { width: 10px; height: 10px; border-radius: 50%; background: var(--text); border: 2px solid var(--bg); }
  .overridden input::-moz-range-thumb { background: var(--accent); }
</style>
