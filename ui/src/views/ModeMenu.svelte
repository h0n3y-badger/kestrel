<script>
  // "Mode" button in the composer: which harness mode this chat runs in (prompt
  // section, tool defaults, budgets). Unset = the app's default mode; stored in
  // overrides.mode. Works on a draft too (the overrides go with the first message).
  import { app } from '../lib/state.svelte.js';
  import { modeIdOf, effectiveMode } from '../lib/harness.js';
  import Icon from '../lib/Icon.svelte';

  let { chat, onoverrides } = $props();
  let open = $state(false);
  let root = $state();

  let enabled = $derived(!!app.settings?.harness?.enabled);
  let defaultId = $derived(app.settings?.harness?.default_mode || 'chat');
  let mode = $derived(effectiveMode(chat, app.settings, app.modes));
  let asked = $derived(modeIdOf(chat, app.settings));
  let changed = $derived(chat.overrides?.mode != null);

  function pick(id) {
    open = false;
    const o = { ...(chat.overrides ?? {}) };
    if (id === defaultId) delete o.mode;
    else o.mode = id;
    if ((o.mode ?? null) !== (chat.overrides?.mode ?? null)) onoverrides(o);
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

{#if app.modes.length}
  <div class="modes" bind:this={root}>
    <button class="pill" class:changed class:off={!enabled} onclick={() => (open = !open)} aria-expanded={open} aria-label="Mode" title={enabled ? `Mode: ${mode?.name ?? asked}${mode?.description ? ` · ${mode.description}` : ''}` : 'The harness is off (Settings → Harness)'}>
      <Icon name="layers" size={14} />{enabled ? (mode?.name ?? asked) : 'Harness off'}<Icon name="chevronDown" size={13} />
    </button>
    {#if open}
      <div class="menu card col" role="menu">
        <div class="row"><b class="grow">Mode for this chat</b>{#if changed}<button class="ghost small" onclick={() => pick(defaultId)} title="Use the app's default mode">↺ default</button>{/if}</div>
        {#if !enabled}
          <div class="small warnline">The harness is off: chats get only your system prompt and the app's tool settings. <a href="#harness" onclick={(e) => (e.preventDefault(), settings())}>Turn it on</a></div>
        {/if}
        {#if enabled && changed && asked !== mode?.id}
          <div class="small warnline">“{asked}” no longer exists; this chat runs in {mode?.name ?? 'Chat'}.</div>
        {/if}
        <div class="list col" class:dim={!enabled}>
          {#each app.modes as m (m.id)}
            <button class="opt row" class:sel={enabled && m.id === mode?.id} role="menuitemradio" aria-checked={enabled && m.id === mode?.id} data-mode={m.id} onclick={() => pick(m.id)}>
              <span class="col txt">
                <span class="n">{m.name || m.id}{#if m.id === defaultId}<span class="tag">default</span>{/if}{#if m.edited}<span class="tag accent" title="Changed in Settings → Harness">edited</span>{:else if !m.builtin}<span class="tag">custom</span>{/if}</span>
                {#if m.description}<span class="d">{m.description}</span>{/if}
              </span>
              {#if enabled && m.id === mode?.id}<span class="chk"><Icon name="check" size={15} /></span>{/if}
            </button>
          {/each}
        </div>
        <div class="faint small">From the next message. <a href="#harness" onclick={(e) => (e.preventDefault(), settings())}>Edit modes</a></div>
      </div>
    {/if}
  </div>
{/if}

<style>
  .modes { position: relative; }
  .modes .pill { gap: 5px; }
  .changed { color: var(--accent); }
  .off { color: var(--text-3); }
  .menu {
    position: absolute; bottom: calc(100% + 8px); left: 0; width: 340px; padding: 12px 10px 10px; gap: 7px; z-index: 40;
    background: var(--bg-2); border: 1px solid var(--line-2); border-radius: var(--radius-xl); box-shadow: var(--shadow);
  }
  .menu > .row, .menu > .small { padding: 0 4px; }
  .list { gap: 1px; max-height: 340px; overflow: auto; }
  .list.dim { opacity: .55; }
  .opt { width: 100%; text-align: left; background: none; border: none; padding: 6px 8px; border-radius: var(--radius-lg); gap: 8px; }
  .opt:hover:not(:disabled) { background: var(--bg-4); border: none; }
  .opt.sel { background: var(--bg-3); }
  .txt { gap: 0; flex: 1; min-width: 0; }
  .n { display: flex; align-items: center; gap: 6px; font-size: 13.5px; font-weight: 550; }
  .d { font-size: 12px; color: var(--text-3); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .chk { color: var(--accent); display: inline-flex; }
  .warnline { color: var(--warn); }
  a { color: var(--accent); text-decoration: none; }
  a:hover { text-decoration: underline; }
</style>
