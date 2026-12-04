<script>
  // "View system prompt": exactly what the model gets as its system message for
  // this chat's next reply, section by section, plus the tools it is offered.
  import { onMount } from 'svelte';
  import { api } from '../lib/api.js';
  import { app } from '../lib/state.svelte.js';
  import Icon from '../lib/Icon.svelte';
  import Modal from '../lib/Modal.svelte';

  let { chatId, onclose } = $props();
  let p = $state(null);
  let error = $state('');
  let all = $state(false);
  let copied = $state(false);

  let modeName = $derived(p ? (app.modes.find((m) => m.id === p.mode)?.name ?? p.mode) : '');

  async function load() {
    error = '';
    try {
      p = await api.previewSystemPrompt(chatId);
    } catch (e) {
      error = String(e);
    }
  }

  async function copy() {
    try {
      await navigator.clipboard.writeText(p.text);
    } catch {
      const ta = document.createElement('textarea');
      ta.value = p.text;
      document.body.appendChild(ta);
      ta.select();
      document.execCommand('copy');
      ta.remove();
    }
    copied = true;
    setTimeout(() => (copied = false), 1500);
  }

  onMount(load);
</script>

<Modal title="System prompt" wide {onclose}>
  <div class="pv col">
    {#if error}
      <div class="error-box small">{error}</div>
    {:else if !p}
      <div class="faint small">Assembling…</div>
    {:else}
      <div class="row meta">
        <span class="tag accent" title="Mode id: {p.mode}">Mode: {modeName}</span>
        <span class="tag" title="Estimated from characters with this chat's calibrated ratio">~{Number(p.tokens_est).toLocaleString()} tokens</span>
        <span class="tag">{p.text.length.toLocaleString()} chars</span>
        <span class="grow"></span>
        <button class="ghost small" onclick={() => (all = !all)}>{all ? 'Collapse all' : 'Expand all'}</button>
        <button class="small" onclick={copy}><Icon name={copied ? 'check' : 'copy'} size={13} /> {copied ? 'Copied' : 'Copy'}</button>
      </div>
      <p class="faint small">What the model gets as its system message on the next reply in this chat. Your own system prompt comes last and takes precedence.</p>

      <div class="col secs">
        {#each p.sections as s, i (i + s.name)}
          <details class="sec card" open={all}>
            <summary class="row"><Icon name="chevronRight" size={13} /><span class="nm grow">{s.name}</span><span class="faint small">{Number(s.chars).toLocaleString()} chars</span></summary>
            <pre>{s.text}</pre>
          </details>
        {:else}
          <div class="faint small">Empty: this chat sends no system prompt.</div>
        {/each}
      </div>

      <div class="col tools">
        <div class="section-title">Tools offered ({p.tools.length})</div>
        {#if p.tools.length}
          <div class="row wrap">{#each p.tools as t}<code>{t}</code>{/each}</div>
        {:else}
          <span class="faint small">None (all off, or the model can't call tools).</span>
        {/if}
      </div>
    {/if}
  </div>
  {#snippet actions()}
    <button class="ghost" onclick={load}>Refresh</button>
    <button onclick={onclose}>Close</button>
  {/snippet}
</Modal>

<style>
  .pv { gap: 10px; }
  .meta { gap: 6px; flex-wrap: wrap; }
  .meta button { display: inline-flex; align-items: center; gap: 5px; }
  p { margin: 0; }
  .secs { gap: 6px; }
  .sec { background: var(--bg); overflow: hidden; }
  .sec summary { list-style: none; cursor: pointer; padding: 7px 12px; gap: 8px; font-size: 13px; }
  .sec summary::-webkit-details-marker { display: none; }
  .sec summary :global(.ic) { color: var(--text-3); transition: transform .15s; }
  .sec[open] summary :global(.ic) { transform: rotate(90deg); }
  .sec summary:hover { background: var(--bg-3); }
  .nm { font-weight: 600; }
  pre { margin: 0; padding: 10px 14px; border-top: 1px solid var(--line); background: var(--bg-deep); white-space: pre-wrap; word-break: break-word; max-height: 340px; overflow: auto; font-size: 12px; }
  .tools { gap: 6px; padding-top: 4px; }
  .wrap { flex-wrap: wrap; gap: 5px; }
  code { padding: 1px 7px; background: var(--bg-3); border: 1px solid var(--line-2); border-radius: var(--radius-pill); font-size: 11.5px; }
</style>
