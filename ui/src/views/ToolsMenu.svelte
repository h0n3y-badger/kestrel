<script>
  // "Tools" button under the conversation: switch tool groups and MCP servers
  // on/off for this chat. Unset = the app setting; stored in overrides.tools.
  import { app } from '../lib/state.svelte.js';
  import Icon from '../lib/Icon.svelte';

  let { chat, modelInfo, onoverrides } = $props();
  let open = $state(false);
  let root = $state();

  const GROUPS = [
    { key: 'fs_read', label: 'Read files', hint: 'list, read, search', app: (s) => s.tools_fs_read },
    { key: 'fs_write', label: 'Write files', hint: 'asks every time', app: (s) => s.tools_fs_write },
    { key: 'memory', label: 'Search notes', hint: 'your memory', app: (s) => s.tools_memory },
    { key: 'notes_write', label: 'Save notes', hint: 'asks every time', app: (s) => s.tools_notes_write },
    { key: 'web', label: 'Web search', hint: 'search + read pages', app: (s) => s.tools_web },
    { key: 'shell', label: 'Shell', hint: 'sandboxed, asks', app: (s) => s.shell?.enabled },
  ];

  let tools = $derived(chat.overrides?.tools ?? {});
  let mcpServers = $derived((app.settings?.mcp_servers ?? []).filter((m) => m.enabled));
  let noTools = $derived(Array.isArray(modelInfo?.capabilities) && modelInfo.capabilities.length > 0 && !modelInfo.capabilities.includes('tools'));
  let appDefault = (g) => !!g.app(app.settings ?? {});
  let groupOn = (g) => tools[g.key] ?? appDefault(g);
  let onCount = $derived(GROUPS.filter(groupOn).length + mcpServers.filter((m) => tools.mcp?.[m.name] ?? true).length);
  let total = $derived(GROUPS.length + mcpServers.length);
  let changed = $derived(Object.keys(tools).length > 0);

  function setTool(g, on) {
    const t = { ...tools };
    if (on === appDefault(g)) delete t[g.key];
    else t[g.key] = on;
    write(t);
  }
  function setMcp(name, on) {
    const t = { ...tools, mcp: { ...(tools.mcp ?? {}) } };
    if (on) delete t.mcp[name];
    else t.mcp[name] = false;
    if (!Object.keys(t.mcp).length) delete t.mcp;
    write(t);
  }
  function write(t) {
    const o = { ...(chat.overrides ?? {}) };
    if (Object.keys(t).length) o.tools = t;
    else delete o.tools;
    onoverrides(o);
  }

  function outside(e) {
    if (open && root && !root.contains(e.target)) open = false;
  }
  function key(e) {
    if (open && e.key === 'Escape') open = false;
  }
</script>

<svelte:window onclick={outside} onkeydown={key} />

<div class="tools" bind:this={root}>
  <button class="pill" class:changed onclick={() => (open = !open)} aria-expanded={open} title="Tools this chat may use">
    <Icon name="wrench" size={15} />Tools <span class="n">{onCount}/{total}</span>
  </button>
  {#if open}
    <div class="menu card col" role="menu">
      <div class="row"><b class="grow">Tools in this chat</b>{#if changed}<button class="ghost small" onclick={() => write({})} title="Back to the app settings">↺ defaults</button>{/if}</div>
      {#if noTools}<div class="small warnline">{chat.model} can't call tools.</div>{/if}
      {#each GROUPS as g}
        <label class="row opt">
          <input type="checkbox" checked={groupOn(g)} onchange={(e) => setTool(g, e.currentTarget.checked)} />
          <span class="grow">{g.label} <span class="faint small">{g.hint}</span></span>
          {#if tools[g.key] != null}<span class="tag accent" title="Differs from Settings">chat</span>{/if}
        </label>
      {/each}
      {#if mcpServers.length}
        <div class="faint small">MCP servers</div>
        {#each mcpServers as m}
          {@const on = tools.mcp?.[m.name] ?? true}
          <label class="row opt">
            <input type="checkbox" checked={on} onchange={(e) => setMcp(m.name, e.currentTarget.checked)} />
            <span class="grow mono">{m.name}</span>
            {#if !on}<span class="tag accent">chat</span>{/if}
          </label>
        {/each}
      {/if}
      <div class="faint small">From the next message. Turned-off tools aren't offered; calls to them are refused.</div>
    </div>
  {/if}
</div>

<style>
  .tools { position: relative; }
  .n { color: var(--text-3); font-variant-numeric: tabular-nums; }
  .changed, .changed .n { color: var(--accent); }
  .menu {
    position: absolute; bottom: calc(100% + 8px); left: 0; width: 310px; padding: 12px 14px; gap: 7px; z-index: 40;
    background: var(--bg-2); border: 1px solid var(--line-2); border-radius: var(--radius-xl); box-shadow: var(--shadow);
  }
  .opt { gap: 9px; cursor: pointer; color: var(--text); font-size: 13px; padding: 3px 2px; border-radius: var(--radius); }
  .opt:hover { background: var(--bg-3); }
  .warnline { color: var(--warn); }
  .mono { font-size: 12px; }
</style>
