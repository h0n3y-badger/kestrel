<script>
  import { onMount } from 'svelte';
  import { api } from '../lib/api.js';
  import { app, toast } from '../lib/state.svelte.js';
  import { when } from '../lib/format.js';
  import { renderMarkdown } from '../lib/markdown.js';
  import Icon from '../lib/Icon.svelte';
  import Modal from '../lib/Modal.svelte';

  let notes = $state([]);
  let filter = $state('');
  let edit = $state(null); // {id, title, body}
  let preview = $state(false);
  let confirmDel = $state(false);
  let savedJson = $state('');

  // Pinned first (the core sorts that way too), then most recently changed.
  let sorted = $derived([...notes].sort((a, b) => (b.pinned ? 1 : 0) - (a.pinned ? 1 : 0)));
  let shown = $derived(
    filter.trim()
      ? sorted.filter((n) => (n.title + ' ' + n.body).toLowerCase().includes(filter.toLowerCase()))
      : sorted,
  );
  let dirty = $derived(edit && JSON.stringify(edit) !== savedJson);
  let pinnedCount = $derived(notes.filter((n) => n.pinned).length);
  let pinnedChars = $derived(notes.filter((n) => n.pinned).reduce((t, n) => t + n.title.length + n.body.length, 0));
  let h = $derived(app.settings?.harness);
  let editPinned = $derived(edit?.id != null && !!notes.find((n) => n.id === edit.id)?.pinned);

  async function load() {
    notes = await api.notes();
  }

  async function togglePin(id, pinned) {
    try {
      await api.pinNote(id, pinned);
      await load();
    } catch (e) {
      toast(String(e));
    }
  }

  function open(n) {
    edit = { id: n.id, title: n.title, body: n.body };
    savedJson = JSON.stringify(edit);
    preview = false;
  }

  function newNote() {
    edit = { id: null, title: '', body: '' };
    savedJson = '';
    preview = false;
  }

  async function save() {
    if (!edit.title.trim()) return toast('A note needs a title.');
    edit.id = await api.saveNote(edit.id, edit.title.trim(), edit.body);
    savedJson = JSON.stringify(edit);
    await load();
  }

  async function remove() {
    await api.deleteNote(edit.id);
    confirmDel = false;
    edit = null;
    load();
  }

  onMount(load);
</script>

<div class="notes">
  <aside class="list col">
    <button class="primary" onclick={newNote}>New note</button>
    <input placeholder="Filter notes" bind:value={filter} />
    <p class="pinhint faint small" title={h && !h.pinned_notes ? 'Turned off in Settings → Harness' : `Up to ${(h?.pinned_max_chars ?? 6000).toLocaleString()} characters in all`}>
      <Icon name="pin" size={12} />
      {#if h && !h.pinned_notes}Pinned notes would go into every chat's system prompt, but that's off in Settings → Harness.
      {:else}Pinned notes go into every chat's system prompt{pinnedCount ? ` (${pinnedCount} pinned, ${pinnedChars.toLocaleString()} chars)` : ''}.{/if}
    </p>
    <div class="scroll grow">
      {#each shown as n (n.id)}
        <div class="itemwrap" class:pinned={n.pinned}>
          <button class="item" class:active={edit?.id === n.id} onclick={() => open(n)}>
            <div class="row"><span class="t grow">{n.title}</span>{#if n.author === 'model'}<span class="tag think" title="Written by a model, with your approval">model</span>{/if}</div>
            <span class="faint small">#{n.id} · {when(n.updated_at)}</span>
          </button>
          <button class="icon sm pin" class:on={n.pinned} onclick={() => togglePin(n.id, !n.pinned)} aria-label={n.pinned ? `Unpin ${n.title}` : `Pin ${n.title}`} aria-pressed={!!n.pinned} title={n.pinned ? 'Pinned: in every chat\'s system prompt. Click to unpin.' : 'Pin: put this note in every chat\'s system prompt'}><Icon name="pin" size={14} /></button>
        </div>
      {:else}
        <p class="faint small">Notes are your long-term memory: tool-capable models can search them (you'll see each lookup in the chat) and, with your approval, add or edit them.</p>
      {/each}
    </div>
  </aside>
  {#if edit}
    <section class="editor col">
      <div class="row">
        <input class="title grow" placeholder="Title" bind:value={edit.title} />
        {#if edit.id != null}<button class="ghost pinbtn" class:on={editPinned} onclick={() => togglePin(edit.id, !editPinned)} aria-pressed={editPinned} title={editPinned ? 'In every chat\'s system prompt' : 'Put this note in every chat\'s system prompt'}><Icon name="pin" size={14} />{editPinned ? 'Pinned' : 'Pin'}</button>{/if}
        <button class="ghost" onclick={() => (preview = !preview)}>{preview ? 'Edit' : 'Preview'}</button>
        {#if edit.id != null}<button class="ghost" onclick={() => (confirmDel = true)}>🗑</button>{/if}
        <button class="primary" onclick={save} disabled={!dirty}>Save</button>
      </div>
      {#if preview}
        <div class="md body scroll">{@html renderMarkdown(edit.body)}</div>
      {:else}
        <textarea class="body grow" placeholder="Markdown…" bind:value={edit.body}></textarea>
      {/if}
    </section>
  {/if}
</div>

{#if confirmDel}
  <Modal title="Delete note?" onclose={() => (confirmDel = false)}>
    <p>“{edit.title}” will be deleted.</p>
    {#snippet actions()}
      <button onclick={() => (confirmDel = false)}>Cancel</button>
      <button class="danger" onclick={remove}>Delete</button>
    {/snippet}
  </Modal>
{/if}

<style>
  .notes { display: flex; height: 100%; }
  .list { width: 280px; flex: none; border-right: 1px solid var(--line); padding: 12px 10px; background: var(--bg); }
  .item { display: block; width: 100%; text-align: left; background: none; border: none; padding: 7px 34px 7px 10px; border-radius: var(--radius-lg); }
  .item.active { background: var(--bg-3); }
  .itemwrap { position: relative; }
  .pin { position: absolute; top: 7px; right: 4px; opacity: 0; transition: opacity .12s; }
  .itemwrap:hover .pin, .pin:focus-visible, .pin.on { opacity: 1; }
  .pin.on { color: var(--accent); }
  .pinhint { display: flex; gap: 6px; align-items: baseline; margin: 0 4px; line-height: 1.4; }
  .pinhint :global(.ic) { flex: none; transform: translateY(2px); }
  .pinbtn { display: inline-flex; align-items: center; gap: 6px; }
  .pinbtn.on { color: var(--accent); }
  .t { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .editor { flex: 1; padding: 14px 20px; min-width: 0; }
  .title { font-size: 17px; font-weight: 600; }
  .body { flex: 1; width: 100%; resize: none; font-family: var(--mono); line-height: 1.5; }
  div.body { font-family: inherit; padding: 4px 2px; }
</style>
