<script>
  // Settings → Backend → Basalt: Kestrel's own basalt server (the bundled
  // runtime, a config written from the .basalt packs found), or an external one.
  // `s` is the settings being edited (saved by Settings' Save button).
  import { onMount } from 'svelte';
  import { api } from '../lib/api.js';
  import { app, toast } from '../lib/state.svelte.js';
  import { gb } from '../lib/format.js';
  import Modal from '../lib/Modal.svelte';

  let { s } = $props();
  let st = $state(null);
  let showLog = $state(false);
  let log = $state([]);
  let timer;

  async function refresh() {
    st = await api.basaltStatus().catch((e) => (toast(String(e)), null));
  }

  onMount(() => {
    refresh();
    const t = setInterval(refresh, 4000);
    return () => (clearInterval(t), clearTimeout(timer));
  });

  async function stop() {
    await api.basaltStop().catch((e) => toast(String(e)));
    refresh();
  }

  function openLog() {
    showLog = true;
    const poll = async () => {
      if (!showLog) return;
      log = await api.serverLog('').catch(() => []);
      timer = setTimeout(poll, 1000);
    };
    poll();
  }
</script>

<div class="row seg sub">
  <button class:on={s.basalt_managed !== false} onclick={() => (s.basalt_managed = true)}>Kestrel runs basalt</button>
  <button class:on={s.basalt_managed === false} onclick={() => (s.basalt_managed = false)}>Connect to a running server</button>
</div>

{#if s.basalt_managed !== false}
  <div class="grid2 sub">
    <label>Basalt runtime folder <input class="mono" bind:value={s.basalt_dir} placeholder="~/.local/opt/basalt-kestrel (found automatically)" /></label>
    <label>When the thinking budget runs out
      <select bind:value={s.thinking_budget_action}><option value="answer">end thinking, let it answer</option><option value="stop">stop the reply</option></select>
    </label>
    <label>.basalt models also come from <input class="mono" bind:value={s.models_dir} placeholder={app.backend?.models_dir ?? ''} /></label>
  </div>
  {#if st}
    <div class="faint small col">
      {#if !st.install}
        <span class="tag bad">No basalt runtime found. Install it with <span class="mono">packaging/install-basalt.sh</span> from Kestrel's source (builds basalt for your GPU into ~/.local/opt/basalt-kestrel), or set its folder above.</span>
      {:else}
        <span>Runtime: <span class="mono">{st.install}</span></span>
        <span>
          Server: {st.running ? `running (pid ${st.pid}, ${st.url}) — no model is loaded until a chat or Load; stops with Kestrel` : 'stopped — starts when Kestrel needs it'}
          {#if st.running}<button class="sm" onclick={stop}>Stop</button>{/if}
          <button class="sm" onclick={openLog}>Log</button>
        </span>
      {/if}
      {#if st.error}<span class="tag bad">Last start failed: {st.error.split('\n')[0]}</span>{/if}
      <span>
        {st.packs.length ? `${st.packs.length} model${st.packs.length > 1 ? 's' : ''} found` : 'No .basalt models found'} in the models folder and the Hugging Face cache (<span class="mono">hf download &lt;repo&gt; &lt;file&gt;.basalt</span>):
      </span>
      {#each st.packs as p}
        <span class="mono">· {p.alias} — {gb(p.size)}{p.arch ? ` · ${p.arch}` : ''}{p.vision ? ' · images' : ''}</span>
      {/each}
      <span>Config Kestrel writes: <span class="mono">{st.config_path}</span> (context and KV per model on the Models page).</span>
    </div>
  {/if}
{:else}
  <div class="grid2 sub">
    <label>Basalt server <input class="mono" bind:value={s.basalt_url} placeholder="http://127.0.0.1:8080" /></label>
    <label>Basalt API key <input type="password" bind:value={s.basalt_api_key} placeholder="(none)" /></label>
    <label>When the thinking budget runs out
      <select bind:value={s.thinking_budget_action}><option value="answer">end thinking, let it answer</option><option value="stop">stop the reply</option></select>
    </label>
  </div>
  <div class="faint small">
    {#if app.backend?.basalt?.status === 'unreachable'}
      <span class="tag bad">Basalt not reachable: {app.backend.basalt.error}</span>
    {:else if app.backend?.basalt && app.backend.basalt.status !== 'stopped'}
      Basalt {app.backend.basalt.status}{app.backend.basalt.model ? ` — loaded: ${app.backend.basalt.model}` : ''}{app.backend.basalt.max_context ? ` (context ${app.backend.basalt.max_context})` : ''}.
    {:else}
      A basalt server you start yourself (<span class="mono">basalt serve --config …</span>). Give it <span class="mono">"fit-max-tokens": true</span> in its config: Kestrel's reply budget can be larger than the room a prompt leaves.
    {/if}
  </div>
{/if}

{#if showLog}
  <Modal title="basalt server log" onclose={() => ((showLog = false), clearTimeout(timer))}>
    <pre class="log mono small">{log.join('\n') || '(nothing yet)'}</pre>
    <p class="faint small">The engine's own log is in ~/.cache/basalt/&lt;model&gt;/engine.log.</p>
  </Modal>
{/if}

<style>
  .log {
    max-height: 60vh;
    overflow: auto;
    white-space: pre-wrap;
    word-break: break-all;
  }
</style>
