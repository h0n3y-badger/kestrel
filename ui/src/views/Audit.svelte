<script>
  import { onMount } from 'svelte';
  import { api } from '../lib/api.js';

  let entries = $state([]);
  let filter = $state('');
  let open = $state(null);
  let timer;

  async function load() {
    entries = await api.audit(500, filter.trim() || null);
  }
  function onFilter() {
    clearTimeout(timer);
    timer = setTimeout(load, 200);
  }
  const cls = { auto: '', approved: 'ok', allowed: 'accent', unbound: 'warn', denied: 'warn', blocked: 'bad', refused: 'bad' };

  onMount(() => {
    load();
    const t = setInterval(load, 4000);
    return () => clearInterval(t);
  });
</script>

<div class="audit col">
  <div class="row">
    <h2 class="grow">Audit log</h2>
    <input placeholder="Filter by tool, path, command, decision…" bind:value={filter} oninput={onFilter} />
  </div>
  <p class="faint small">Every tool call the model made: what it asked for, whether it ran (automatic for read-only tools, approved or denied by you, or refused by a safeguard), and what came back.</p>
  <div class="scroll grow">
    <table>
      <thead><tr><th>Time</th><th>Tool</th><th>Arguments</th><th>Decision</th><th>Result</th></tr></thead>
      <tbody>
        {#each entries as e (e.id)}
          <tr class:open={open === e.id} onclick={() => (open = open === e.id ? null : e.id)}>
            <td class="nowrap faint">{new Date(e.ts).toLocaleString()}</td>
            <td class="mono">{e.tool}</td>
            <td class="mono clip">{JSON.stringify(e.args)}</td>
            <td><span class="tag {cls[e.decision] ?? ''}">{e.decision}</span></td>
            <td class="clip">{e.ok ? '' : '✗ '}{e.result.split('\n')[0]}</td>
          </tr>
          {#if open === e.id}
            <tr class="detail"><td colspan="5">
              <div class="faint small">chat #{e.chat_id ?? '–'} · {e.model ?? ''}</div>
              <pre>{JSON.stringify(e.args, null, 2)}</pre>
              <pre>{e.result}</pre>
            </td></tr>
          {/if}
        {:else}
          <tr><td colspan="5" class="faint">No tool calls yet.</td></tr>
        {/each}
      </tbody>
    </table>
  </div>
</div>

<style>
  .audit { height: 100%; padding: 14px 20px; }
  h2 { margin: 0; font-size: 18px; }
  input { width: 360px; }
  table { width: 100%; border-collapse: collapse; table-layout: fixed; }
  th { text-align: left; font-weight: 500; color: var(--text-3); font-size: 12px; padding: 6px 8px; border-bottom: 1px solid var(--line); position: sticky; top: 0; background: var(--bg); }
  th:nth-child(1) { width: 170px; } th:nth-child(2) { width: 120px; } th:nth-child(4) { width: 100px; }
  td { padding: 6px 8px; border-bottom: 1px solid var(--line); vertical-align: top; }
  tr:not(.detail) { cursor: pointer; }
  tr:not(.detail):hover { background: var(--bg-2); }
  .clip { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .nowrap { white-space: nowrap; font-size: 12px; }
  pre { white-space: pre-wrap; word-break: break-word; background: var(--bg-deep); padding: 8px; border-radius: 6px; max-height: 320px; overflow: auto; }
</style>
