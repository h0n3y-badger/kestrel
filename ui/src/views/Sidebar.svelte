<script>
  // Left sidebar in the Open WebUI layout: new chat, search, workspace pages, chats
  // grouped by date, and at the bottom the live VRAM/RAM meters and Settings.
  // Collapses to an icon rail.
  import { api } from '../lib/api.js';
  import { app, toast, savePref } from '../lib/state.svelte.js';
  import { chatStore, loadChats, openChat, newChat, askDelete, confirmDeleteChats, groupByDate } from '../lib/chats.svelte.js';
  import Icon from '../lib/Icon.svelte';
  import Modal from '../lib/Modal.svelte';
  import ResourceStrip from '../lib/ResourceStrip.svelte';

  let { approvals = 0 } = $props();

  let query = $state('');
  let selecting = $state(false);
  let picked = $state([]);
  let renaming = $state(null); // {id, title}

  const pages = [
    ['models', 'Models', 'cube'],
    ['get', 'Get models', 'download'],
    ['notes', 'Notes', 'notebook'],
    ['audit', 'Audit log', 'shield'],
  ];

  let shown = $derived.by(() => {
    const q = query.trim().toLowerCase();
    return q ? chatStore.list.filter((c) => c.title.toLowerCase().includes(q) || c.model.toLowerCase().includes(q)) : chatStore.list;
  });
  let groups = $derived(groupByDate(shown));
  let activeId = $derived(app.view === 'chat' ? chatStore.openId : null);

  function toggle() {
    app.sidebar = !app.sidebar;
    savePref('kestrel.sidebar', app.sidebar ? '1' : '0');
  }

  function togglePick(id) {
    picked = picked.includes(id) ? picked.filter((x) => x !== id) : [...picked, id];
  }

  async function doDelete() {
    const gone = await confirmDeleteChats();
    // Only a bulk delete ends select mode (a single delete may finish after Select was pressed).
    if (!gone.some((id) => picked.includes(id))) return;
    picked = picked.filter((id) => !gone.includes(id));
    if (!picked.length) selecting = false;
  }

  async function saveRename() {
    const r = renaming;
    renaming = null;
    const c = chatStore.list.find((x) => x.id === r.id);
    const t = r.title.trim();
    if (!c || !t || t === c.title) return;
    try {
      await api.updateChat({ ...$state.snapshot(c), title: t });
      c.title = t;
      app.chatTitleChanged = { id: c.id, title: t };
    } catch (e) {
      toast(String(e));
    }
  }

  function renameKey(e) {
    if (e.key === 'Enter') e.currentTarget.blur();
    if (e.key === 'Escape') renaming = null;
  }

  function focus(el) {
    el.focus();
    el.select();
  }
</script>

{#if app.sidebar}
  <aside class="sidebar">
    <div class="top row">
      <button class="brand" onclick={newChat} title="New chat">
        <svg width="22" height="22" viewBox="0 0 24 24" aria-hidden="true"><path d="M3 9 L12 4 L21 9 L12 13 Z" fill="var(--accent)" /><path d="M12 13 L12 20 L8 16 Z" fill="var(--accent-2)" opacity=".7" /></svg>
        <span>Kestrel</span>
      </button>
      <div class="grow"></div>
      <button class="icon" onclick={toggle} aria-label="Close sidebar" title="Close sidebar"><Icon name="sidebar" /></button>
    </div>

    <button class="navitem newchat" onclick={newChat}>
      <Icon name="compose" size={17} /><span class="grow">New chat</span>
      {#if approvals}<span class="dot" title="A tool call is waiting for your approval"></span>{/if}
    </button>
    <label class="search row">
      <Icon name="search" size={15} />
      <input placeholder="Search chats" bind:value={query} aria-label="Search chats" />
      {#if query}<button class="icon sm" onclick={() => (query = '')} aria-label="Clear search"><Icon name="x" size={14} /></button>{/if}
    </label>

    <nav class="pages">
      {#each pages as [id, label, icon]}
        <button class="navitem" class:active={app.view === id} onclick={() => (app.view = id)}><Icon name={icon} size={17} /><span>{label}</span></button>
      {/each}
    </nav>

    <div class="chathead row">
      {#if selecting}
        <div class="row selbar grow">
          <button class="small" onclick={() => (picked = picked.length === chatStore.list.length ? [] : chatStore.list.map((c) => c.id))}>{picked.length === chatStore.list.length ? 'None' : 'All'}</button>
          <button class="danger small grow" onclick={() => askDelete(picked)} disabled={!picked.length}>Delete {picked.length || ''}</button>
          <button class="ghost small" onclick={() => ((selecting = false), (picked = []))}>Done</button>
        </div>
      {:else}
        <span class="section-title grow">Chats</span>
        <button class="ghost small" onclick={() => (selecting = true)} disabled={!chatStore.list.length} title="Select chats to delete">Select</button>
      {/if}
    </div>

    <div class="chats scroll">
      {#each groups as g (g.label)}
        <div class="glabel">{g.label}</div>
        {#each g.chats as c (c.id)}
          <div class="itemwrap">
            {#if selecting}
              <label class="item pick" class:active={picked.includes(c.id)}>
                <input type="checkbox" checked={picked.includes(c.id)} onchange={() => togglePick(c.id)} />
                <span class="t">{c.title}</span>
              </label>
            {:else if renaming?.id === c.id}
              <input class="renamer" bind:value={renaming.title} onblur={saveRename} onkeydown={renameKey} use:focus aria-label="Chat title" />
            {:else}
              <button class="item" class:active={activeId === c.id} onclick={() => openChat(c.id)} ondblclick={() => (renaming = { id: c.id, title: c.title })} title="{c.title}  ·  {c.model}">
                <span class="t">{c.title}</span>
              </button>
              <div class="acts row">
                <button class="icon sm ren" onclick={() => (renaming = { id: c.id, title: c.title })} title="Rename" aria-label="Rename chat {c.title}"><Icon name="pencil" size={13} /></button>
                <button class="icon sm del" onclick={() => askDelete([c.id])} title="Delete chat" aria-label="Delete chat {c.title}"><Icon name="trash" size={14} /></button>
              </div>
            {/if}
          </div>
        {/each}
      {:else}
        <p class="faint small none">{query ? 'No chats match.' : 'No chats yet.'}</p>
      {/each}
    </div>

    <div class="bottom col">
      <ResourceStrip />
      <button class="navitem" class:active={app.view === 'settings'} onclick={() => (app.view = 'settings')}><Icon name="settings" size={17} /><span>Settings</span></button>
    </div>
  </aside>
{:else}
  <aside class="rail">
    <button class="icon" onclick={toggle} aria-label="Open sidebar" title="Open sidebar"><Icon name="sidebar" /></button>
    <button class="icon" class:on={app.view === 'chat' && chatStore.openId == null} onclick={newChat} aria-label="New chat" title="New chat"><Icon name="compose" /></button>
    <div class="sep"></div>
    {#each pages as [id, label, icon]}
      <button class="icon" class:on={app.view === id} onclick={() => (app.view = id)} aria-label={label} title={label}><Icon name={icon} /></button>
    {/each}
    <div class="grow"></div>
    <button class="icon" class:on={app.view === 'settings'} onclick={() => (app.view = 'settings')} aria-label="Settings" title="Settings"><Icon name="settings" /></button>
  </aside>
{/if}

{#if chatStore.confirmDelete}
  {@const n = chatStore.confirmDelete.ids.length}
  <Modal title={n > 1 ? `Delete ${n} chats?` : 'Delete this chat?'} onclose={() => (chatStore.confirmDelete = null)}>
    {#if n === 1}
      <p>“{chatStore.confirmDelete.titles[0]}” and its messages will be removed.</p>
    {:else}
      <ul class="dellist">{#each chatStore.confirmDelete.titles.slice(0, 8) as t}<li>{t}</li>{/each}{#if n > 8}<li class="faint">…and {n - 8} more</li>{/if}</ul>
    {/if}
    <p class="faint small">This can't be undone. Replies in progress are stopped. The audit log keeps its tool-call entries.</p>
    {#snippet actions()}
      <button onclick={() => (chatStore.confirmDelete = null)}>Cancel</button>
      <button class="danger" onclick={doDelete}>Delete {n > 1 ? `${n} chats` : 'chat'}</button>
    {/snippet}
  </Modal>
{/if}

<style>
  .sidebar {
    width: 260px; flex: none; height: 100%; display: flex; flex-direction: column; gap: 2px;
    background: var(--bg-deep); border-right: 1px solid var(--line); padding: 8px 8px 10px;
  }
  .top { padding: 2px 2px 8px 4px; gap: 4px; }
  .brand {
    display: flex; align-items: center; gap: 9px; background: none; border: none; padding: 4px 6px;
    font-weight: 650; font-size: 15px; letter-spacing: -0.01em; border-radius: var(--radius-lg);
  }
  .brand:hover:not(:disabled) { background: var(--bg-3); }

  .navitem {
    display: flex; align-items: center; gap: 10px; width: 100%; text-align: left;
    background: none; border: none; color: var(--text-2); padding: 7px 10px; border-radius: var(--radius-lg);
  }
  .navitem:hover:not(:disabled) { background: var(--bg-3); color: var(--text); }
  .navitem.active { background: var(--bg-3); color: var(--text); }
  .newchat { color: var(--text); font-weight: 500; }
  .dot { width: 8px; height: 8px; border-radius: 50%; background: var(--accent); box-shadow: 0 0 0 3px var(--accent-bg); }

  .search { gap: 8px; margin: 2px 0 6px; padding: 0 6px 0 10px; border-radius: var(--radius-lg); background: var(--bg-2); border: 1px solid var(--line); color: var(--text-3); cursor: text; }
  .search:focus-within { border-color: var(--line-3); }
  .search input { flex: 1; min-width: 0; background: none; border: none; padding: 7px 0; font-size: 13px; }

  .pages { display: flex; flex-direction: column; gap: 1px; padding-bottom: 8px; border-bottom: 1px solid var(--line); }

  .chathead { padding: 10px 6px 2px 10px; min-height: 36px; }
  .selbar { gap: 4px; }
  .chats { flex: 1; min-height: 0; margin: 0 -4px; padding: 0 4px; }
  .glabel { font-size: 11.5px; font-weight: 500; color: var(--text-3); padding: 12px 10px 4px; }
  .none { padding: 6px 10px; }
  .itemwrap { position: relative; }
  .item {
    display: flex; align-items: center; gap: 8px; width: 100%; text-align: left; background: none; border: none;
    padding: 6px 10px; border-radius: var(--radius-lg); color: var(--text-2); font-size: 13.5px;
  }
  .item:hover:not(:disabled) { background: var(--bg-3); color: var(--text); }
  .item.active { background: var(--bg-4); color: var(--text); }
  .item .t { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .item.pick { cursor: pointer; }
  .acts { position: absolute; top: 3px; right: 4px; gap: 0; opacity: 0; background: inherit; }
  .itemwrap:hover .acts, .acts:focus-within { opacity: 1; }
  .itemwrap:hover .item { padding-right: 60px; background: var(--bg-3); color: var(--text); }
  .itemwrap:hover .item.active { background: var(--bg-4); }
  .renamer { width: 100%; padding: 5px 9px; font-size: 13.5px; border-radius: var(--radius-lg); }

  .bottom { gap: 6px; padding-top: 8px; border-top: 1px solid var(--line); }

  .rail {
    width: 52px; flex: none; height: 100%; display: flex; flex-direction: column; align-items: center; gap: 4px;
    background: var(--bg-deep); border-right: 1px solid var(--line); padding: 10px 0;
  }
  .rail .sep { width: 24px; border-top: 1px solid var(--line); margin: 4px 0; }
  .dellist { margin: 0 0 8px; padding-left: 20px; }
</style>
