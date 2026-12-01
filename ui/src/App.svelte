<script>
  import { onMount } from 'svelte';
  import { listen } from './lib/api.js';
  import { app, refreshModels, refreshSettings, startPolling } from './lib/state.svelte.js';
  import { loadChats } from './lib/chats.svelte.js';
  import ApprovalDialog from './lib/ApprovalDialog.svelte';
  import WebBlockedDialog from './lib/WebBlockedDialog.svelte';
  import Sidebar from './views/Sidebar.svelte';
  import Chat from './views/Chat.svelte';
  import Models from './views/Models.svelte';
  import GetModels from './views/GetModels.svelte';
  import Notes from './views/Notes.svelte';
  import Audit from './views/Audit.svelte';
  import Settings from './views/Settings.svelte';

  let approvals = $state([]);

  onMount(() => {
    refreshSettings();
    refreshModels();
    loadChats();
    startPolling();
    const un = listen('approval', (e) => {
      approvals = [...approvals, e.payload];
    });
    return () => un.then((f) => f());
  });
</script>

<div class="shell">
  <Sidebar approvals={approvals.length} />
  <main>
    {#if app.view === 'chat'}<Chat />
    {:else if app.view === 'models'}<Models />
    {:else if app.view === 'get'}<GetModels />
    {:else if app.view === 'notes'}<Notes />
    {:else if app.view === 'audit'}<Audit />
    {:else if app.view === 'settings'}<Settings />
    {/if}
  </main>

  {#if app.toast}<div class="toast">{app.toast}</div>{/if}
  <ApprovalDialog bind:queue={approvals} />
  <WebBlockedDialog />
</div>

<style>
  .shell { height: 100%; display: flex; }
  main { flex: 1; min-width: 0; height: 100%; background: var(--bg); }
  .toast {
    position: fixed; bottom: 22px; left: 50%; transform: translateX(-50%); z-index: 60; max-width: min(640px, 90vw);
    padding: 9px 16px; background: var(--bg-3); border: 1px solid var(--line-2); border-radius: var(--radius-lg);
    box-shadow: var(--shadow); font-size: 13px;
  }
</style>
