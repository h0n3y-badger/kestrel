<script>
  import { onMount, tick } from 'svelte';
  import { api, listen } from '../lib/api.js';
  import { app, refreshModels, toast, isLlama } from '../lib/state.svelte.js';
  import { itemsFromMessages, applyEvent } from '../lib/transcript.js';
  import { renderMarkdown } from '../lib/markdown.js';
  import { when, gb } from '../lib/format.js';
  import ThinkingPanel from '../lib/ThinkingPanel.svelte';
  import ToolCard from '../lib/ToolCard.svelte';
  import Modal from '../lib/Modal.svelte';
  import DialBar from './DialBar.svelte';
  import ModelSettingsDialog from './ModelSettingsDialog.svelte';

  let chats = $state([]);
  let current = $state(null); // ChatView from the backend
  let modelInfo = $state(null);
  let presets = $state([]);
  let live = $state([]); // items of the reply being generated
  let running = $state(false);
  let input = $state('');
  let editing = $state(null); // {id, text}
  let showSystem = $state(false);
  let systemDraft = $state('');
  let confirmDelete = $state(null); // {ids, titles}
  let selecting = $state(false); // chat list select mode
  let picked = $state([]); // chat ids ticked in select mode
  let showModelSettings = $state(false);
  let modelBusy = $state('');
  let modelLoaded = $derived(current ? app.running.find((r) => r.name === current.chat.model) : null);
  let vram = $state(null);
  let loadingModel = $state('');
  let status = $state(''); // transient "Loading model…" from the backend
  let thinkingNow = $derived(running && live.some((i) => i.kind === 'thinking' && !i.done));
  let scroller = $state();
  let stickToBottom = true;

  let stored = $derived(current ? itemsFromMessages(current.messages) : []);
  let lastUser = $derived(stored.findLast((i) => i.kind === 'user'));
  let hideThinking = $derived(app.settings?.hide_thinking ?? false);
  let chatModels = $derived(app.models.filter((m) => !m.name.includes('embed')));

  async function loadChats() {
    chats = await api.chats();
  }

  async function open(id) {
    pending = [];
    clearTimeout(flushTimer);
    flushTimer = null;
    current = await api.chat(id);
    running = current.running;
    live = [];
    modelInfo = await api.modelInfo(current.chat.model).catch(() => null);
    checkVram();
    preload(current.chat.model);
    await tick();
    scrollDown(true);
  }

  async function preload(model) {
    if (app.running.some((r) => r.name === model)) return;
    loadingModel = model;
    try {
      await api.preloadModel(model);
    } catch (e) {
      toast(`Couldn't load ${model}: ${e}`);
    } finally {
      loadingModel = '';
    }
  }

  async function checkVram() {
    vram = null;
    if (!current) return;
    const ms = app.models.find((m) => m.name === current.chat.model)?.settings ?? {};
    vram = await api.memoryPlan(current.chat.model, ms).catch(() => null);
  }

  async function answerNow() {
    await api.answerNow(current.chat.id).catch((e) => toast(String(e)));
  }

  async function newChat() {
    const model = current?.chat.model ?? chatModels[0]?.name;
    if (!model) return toast('Install a model first (Get models).');
    const c = await api.createChat(model);
    await loadChats();
    await open(c.id);
  }

  async function setModel(model) {
    current.chat.model = model;
    await api.updateChat(current.chat);
    await open(current.chat.id);
  }

  async function setPreset(id) {
    current.chat.preset_id = id === '' ? null : Number(id);
    await api.updateChat(current.chat);
    current = await api.chat(current.chat.id);
  }

  async function setOverrides(o) {
    current.chat.overrides = o;
    await api.updateChat(current.chat);
  }

  async function saveSystem(text) {
    current.chat.system_prompt = text;
    await api.updateChat(current.chat);
    showSystem = false;
  }

  async function rename(title) {
    if (!title.trim() || title === current.chat.title) return;
    current.chat.title = title.trim();
    await api.updateChat(current.chat);
    loadChats();
  }

  async function send() {
    const text = input.trim();
    if (!text || running || !current) return;
    input = '';
    current.messages = [...current.messages, { id: -1, role: 'user', content: text, meta: {} }];
    live = [];
    running = true;
    stickToBottom = true;
    try {
      await api.send(current.chat.id, text);
    } catch (e) {
      running = false;
      toast(String(e));
    }
  }

  async function stop() {
    if (current) await api.stop(current.chat.id);
  }

  async function regenerate() {
    const firstReply = current.messages.find((m) => m.id > lastUser.id);
    if (!firstReply) return;
    live = [];
    running = true;
    current.messages = current.messages.filter((m) => m.id < firstReply.id);
    await api.rewindAndSend(current.chat.id, firstReply.id, null).catch((e) => ((running = false), toast(String(e))));
  }

  async function saveEdit() {
    const { id, text } = editing;
    editing = null;
    live = [];
    running = true;
    current.messages = current.messages.filter((m) => m.id < id);
    current.messages = [...current.messages, { id: -1, role: 'user', content: text, meta: {} }];
    await api.rewindAndSend(current.chat.id, id, text).catch((e) => ((running = false), toast(String(e))));
  }

  function askDelete(ids) {
    if (!ids.length) return;
    confirmDelete = { ids, titles: ids.map((id) => chats.find((c) => c.id === id)?.title ?? 'chat') };
  }

  async function removeChats() {
    const { ids } = confirmDelete;
    confirmDelete = null;
    try {
      await api.deleteChats(ids);
    } catch (e) {
      toast(String(e));
    }
    picked = picked.filter((id) => !ids.includes(id));
    if (!picked.length) selecting = false;
    const wasOpen = current && ids.includes(current.chat.id);
    await loadChats();
    if (wasOpen) {
      current = null;
      if (chats.length) open(chats[0].id);
    }
    toast(ids.length > 1 ? `Deleted ${ids.length} chats.` : 'Chat deleted.');
  }

  function togglePick(id) {
    picked = picked.includes(id) ? picked.filter((x) => x !== id) : [...picked, id];
  }

  async function unloadModel() {
    modelBusy = 'unload';
    try {
      await api.unloadModel(current.chat.model);
      toast(`Unloaded ${current.chat.model}. It loads again when you send a message.`);
    } catch (e) {
      toast(String(e));
    } finally {
      modelBusy = '';
    }
  }

  async function loadModel() {
    modelBusy = 'load';
    loadingModel = current.chat.model;
    try {
      await api.loadModel(current.chat.model);
      await refreshModels();
      checkVram();
    } catch (e) {
      toast(`Couldn't load ${current.chat.model}: ${String(e).split('\n')[0]}`);
    } finally {
      modelBusy = '';
      loadingModel = '';
    }
  }

  function scrollDown(force = false) {
    if (scroller && (force || stickToBottom)) scroller.scrollTop = scroller.scrollHeight;
  }
  function onScroll() {
    stickToBottom = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 80;
  }

  function keydown(e) {
    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault();
      send();
    }
    if (e.key === 'Escape' && running) stop();
  }

  function statsLine(s) {
    if (!s) return '';
    const parts = [];
    if (s.eval_tokens_per_s) parts.push(`${s.eval_tokens_per_s.toFixed(0)} tok/s`);
    if (s.ttft_ms) parts.push(`first token ${s.ttft_ms} ms`);
    if (s.thinking_tokens) parts.push(`${s.thinking_tokens} thinking tokens`);
    if (s.tool_calls) parts.push(`${s.tool_calls} tool call${s.tool_calls > 1 ? 's' : ''}`);
    if (s.prompt_tokens) parts.push(`prompt ${s.prompt_tokens} (${s.cached_prompt_tokens} cached)`);
    if (s.draft_tokens) parts.push(`speculative ${Math.round((100 * s.draft_accepted) / s.draft_tokens)}% accepted`);
    return parts.join(' · ');
  }

  let pending = [];
  let flushTimer = null;
  async function flushTurn() {
    clearTimeout(flushTimer);
    flushTimer = null;
    if (!pending.length) return;
    const evs = pending;
    pending = [];
    let l = live;
    for (const ev of evs) l = applyEvent(l, ev);
    live = l;
    await tick();
    scrollDown();
  }

  onMount(() => {
    loadChats().then(() => chats.length && open(chats[0].id));
    api.presets().then((p) => (presets = p));
    const subs = [
      listen('turn', async (e) => {
        if (!current || e.payload.chat_id !== current.chat.id) return;
        const ev = e.payload.event;
        if (ev.type === 'status') {
          status = ev.message;
          return;
        }
        status = '';
        // Fast models send hundreds of events a second: apply them in batches, one
        // render and one scroll (layout) per batch instead of per token.
        pending.push(ev);
        flushTimer ??= setTimeout(flushTurn, 30);
      }),
      listen('turn_finished', async (e) => {
        if (!current || e.payload.chat_id !== current.chat.id) return;
        flushTurn();
        const keep = live.filter((i) => i.kind === 'error');
        current = await api.chat(current.chat.id);
        running = false;
        status = '';
        live = keep;
        loadChats();
        refreshModels();
      }),
    ];
    return () => subs.forEach((s) => s.then((f) => f()));
  });
</script>

<div class="chat">
  <aside class="list col">
    {#if selecting}
      <div class="row selbar">
        <button class="small" onclick={() => (picked = picked.length === chats.length ? [] : chats.map((c) => c.id))}>{picked.length === chats.length ? 'None' : 'All'}</button>
        <button class="danger small grow" onclick={() => askDelete(picked)} disabled={!picked.length}>Delete {picked.length || ''}</button>
        <button class="ghost small" onclick={() => ((selecting = false), (picked = []))}>Done</button>
      </div>
    {:else}
      <div class="row">
        <button class="primary grow" onclick={newChat}>New chat</button>
        <button class="ghost small" onclick={() => (selecting = true)} disabled={!chats.length} title="Select chats to delete">Select</button>
      </div>
    {/if}
    <div class="scroll grow">
      {#each chats as c (c.id)}
        <div class="itemwrap">
          {#if selecting}
            <label class="item pick" class:active={picked.includes(c.id)}>
              <span class="row"><input type="checkbox" checked={picked.includes(c.id)} onchange={() => togglePick(c.id)} /><span class="t">{c.title}</span></span>
              <span class="m faint">{c.model.split('/').pop()} · {when(c.updated_at)}</span>
            </label>
          {:else}
            <button class="item" class:active={current?.chat.id === c.id} onclick={() => open(c.id)}>
              <span class="t">{c.title}</span>
              <span class="m faint">{c.model.split('/').pop()} · {when(c.updated_at)}</span>
            </button>
            <button class="ghost small del" onclick={() => askDelete([c.id])} title="Delete chat" aria-label="Delete chat {c.title}">🗑</button>
          {/if}
        </div>
      {:else}
        <p class="faint small">No chats yet.</p>
      {/each}
    </div>
  </aside>

  {#if current}
    <section class="conv">
      <header class="row">
        <input class="title" value={current.chat.title} onchange={(e) => rename(e.currentTarget.value)} aria-label="Chat title" />
        <select value={current.chat.model} onchange={(e) => setModel(e.currentTarget.value)} disabled={running} aria-label="Model">
          {#each chatModels as m}<option value={m.name}>{m.name}</option>{/each}
        </select>
        <select value={current.chat.preset_id ?? ''} onchange={(e) => setPreset(e.currentTarget.value)} aria-label="Preset">
          <option value="">No preset</option>
          {#each presets as p}<option value={p.id}>{p.name}</option>{/each}
        </select>
        {#if modelLoaded}
          <button class="ghost" onclick={unloadModel} disabled={!!modelBusy || running} title={running ? 'Stop the reply first' : `Unload ${current.chat.model}: frees ${gb(modelLoaded.vram)} VRAM, ${gb(modelLoaded.ram)} RAM`}>⏏ {modelBusy === 'unload' ? 'Unloading…' : 'Unload'}</button>
        {:else}
          <button class="ghost" onclick={loadModel} disabled={!!modelBusy || !!loadingModel} title="Load {current.chat.model} now">▶ {modelBusy === 'load' ? 'Loading…' : 'Load'}</button>
        {/if}
        <button class="ghost" onclick={() => (showModelSettings = true)} title="Context, GPU layers, KV cache for {current.chat.model}">⚙ Model settings</button>
        <button class="ghost" class:accent={current.chat.system_prompt} onclick={() => ((systemDraft = current.chat.system_prompt), (showSystem = true))}>System prompt</button>
        <button class="ghost" onclick={() => askDelete([current.chat.id])} disabled={running} title="Delete chat">🗑</button>
      </header>

      {#if loadingModel || status}
        <div class="banner info">{status || `Loading ${loadingModel}…`}</div>
      {:else if vram && vram.verdict === 'too_big'}
        <div class="banner bad">
          {vram.summary}
          <button class="small" onclick={() => (app.view = 'models')}>Adjust in Models</button>
        </div>
      {:else if vram && vram.verdict === 'split'}
        <div class="banner warn">
          <b>{current.chat.model}</b>: {gb(vram.vram_bytes)} on the GPU, {gb(vram.ram_bytes)} in RAM{vram.expert_layers_on_cpu ? ' (MoE experts)' : ''}. Replies will be slower than all-GPU.
          <button class="small" onclick={() => (app.view = 'models')}>Adjust in Models</button>
        </div>
      {/if}

      <div class="transcript scroll" bind:this={scroller} onscroll={onScroll}>
        <div class="inner">
          {#each [...stored, ...live] as it, i (i)}
            {#if it.kind === 'user'}
              <div class="msg user">
                {#if editing?.id === it.id}
                  <textarea rows="4" bind:value={editing.text}></textarea>
                  <div class="row end"><button class="ghost" onclick={() => (editing = null)}>Cancel</button><button class="primary" onclick={saveEdit}>Resend</button></div>
                {:else}
                  <div class="utext">{it.text}</div>
                  {#if !running && it.id > 0}<button class="ghost small edit" onclick={() => (editing = { id: it.id, text: it.text })}>Edit</button>{/if}
                {/if}
              </div>
            {:else if it.kind === 'thinking'}
              <ThinkingPanel item={it} hiddenByDefault={hideThinking} />
            {:else if it.kind === 'answer'}
              <div class="msg answer md">{@html renderMarkdown(it.text)}</div>
              {#if it.stats}<div class="stats faint">{statsLine(it.stats)}</div>{/if}
            {:else if it.kind === 'statsonly'}
              <div class="stats faint">{statsLine(it.stats)}</div>
            {:else if it.kind === 'tool'}
              <ToolCard item={it} />
            {:else if it.kind === 'stop'}
              <div class="notice stop">⏹ {it.message}</div>
            {:else if it.kind === 'notice'}
              <div class="notice">ⓘ {it.message}</div>
            {:else if it.kind === 'error'}
              <div class="error-box">{it.message}</div>
            {/if}
          {/each}
          {#if running && !live.some((i) => i.kind !== 'round')}
            <div class="faint pulse">Waiting for the model…</div>
          {/if}
          {#if !running && lastUser && stored.length && stored[stored.length - 1].kind !== 'user'}
            <div class="row"><button class="ghost small" onclick={regenerate}>↻ Regenerate</button></div>
          {/if}
        </div>
      </div>

      <footer>
        <DialBar chat={current.chat} {presets} modelSettings={current.model_settings} {modelInfo} onoverrides={setOverrides} />
        <div class="composer row">
          <textarea rows="3" placeholder="Message {current.chat.model}…  (Enter to send, Shift+Enter for a new line)" bind:value={input} onkeydown={keydown}></textarea>
          {#if running}
            <div class="col runbtns">
              {#if thinkingNow && isLlama()}<button class="small" onclick={answerNow} title="End the thinking and let the model answer now">Answer now</button>{/if}
              <button class="danger stopbtn" onclick={stop}>Stop</button>
            </div>
          {:else}
            <button class="primary" onclick={send} disabled={!input.trim()}>Send</button>
          {/if}
        </div>
      </footer>
    </section>
  {:else}
    <section class="empty col">
      <h2>No chat open</h2>
      <p class="muted">Start one with <b>New chat</b>.</p>
    </section>
  {/if}
</div>

{#if showSystem}
  <Modal title="System prompt for this chat" onclose={() => (showSystem = false)}>
    <p class="faint small">Overrides the preset's and the model's system prompt. Changing it mid-chat means the next reply re-reads the whole conversation (no prompt cache).</p>
    <textarea rows="10" style="width:100%" bind:value={systemDraft}></textarea>
    {#snippet actions()}
      <button onclick={() => (showSystem = false)}>Cancel</button>
      <button class="primary" onclick={() => saveSystem(systemDraft)}>Save</button>
    {/snippet}
  </Modal>
{/if}

{#if confirmDelete}
  {@const n = confirmDelete.ids.length}
  <Modal title={n > 1 ? `Delete ${n} chats?` : 'Delete this chat?'} onclose={() => (confirmDelete = null)}>
    {#if n === 1}
      <p>“{confirmDelete.titles[0]}” and its messages will be removed.</p>
    {:else}
      <ul class="dellist">{#each confirmDelete.titles.slice(0, 8) as t}<li>{t}</li>{/each}{#if n > 8}<li class="faint">…and {n - 8} more</li>{/if}</ul>
    {/if}
    <p class="faint small">This can't be undone. Replies in progress are stopped. The audit log keeps its tool-call entries.</p>
    {#snippet actions()}
      <button onclick={() => (confirmDelete = null)}>Cancel</button>
      <button class="danger" onclick={removeChats}>Delete {n > 1 ? `${n} chats` : 'chat'}</button>
    {/snippet}
  </Modal>
{/if}

{#if showModelSettings && current}
  <ModelSettingsDialog model={current.chat.model} {modelInfo} {running} onclose={() => ((showModelSettings = false), checkVram())} />
{/if}

<style>
  .chat { display: flex; height: 100%; }
  .list { width: 250px; flex: none; border-right: 1px solid var(--line); padding: 10px; background: var(--bg-2); }
  .item { display: flex; flex-direction: column; align-items: flex-start; width: 100%; background: none; border: none; padding: 7px 9px; text-align: left; gap: 1px; }
  .item.active { background: var(--bg-4); }
  .item .t { width: 100%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .item .m { font-size: 11px; }
  .item .row { width: 100%; gap: 6px; }
  .item.pick { cursor: pointer; color: var(--text); border-radius: 6px; }
  .itemwrap { position: relative; }
  .itemwrap .del { position: absolute; top: 6px; right: 2px; opacity: 0; }
  .itemwrap:hover .del, .itemwrap .del:focus-visible { opacity: 1; }
  .itemwrap:hover .item:not(.pick) .t { padding-right: 26px; }
  .selbar { gap: 4px; }
  .dellist { margin: 0 0 8px; padding-left: 20px; }
  .conv { flex: 1; min-width: 0; display: flex; flex-direction: column; }
  header { padding: 8px 14px; border-bottom: 1px solid var(--line); }
  .title { flex: 1; background: transparent; border-color: transparent; font-weight: 600; font-size: 15px; }
  .title:hover { border-color: var(--line); }
  header select { max-width: 280px; }
  header .accent { color: var(--accent-2); }
  .banner { padding: 7px 14px; font-size: 13px; border-bottom: 1px solid var(--line); }
  .banner.warn { background: #3a3020; color: #f0d9a0; }
  .banner.info { background: #1c2733; color: var(--info); }
  .banner.bad { background: #3a1f1f; color: #f2b0b0; }
  .runbtns { gap: 4px; align-self: stretch; }
  .runbtns .stopbtn { flex: 1; }
  .transcript { flex: 1; }
  .inner { max-width: 860px; margin: 0 auto; padding: 18px 22px 30px; }
  .msg.user { margin: 18px 0 8px; padding: 10px 14px; background: var(--bg-3); border-radius: 10px; position: relative; }
  .utext { white-space: pre-wrap; }
  .edit { position: absolute; top: 4px; right: 4px; opacity: 0; }
  .msg.user:hover .edit { opacity: 1; }
  .msg.user textarea { width: 100%; }
  .end { justify-content: flex-end; margin-top: 6px; }
  .msg.answer { margin: 6px 0; }
  .stats { font-size: 11px; margin: 2px 0 10px; }
  .notice { margin: 8px 0; padding: 7px 11px; border-radius: 6px; background: #1c2733; color: var(--info); font-size: 13px; }
  .notice.stop { background: #3a2a1a; color: #f2c08a; border: 1px solid #6b4a2b; font-weight: 500; }
  footer { border-top: 1px solid var(--line); padding: 4px 14px 12px; background: var(--bg-2); }
  .composer textarea { flex: 1; resize: none; }
  .composer button { align-self: stretch; min-width: 80px; }
  .stopbtn { font-weight: 600; }
  .empty { flex: 1; align-items: center; justify-content: center; }
  .pulse { animation: pulse 1.4s ease-in-out infinite; }
  @keyframes pulse { 50% { opacity: .45; } }
</style>
