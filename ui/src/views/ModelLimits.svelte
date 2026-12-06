<script>
  // A model's own thinking / reply / time limits (ModelSettings.budgets), over
  // the chat mode's and Settings → General → Runaway safeguards. Blank =
  // inherit. Resolution: Budgets::for_model in crates/kestrel-core/src/guard.rs.
  import { app } from '../lib/state.svelte.js';

  /** budgets: { thinking_tokens, total_tokens, wall_seconds } (null = inherit); set(key, value|null) */
  let { budgets = {}, set, compact = false } = $props();

  const ANSWER_ROOM = 8192; // guard::ANSWER_ROOM
  let base = $derived(app.settings?.budgets ?? { thinking_tokens: 8192, total_tokens: 16384, wall_seconds: 600 });
  let think = $derived(budgets?.thinking_tokens ?? null);
  let unlimited = $derived(think === 0);

  function num(v) {
    if (v === '' || v == null) return null;
    const n = Math.round(Number(v));
    return Number.isFinite(n) && n >= 0 ? n : null;
  }

  let replyHint = $derived(
    budgets?.total_tokens != null
      ? ''
      : think == null
        ? `default (${base.total_tokens || 'none'})`
        : think === 0
          ? 'none (thinking is unlimited)'
          : `at least ${think + ANSWER_ROOM}`,
  );
</script>

<div class="col limits">
  <div class="grid" class:compact>
    <div class="col tight">
      <label for="lim-think">Thinking budget per block (tokens)</label>
      <div class="row">
        <input id="lim-think" class="grow" type="number" min="256" step="1024" disabled={unlimited}
          value={unlimited ? '' : (think ?? '')}
          placeholder={unlimited ? 'unlimited' : `default (${base.thinking_tokens || 'unlimited'})`}
          oninput={(e) => set('thinking_tokens', num(e.currentTarget.value) || null)} />
        <label class="chk"><input type="checkbox" checked={unlimited} onchange={(e) => set('thinking_tokens', e.currentTarget.checked ? 0 : null)} /> Unlimited</label>
      </div>
    </div>
    <div class="col tight">
      <label for="lim-reply">Reply budget (tokens, 0 = none)</label>
      <input id="lim-reply" type="number" min="0" step="1024" value={budgets?.total_tokens ?? ''} placeholder={replyHint}
        oninput={(e) => set('total_tokens', num(e.currentTarget.value))} />
    </div>
    <div class="col tight">
      <label for="lim-time">Time limit per reply (s, 0 = none)</label>
      <input id="lim-time" type="number" min="0" step="60" value={budgets?.wall_seconds ?? ''} placeholder={`default (${base.wall_seconds ? `${base.wall_seconds} s` : 'none'})`}
        oninput={(e) => set('wall_seconds', num(e.currentTarget.value))} />
    </div>
  </div>
  <div class="faint small">
    Each tool round starts a new thinking block. The reply budget counts thinking and answer across all rounds;
    left blank, it grows to fit this model's thinking budget. Blank fields use the chat's mode, else Settings → General → Runaway safeguards.
    Applies from the next message, no reload.
    {#if (think === 0 || think > 16384) && budgets?.wall_seconds == null && base.wall_seconds > 0}
      <span class="warn">Long thinking may need a longer time limit than {base.wall_seconds} s.</span>
    {/if}
  </div>
</div>

<style>
  .grid { display: grid; grid-template-columns: repeat(3, 1fr); gap: 10px 18px; }
  .grid.compact { grid-template-columns: 1fr 1fr; }
  .tight { gap: 4px; }
  .tight > input, .grow { min-width: 0; width: 100%; }
  label { font-size: 13px; }
  label.chk { display: flex; align-items: center; gap: 5px; font-size: 12px; }
  .warn { color: var(--warn); }
</style>
