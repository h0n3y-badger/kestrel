<script>
  // Workspace chip in the composer: shown in Code mode (and modes whose shell may
  // write) or whenever the chat has a workspace. Opens the workspace editor.
  import Icon from '../lib/Icon.svelte';
  import WorkspaceEditor from './WorkspaceEditor.svelte';

  let { chat, mode, onoverrides } = $props();
  let open = $state(false);
  let root = $state();

  let ws = $derived(chat.overrides?.workspace ?? '');
  let wants = $derived(!!mode && (mode.id === 'code' || mode.shell_writable));
  let label = $derived(ws ? ws.replace(/\/+$/, '').split('/').pop() || ws : 'No workspace');

  function outside(e) {
    // Clicks inside the popover (incl. its buttons re-rendering) keep it open.
    if (open && root && !e.composedPath().includes(root)) open = false;
  }
  function key(e) {
    if (open && e.key === 'Escape') open = false;
  }
</script>

<svelte:window onclick={outside} onkeydown={key} />

{#if wants || ws}
  <div class="wschip" bind:this={root}>
    <button class="pill" class:set={!!ws} class:missing={!ws} onclick={() => (open = !open)} aria-expanded={open} aria-label="Workspace" title={ws ? `Workspace: ${ws}` : 'Pick the folder this chat works in'}>
      <Icon name="folder" size={14} /><span class="nm">{label}</span>
    </button>
    {#if open}
      <div class="pop card col" role="dialog" aria-label="Workspace">
        <div class="row"><b class="grow">Workspace</b>{#if mode}<span class="faint small">{mode.name} mode</span>{/if}</div>
        <WorkspaceEditor {chat} {onoverrides} autofocus />
      </div>
    {/if}
  </div>
{/if}

<style>
  .wschip { position: relative; min-width: 0; }
  .pill { max-width: 220px; }
  .nm { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-family: var(--mono); font-size: 12px; }
  .pill.set { color: var(--text); border-color: var(--line-3); background: var(--bg-3); }
  .pill.missing { color: var(--warn); border-color: var(--warn-line); border-style: dashed; }
  .pop {
    position: absolute; bottom: calc(100% + 8px); left: 0; width: 380px; padding: 12px 14px; gap: 8px; z-index: 40;
    background: var(--bg-2); border: 1px solid var(--line-2); border-radius: var(--radius-xl); box-shadow: var(--shadow);
  }
</style>
