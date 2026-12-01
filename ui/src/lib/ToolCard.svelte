<script>
  // One tool call in the transcript. Memory lookups get their own look, because
  // every lookup has to be visible in the chat.
  import Icon from './Icon.svelte';

  let { item } = $props();
  let open = $state(false);

  let isMemory = $derived(item.name === 'search_memory' || item.name === 'read_note');
  let status = $derived(
    !item.result ? (item.needsApproval ? 'waiting for you' : 'running') : item.result.decision === 'denied' ? 'denied' : item.result.ok ? 'done' : 'refused',
  );
  let cls = $derived({ done: 'ok', denied: 'warn', refused: 'bad', running: '', 'waiting for you': 'accent' }[status]);
  let summary = $derived.by(() => {
    const a = item.args ?? {};
    switch (item.name) {
      case 'search_memory': return `“${a.query ?? ''}”`;
      case 'read_note': return `note ${a.id}`;
      case 'run_shell': return a.command ?? '';
      case 'create_note': case 'update_note': return a.title ?? `note ${a.id}`;
      case 'web_search': return `“${a.query ?? ''}”`;
      case 'web_fetch': case 'fetch_url': return (a.url ?? '') + (a.query ? `  — “${a.query}”` : '');
      default:
        if (item.name?.includes('__')) return item.name.split('__')[0] + ': ' + JSON.stringify(a).slice(0, 120);
        return a.path ?? '';
    }
  });
  const icon = { search_memory: 'search', read_note: 'notebook', create_note: 'pencil', update_note: 'pencil', run_shell: 'terminal', write_file: 'pencil', read_file: 'notebook', list_dir: 'notebook', search_files: 'search', web_search: 'globe', web_fetch: 'globe', fetch_url: 'globe' };
</script>

<div class="tool card" class:memory={isMemory}>
  <button class="head row" onclick={() => (open = !open)}>
    <span class="ic"><Icon name={icon[item.name] ?? (item.name?.includes('__') ? 'plug' : 'wrench')} size={15} /></span>
    <span class="name">{isMemory ? 'memory lookup' : item.name?.includes('__') ? item.name.split('__').slice(1).join('__') : item.name}</span>
    <span class="sum mono grow">{summary}</span>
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
  {#if open}
    <div class="detail col">
      <div><div class="section-title">Arguments</div><pre>{JSON.stringify(item.args, null, 2)}</pre></div>
      {#if item.result}
        <div><div class="section-title">Result {item.result.decision ? `(${item.result.decision})` : ''}</div><pre>{item.result.output}</pre></div>
      {/if}
      {#if item.lookup}<div class="faint small">search method: {item.lookup.method}</div>{/if}
    </div>
  {/if}
</div>

<style>
  .tool { margin: 6px 0; overflow: hidden; background: var(--bg-2); }
  .tool.memory { border-color: var(--think-line); background: var(--think-bg); }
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
</style>
