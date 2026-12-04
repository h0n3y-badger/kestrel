<script>
  // "Tools" button under the conversation: switch tool groups and MCP servers
  // on/off for this chat. effective = chat ?? (app && (mode ?? true)): the app
  // setting is a ceiling for the mode, the mode picks within it, and a chat switch
  // wins either way. It's stored in overrides.tools only where it differs from
  // what the chat would inherit.
  import { app } from '../lib/state.svelte.js';
  import { TOOL_GROUPS as GROUPS } from '../lib/harness.js';
  import Icon from '../lib/Icon.svelte';

  // mode: the chat's effective ModeView, or null (harness off: app settings only).
  let { chat, mode = null, modelInfo, onoverrides } = $props();
  let open = $state(false);
  let root = $state();

  let tools = $derived(chat.overrides?.tools ?? {});
  let modeTools = $derived(mode?.tools ?? {});
  let mcpServers = $derived((app.settings?.mcp_servers ?? []).filter((m) => m.enabled));
  let noTools = $derived(Array.isArray(modelInfo?.capabilities) && modelInfo.capabilities.length > 0 && !modelInfo.capabilities.includes('tools'));
  let appDefault = (g) => !!g.app(app.settings ?? {});
  // What the chat inherits: the mode's choice, within the app setting.
  let inheritedOn = (g) => appDefault(g) && (modeTools[g.key] ?? true);
  // chat: overridden here; app: off in Settings, or the mode leaves it to Settings; mode: the mode decides.
  let source = (g) => (tools[g.key] != null ? 'chat' : !appDefault(g) || modeTools[g.key] == null ? 'app' : 'mode');
  let groupOn = (g) => tools[g.key] ?? inheritedOn(g);
  // Listed servers are enabled app-wide, so only the mode can turn one off.
  let mcpInherited = (name) => modeTools.mcp?.[name] ?? true;
  let mcpOn = (name) => tools.mcp?.[name] ?? mcpInherited(name);
  let onCount = $derived(GROUPS.filter(groupOn).length + mcpServers.filter((m) => mcpOn(m.name)).length);
  let total = $derived(GROUPS.length + mcpServers.length);
  let changed = $derived(Object.keys(tools).length > 0);

  function setTool(g, on) {
    const t = { ...tools };
    if (on === inheritedOn(g)) delete t[g.key];
    else t[g.key] = on;
    write(t);
  }
  function setMcp(name, on) {
    const t = { ...tools, mcp: { ...(tools.mcp ?? {}) } };
    if (on === mcpInherited(name)) delete t.mcp[name];
    else t.mcp[name] = on;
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
      <div class="row"><b class="grow">Tools in this chat</b>{#if changed}<button class="ghost small" onclick={() => write({})} title={mode ? `Back to the ${mode.name} mode's defaults and the app settings` : 'Back to the app settings'}>↺ defaults</button>{/if}</div>
      {#if noTools}<div class="small warnline">{chat.model} can't call tools.</div>{/if}
      {#each GROUPS as g}
        {@const src = source(g)}
        <label class="row opt" data-group={g.key}>
          <input type="checkbox" checked={groupOn(g)} onchange={(e) => setTool(g, e.currentTarget.checked)} />
          <span class="grow">{g.label} <span class="faint small">{g.hint}</span></span>
          {#if src === 'chat'}<span class="tag accent" title="Set for this chat; without it: {inheritedOn(g) ? 'on' : 'off'}">chat</span>
          {:else if src === 'mode'}<span class="src" title="{modeTools[g.key] ? 'On' : 'Off'} in the {mode.name} mode">{(mode.name || mode.id).toLowerCase()}</span>
          {:else}<span class="src" title={appDefault(g) ? 'On in Settings → General' : `Off in Settings → General${mode && modeTools[g.key] ? ` (the ${mode.name} mode can't turn it on; switch it on here for this chat)` : ''}`}>app</span>{/if}
        </label>
      {/each}
      {#if mcpServers.length}
        <div class="faint small">MCP servers</div>
        {#each mcpServers as m}
          {@const on = mcpOn(m.name)}
          <label class="row opt">
            <input type="checkbox" checked={on} onchange={(e) => setMcp(m.name, e.currentTarget.checked)} />
            <span class="grow mono">{m.name}</span>
            {#if tools.mcp?.[m.name] != null}<span class="tag accent">chat</span>
            {:else if modeTools.mcp?.[m.name] != null}<span class="src" title="Default of the {mode.name} mode">{(mode.name || mode.id).toLowerCase()}</span>{/if}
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
    position: absolute; bottom: calc(100% + 8px); left: 0; width: 340px; padding: 12px 14px; gap: 7px; z-index: 40;
    background: var(--bg-2); border: 1px solid var(--line-2); border-radius: var(--radius-xl); box-shadow: var(--shadow);
  }
  .opt { gap: 9px; cursor: pointer; color: var(--text); font-size: 13px; padding: 3px 2px; border-radius: var(--radius); }
  .opt:hover { background: var(--bg-3); }
  .warnline { color: var(--warn); }
  .mono { font-size: 12px; }
  /* inherited from the mode: same look as a dial's source label */
  .src { font-size: 10.5px; color: var(--text-3); padding: 0 6px; border-radius: var(--radius-pill); background: var(--bg-3); white-space: nowrap; }
</style>
