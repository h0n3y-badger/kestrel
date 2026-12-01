<script>
  import { onMount } from 'svelte';
  import { api } from '../lib/api.js';
  import { toast } from '../lib/state.svelte.js';
  import { when } from '../lib/format.js';
  import { renderMarkdown } from '../lib/markdown.js';
  import Modal from '../lib/Modal.svelte';

  let notes = $state([]);
  let filter = $state('');
  let edit = $state(null); // {id, title, body}
  let preview = $state(false);
  let confirmDel = $state(false);
  let savedJson = $state('');

  let shown = $derived(
    filter.trim()
      ? notes.filter((n) => (n.title + ' ' + n.body).toLowerCase().includes(filter.toLowerCase()))
      : notes,
  );
  let dirty = $derived(edit && JSON.stringify(edit) !== savedJson);

  async function load() {
    notes = await api.notes();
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
    <div class="scroll grow">
      {#each shown as n (n.id)}
        <button class="item" class:active={edit?.id === n.id} onclick={() => open(n)}>
          <div class="row"><span class="t grow">{n.title}</span>{#if n.author === 'model'}<span class="tag think" title="Written by a model, with your approval">model</span>{/if}</div>
          <span class="faint small">#{n.id} · {when(n.updated_at)}</span>
        </button>
      {:else}
        <p class="faint small">Notes are your long-term memory: tool-capable models can search them (you'll see each lookup in the chat) and, with your approval, add or edit them.</p>
      {/each}
    </div>
  </aside>
  {#if edit}
    <section class="editor col">
      <div class="row">
        <input class="title grow" placeholder="Title" bind:value={edit.title} />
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
  .item { display: block; width: 100%; text-align: left; background: none; border: none; padding: 7px 10px; border-radius: var(--radius-lg); }
  .item.active { background: var(--bg-3); }
  .t { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .editor { flex: 1; padding: 14px 20px; min-width: 0; }
  .title { font-size: 17px; font-weight: 600; }
  .body { flex: 1; width: 100%; resize: none; font-family: var(--mono); line-height: 1.5; }
  div.body { font-family: inherit; padding: 4px 2px; }
</style>
