<script>
  // One tool call in the transcript. Memory lookups get their own look, because
  // every lookup has to be visible in the chat.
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
  const icon = { search_memory: '🔎', read_note: '📒', create_note: '📝', update_note: '📝', run_shell: '⌘', write_file: '✎', read_file: '📄', list_dir: '📁', search_files: '🔍', web_search: '🌐', web_fetch: '📰', fetch_url: '📰' };
</script>

<div class="tool card" class:memory={isMemory}>
  <button class="head row" onclick={() => (open = !open)}>
    <span class="ic">{icon[item.name] ?? '⚙'}</span>
    <span class="name">{isMemory ? 'memory lookup' : item.name?.includes('__') ? item.name.split('__').slice(1).join('__') : item.name}</span>
    <span class="sum mono grow">{summary}</span>
    <span class="tag {cls}">{status}</span>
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
  .tool { margin: 6px 0; overflow: hidden; }
  .tool.memory { border-color: #4a3f6a; background: #1f1c2a; }
  .head { width: 100%; background: none; border: none; border-radius: 0; padding: 7px 10px; gap: 8px; text-align: left; }
  .ic { width: 18px; text-align: center; }
  .name { font-weight: 600; font-size: 13px; }
  .sum { color: var(--text-2); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .hits { margin: 0; padding: 0 12px 8px 38px; font-size: 13px; }
  .hits li { margin: 2px 0; }
  .pad { padding: 0 12px 8px 38px; }
  .detail { padding: 4px 12px 10px; border-top: 1px solid var(--line); }
  pre { margin: 4px 0 0; padding: 8px; background: #0f0e12; border-radius: 6px; white-space: pre-wrap; word-break: break-word; max-height: 300px; overflow: auto; }
</style>
