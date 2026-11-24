<script>
  import { onMount } from 'svelte';
  import { listen } from './lib/api.js';
  import { app, refreshModels, refreshSettings, startPolling } from './lib/state.svelte.js';
  import ResourceStrip from './lib/ResourceStrip.svelte';
  import ApprovalDialog from './lib/ApprovalDialog.svelte';
  import WebBlockedDialog from './lib/WebBlockedDialog.svelte';
  import Chat from './views/Chat.svelte';
  import Models from './views/Models.svelte';
  import GetModels from './views/GetModels.svelte';
  import Notes from './views/Notes.svelte';
  import Audit from './views/Audit.svelte';
  import Settings from './views/Settings.svelte';

  let approvals = $state([]);

  const views = [
    ['chat', 'Chat'],
    ['models', 'Models'],
    ['get', 'Get models'],
    ['notes', 'Notes'],
    ['audit', 'Audit log'],
    ['settings', 'Settings'],
  ];

  onMount(() => {
    refreshSettings();
    refreshModels();
    startPolling();
    const un = listen('approval', (e) => {
      approvals = [...approvals, e.payload];
    });
    return () => un.then((f) => f());
  });
</script>

<div class="shell">
  <header class="top row">
    <div class="brand row">
      <svg width="20" height="20" viewBox="0 0 24 24" aria-hidden="true"><path d="M3 9 L12 4 L21 9 L12 13 Z" fill="var(--accent)" /><path d="M12 13 L12 20 L8 16 Z" fill="var(--accent-2)" /></svg>
      <span>Kestrel</span>
    </div>
    <nav class="row">
      {#each views as [id, label]}
        <button class="tab" class:active={app.view === id} onclick={() => (app.view = id)}>
          {label}
          {#if id === 'chat' && approvals.length}<span class="dot"></span>{/if}
        </button>
      {/each}
    </nav>
    <div class="grow"></div>
    <ResourceStrip />
  </header>

  <main>
    {#if app.view === 'chat'}<Chat />
    {:else if app.view === 'models'}<Models />
    {:else if app.view === 'get'}<GetModels />
    {:else if app.view === 'notes'}<Notes />
    {:else if app.view === 'audit'}<Audit />
    {:else if app.view === 'settings'}<Settings />
    {/if}
  </main>

  {#if app.toast}<div class="toast card">{app.toast}</div>{/if}
  <ApprovalDialog bind:queue={approvals} />
  <WebBlockedDialog />
</div>

<style>
  .shell { height: 100%; display: flex; flex-direction: column; }
  .top { height: 46px; padding: 0 14px; border-bottom: 1px solid var(--line); background: var(--bg-2); gap: 18px; flex: none; }
  .brand { font-weight: 700; letter-spacing: .02em; gap: 7px; }
  nav { gap: 2px; }
  .tab { background: transparent; border: none; color: var(--text-2); padding: 6px 12px; border-radius: 6px; position: relative; }
  .tab:hover { color: var(--text); background: var(--bg-3); }
  .tab.active { color: var(--text); background: var(--bg-4); }
  .dot { position: absolute; top: 5px; right: 4px; width: 7px; height: 7px; border-radius: 50%; background: var(--accent); }
  main { flex: 1; min-height: 0; }
  .toast { position: fixed; bottom: 18px; left: 50%; transform: translateX(-50%); padding: 9px 16px; z-index: 60; }
</style>
