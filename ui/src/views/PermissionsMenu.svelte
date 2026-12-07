<script>
  // "Permissions" button in the composer: who answers the tool calls that would
  // ask. normal = you, every time; auto = jess (Kestrel's safety model) allows
  // routine calls, refuses dangerous ones and asks about the rest; unbound = yes
  // to everything. Unset = the app default (Settings → Harness); stored in
  // overrides.permissions.
  import { app } from '../lib/state.svelte.js';
  import Icon from '../lib/Icon.svelte';

  let { chat, onoverrides } = $props();
  let open = $state(false);
  let root = $state();

  const MODES = [
    { id: 'normal', name: 'Normal', d: 'Asks you before every edit, command, note change and unlisted web page.' },
    { id: 'auto', name: 'Auto', d: 'jess decides: routine calls run, dangerous ones are refused, anything unclear asks you.' },
    { id: 'unbound', name: 'Unbound', d: 'Says yes to everything without asking. The sandbox and path rules still apply.' },
  ];

  let defaultId = $derived(MODES.some((m) => m.id === app.settings?.permission_mode) ? app.settings.permission_mode : 'normal');
  let current = $derived(MODES.find((m) => m.id === chat.overrides?.permissions) ?? MODES.find((m) => m.id === defaultId));
  let changed = $derived(chat.overrides?.permissions != null);

  function pick(id) {
    open = false;
    const o = { ...(chat.overrides ?? {}) };
    if (id === defaultId) delete o.permissions;
    else o.permissions = id;
    if ((o.permissions ?? null) !== (chat.overrides?.permissions ?? null)) onoverrides(o);
  }

  function settings() {
    open = false;
    app.settingsTab = 'harness';
    app.view = 'settings';
  }

  function outside(e) {
    if (open && root && !root.contains(e.target)) open = false;
  }
  function key(e) {
    if (open && e.key === 'Escape') open = false;
  }
</script>

<svelte:window onclick={outside} onkeydown={key} />

<div class="perms" bind:this={root}>
  <button
    class="pill {current.id}"
    class:changed
    onclick={() => (open = !open)}
    aria-expanded={open}
    aria-label="Permissions"
    data-permissions={current.id}
    title="Permissions: {current.name} · {current.d}"
  >
    <Icon name="shield" size={14} />{current.name}<Icon name="chevronDown" size={13} />
  </button>
  {#if open}
    <div class="menu card col" role="menu">
      <div class="row"><b class="grow">Permissions for this chat</b>{#if changed}<button class="ghost small" onclick={() => pick(defaultId)} title="Use the app's default">↺ default</button>{/if}</div>
      <div class="list col">
        {#each MODES as m (m.id)}
          <button class="opt row" class:sel={m.id === current.id} role="menuitemradio" aria-checked={m.id === current.id} data-perm={m.id} onclick={() => pick(m.id)}>
            <span class="col txt">
              <span class="n {m.id}">{m.name}{#if m.id === defaultId}<span class="tag">default</span>{/if}</span>
              <span class="d">{m.d}</span>
            </span>
            {#if m.id === current.id}<span class="chk"><Icon name="check" size={15} /></span>{/if}
          </button>
        {/each}
      </div>
      {#if current.id === 'unbound'}
        <div class="small warnline">Nothing is checked before it runs. Use it in a workspace you can restore (git), not with untrusted web pages or MCP servers.</div>
      {/if}
      <div class="faint small">Takes effect from the next tool call. <a href="#harness" onclick={(e) => (e.preventDefault(), settings())}>Default</a></div>
    </div>
  {/if}
</div>

<style>
  .perms { position: relative; }
  .perms .pill { gap: 5px; }
  .pill.auto { color: var(--accent); }
  .pill.unbound { color: var(--warn); }
  .changed { font-weight: 600; }
  .menu {
    position: absolute; bottom: calc(100% + 8px); left: 0; width: 340px; padding: 12px 10px 10px; gap: 7px; z-index: 40;
    background: var(--bg-2); border: 1px solid var(--line-2); border-radius: var(--radius-xl); box-shadow: var(--shadow);
  }
  .menu > .row, .menu > .small { padding: 0 4px; }
  .list { gap: 1px; }
  .opt { width: 100%; text-align: left; background: none; border: none; padding: 6px 8px; border-radius: var(--radius-lg); gap: 8px; }
  .opt:hover:not(:disabled) { background: var(--bg-4); border: none; }
  .opt.sel { background: var(--bg-3); }
  .txt { gap: 1px; flex: 1; min-width: 0; }
  .n { display: flex; align-items: center; gap: 6px; font-size: 13.5px; font-weight: 550; }
  .n.unbound { color: var(--warn); }
  .d { font-size: 12px; color: var(--text-3); white-space: normal; }
  .chk { color: var(--accent); display: inline-flex; }
  .warnline { color: var(--warn); }
  a { color: var(--accent); text-decoration: none; }
  a:hover { text-decoration: underline; }
</style>
