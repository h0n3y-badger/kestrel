<script>
  // One tool call in the transcript. Memory lookups get their own look, because
  // every lookup has to be visible in the chat. calculate is one line; edit_file
  // shows its path and the replaced text. update_plan has its own card (PlanCard).
  import Icon from './Icon.svelte';
  import { argsOf } from './harness.js';

  let { item } = $props();
  let open = $state(false);

  let a = $derived(argsOf(item.args));
  let isMemory = $derived(item.name === 'search_memory' || item.name === 'read_note' || item.name === 'list_notes');
  let status = $derived(
    !item.result ? (item.needsApproval ? 'waiting for you' : 'running') : item.result.decision === 'denied' ? 'denied' : item.result.decision === 'blocked' ? 'blocked' : item.result.ok ? 'done' : 'refused',
  );
  let cls = $derived({ done: 'ok', denied: 'warn', blocked: 'bad', refused: 'bad', running: '', 'waiting for you': 'accent' }[status]);
  let summary = $derived.by(() => {
    switch (item.name) {
      case 'search_memory': return `“${a.query ?? ''}”`;
      case 'read_note': return `note ${a.id}`;
      case 'list_notes': return a.limit ? `latest ${a.limit}` : 'all notes';
      case 'append_note': return `note ${a.id}`;
      case 'run_shell': return a.command ?? '';
      case 'create_note': case 'update_note': return a.title ?? `note ${a.id}`;
      case 'web_search': return `“${a.query ?? ''}”`;
      case 'web_fetch': case 'fetch_url': return (a.url ?? '') + (a.query ? `  — “${a.query}”` : '');
      case 'find_files': return (a.pattern ?? '') + (a.path ? `  in ${a.path}` : '');
      case 'edit_file': return (a.path ?? '') + (a.replace_all ? '  (all occurrences)' : '');
      default:
        if (item.name?.includes('__')) return item.name.split('__')[0] + ': ' + JSON.stringify(a).slice(0, 120);
        return a.path ?? '';
    }
  });
  const icon = {
    search_memory: 'search', read_note: 'notebook', list_notes: 'notebook', create_note: 'pencil', update_note: 'pencil', append_note: 'pencil',
    run_shell: 'terminal', write_file: 'pencil', edit_file: 'pencil', read_file: 'notebook', list_dir: 'folder', search_files: 'search', find_files: 'search',
    web_search: 'globe', web_fetch: 'globe', fetch_url: 'globe', calculate: 'calc',
  };

  // calculate: "expression = result" (or the error).
  let calcLine = $derived.by(() => {
    if (item.name !== 'calculate') return '';
    const expr = String(a.expression ?? '').trim();
    if (!item.result) return `${expr} = …`;
    const out = (item.result.output ?? '').trim();
    if (!item.result.ok) return `${expr} → ${out.split('\n')[0]}`;
    return out.includes('=') ? out : `${expr} = ${out}`;
  });

  // edit_file: a few lines of the old and new text.
  const SNIP = 6;
  function lines(t) {
    const all = String(t ?? '').replace(/\n$/, '').split('\n');
    return { shown: all.slice(0, SNIP), more: Math.max(0, all.length - SNIP) };
  }
  let oldSnip = $derived(item.name === 'edit_file' ? lines(a.old_text) : null);
  let newSnip = $derived(item.name === 'edit_file' ? lines(a.new_text) : null);

  let trunc = $derived(item.result?.truncated);
  const n = (x) => Number(x ?? 0).toLocaleString();
</script>

{#snippet badges()}
  {#if item.result?.elided}<span class="tag" title="Kept here and in the audit log, but no longer sent to the model to save context">dropped from model context</span>{/if}
  {#if trunc}<span class="tag warn" title="The model saw the first {n(trunc.shown)} of {n(trunc.total)} characters; the full output is in the audit log">truncated: {n(trunc.shown)}/{n(trunc.total)} chars</span>{/if}
  {#if item.result?.decision === 'allowed'}<span class="tag accent" title="Auto mode ran this without asking: {item.result.reason}">auto</span>{:else if item.result?.decision === 'unbound'}<span class="tag warn" title="Unbound mode: ran without asking">unbound</span>{/if}
{/snippet}

{#if item.name === 'calculate'}
  <div class="tool card calc" class:bad={item.result && !item.result.ok}>
    <button class="head row" onclick={() => (open = !open)} aria-expanded={open}>
      <span class="ic"><Icon name="calc" size={14} /></span>
      <span class="sum mono grow calcline">{calcLine}</span>
      {@render badges()}
      {#if status !== 'done'}<span class="tag {cls}">{status}</span>{/if}
    </button>
    {#if open && item.result}
      <div class="detail col"><pre>{item.result.output}</pre></div>
    {/if}
  </div>
{:else}
  <div class="tool card" class:memory={isMemory} class:elided={item.result?.elided}>
    <button class="head row" onclick={() => (open = !open)} aria-expanded={open}>
      <span class="ic"><Icon name={icon[item.name] ?? (item.name?.includes('__') ? 'plug' : 'wrench')} size={15} /></span>
      <span class="name">{isMemory ? 'memory lookup' : item.name?.includes('__') ? item.name.split('__').slice(1).join('__') : item.name}</span>
      <span class="sum mono grow">{summary}</span>
      {@render badges()}
      <span class="tag {cls}">{status}</span>
      <span class="chev" class:open><Icon name="chevronRight" size={14} /></span>
    </button>
    {#if isMemory && item.lookup?.hits?.length}
      <ul class="hits">
        {#each item.lookup.hits as h}
          <li><span class="faint">#{h.id}</span> {h.title}{#if h.snippet}<span class="faint"> — {h.snippet}</span>{/if}</li>
        {/each}
      </ul>
    {:else if isMemory && item.result && !open}
      <div class="faint small pad">{item.result.output.split('\n')[0]}</div>
    {/if}
    {#if oldSnip && !open}
      <div class="diff snip">
        {#each oldSnip.shown as l}<div class="del">- {l}</div>{/each}
        {#if oldSnip.more}<div class="more">  … {oldSnip.more} more line{oldSnip.more > 1 ? 's' : ''}</div>{/if}
        {#each newSnip.shown as l}<div class="add">+ {l}</div>{/each}
        {#if newSnip.more}<div class="more">  … {newSnip.more} more line{newSnip.more > 1 ? 's' : ''}</div>{/if}
      </div>
    {/if}
    {#if open}
      <div class="detail col">
        <div><div class="section-title">Arguments</div><pre>{JSON.stringify(a, null, 2)}</pre></div>
        {#if item.result}
          <div><div class="section-title">Result {item.result.decision ? `(${item.result.decision})` : ''}</div><pre>{item.result.output}</pre></div>
        {/if}
        {#if item.result?.reason}<div class="faint small">auto mode: {item.result.reason}</div>{/if}
        {#if item.lookup}<div class="faint small">search method: {item.lookup.method}</div>{/if}
      </div>
    {/if}
  </div>
{/if}

<style>
  .tool { margin: 6px 0; overflow: hidden; background: var(--bg-2); }
  .tool.memory { border-color: var(--think-line); background: var(--think-bg); }
  .tool.elided { opacity: .8; }
  .head { width: 100%; background: none; border: none; border-radius: 0; padding: 7px 10px 7px 12px; gap: 9px; text-align: left; }
  .head:hover:not(:disabled) { background: var(--bg-3); border: none; }
  .ic { color: var(--text-3); display: inline-flex; }
  .memory .ic { color: var(--think); }
  .name { font-weight: 600; font-size: 13px; font-family: var(--mono); }
  .sum { color: var(--text-3); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-size: 12px; }
  .chev { display: inline-flex; color: var(--text-3); transition: transform .15s; }
  .chev.open { transform: rotate(90deg); }
  .hits { margin: 0; padding: 0 12px 8px 36px; font-size: 13px; }
  .hits li { margin: 2px 0; }
  .pad { padding: 0 12px 8px 36px; }
  .detail { padding: 6px 12px 10px; border-top: 1px solid var(--line); }
  pre { margin: 4px 0 0; padding: 8px 10px; background: var(--bg-deep); border: 1px solid var(--line); border-radius: var(--radius); white-space: pre-wrap; word-break: break-word; max-height: 300px; overflow: auto; }

  /* calculate: a slim one-liner */
  .calc { display: inline-block; max-width: 100%; margin: 4px 0; }
  .calc .head { padding: 4px 12px 4px 10px; gap: 8px; }
  .calcline { color: var(--text); font-size: 12.5px; }
  .calc.bad .calcline { color: var(--bad); }

  /* edit_file: replaced text */
  .snip { margin: 0 12px 10px 36px; padding: 6px 0; font-size: 11.5px; max-height: 220px; }
  .snip .more { color: var(--text-3); }
</style>
