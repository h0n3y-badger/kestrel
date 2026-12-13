<script>
  // Chat screen, Open WebUI layout: model picker + model buttons in the navbar,
  // assistant turns with an avatar and per-answer actions, user messages as
  // right-hand bubbles, and a rounded composer (centred while the chat is empty).
  // Preset, system prompt, workspace and sampling live in the Controls panel on
  // the right; mode, tools, workspace chip, thinking and the context meter are
  // separate buttons in the composer.
  import { onMount, tick, untrack } from 'svelte';
  import { api, listen } from '../lib/api.js';
  import { app, refreshModels, toast, isLlama, isBasalt, savePref } from '../lib/state.svelte.js';
  import { chatStore, loadChats, askDelete } from '../lib/chats.svelte.js';
  import { itemsFromMessages, applyEvent } from '../lib/transcript.js';
  import { codeSource, renderMarkdown } from '../lib/markdown.js';
  import { inherited } from '../lib/overrides.js';
  import { effectiveMode } from '../lib/harness.js';
  import { gb, when } from '../lib/format.js';
  import Icon from '../lib/Icon.svelte';
  import Modal from '../lib/Modal.svelte';
  import ModelPicker from '../lib/ModelPicker.svelte';
  import ThinkingPanel from '../lib/ThinkingPanel.svelte';
  import ToolCard from '../lib/ToolCard.svelte';
  import PlanCard from '../lib/PlanCard.svelte';
  import ContextMeter from '../lib/ContextMeter.svelte';
  import ControlsPanel from './ControlsPanel.svelte';
  import ToolsMenu from './ToolsMenu.svelte';
  import ModeMenu from './ModeMenu.svelte';
  import PermissionsMenu from './PermissionsMenu.svelte';
  import WorkspaceChip from './WorkspaceChip.svelte';
  import PentestBar from './PentestBar.svelte';
  import PentestPanel from './PentestPanel.svelte';
  import ModelSettingsDialog from './ModelSettingsDialog.svelte';

  let current = $state(null); // ChatView from the backend, or a draft (chat.id null)
  let modelInfo = $state(null);
  let presets = $state([]);
  let live = $state([]); // items of the reply being generated
  let running = $state(false);
  let input = $state('');
  let editing = $state(null); // {id, text}
  let showModelSettings = $state(false);
  let modelBusy = $state('');
  let vram = $state(null);
  let loadingModel = $state('');
  let status = $state(''); // transient "Loading model…" from the backend
  let copied = $state(''); // key of the item whose copy button shows a tick
  let scroller = $state();
  let composer = $state();
  let stickToBottom = true;
  let seenNonce = -1;
  // Context fill: {used, limit, elided} from chat_context and live `context` events.
  let ctxInfo = $state(null);
  let compacting = $state(false);
  let showSummary = $state(false);

  let isDraft = $derived(current != null && current.chat.id == null);
  let modelLoaded = $derived(current ? app.running.find((r) => r.name === current.chat.model) : null);
  let thinkingNow = $derived(running && live.some((i) => i.kind === 'thinking' && !i.done));
  let stored = $derived(current ? itemsFromMessages(current.messages) : []);
  let lastUser = $derived(stored.findLast((i) => i.kind === 'user'));
  let canRegen = $derived(!running && !!lastUser && stored.length > 0 && stored[stored.length - 1].kind !== 'user');
  let hideThinking = $derived(app.settings?.hide_thinking ?? false);
  let chatModels = $derived(app.models.filter((m) => !m.name.includes('embed')));
  let modelShort = $derived(current?.chat.model.split('/').pop() ?? '');
  let blank = $derived(!!current && !stored.length && !live.length && !running);
  // Things set in the Controls panel (mode, tools and think have their own buttons).
  let overrideCount = $derived(Object.keys(current?.chat.overrides ?? {}).filter((k) => !['tools', 'think', 'mode', 'permissions', 'pentest'].includes(k)).length + (current?.chat.system_prompt ? 1 : 0) + (current?.chat.preset_id != null ? 1 : 0));
  let mode = $derived(current ? effectiveMode(current.chat, app.settings, app.modes) : null);
  let isPentest = $derived(mode?.id === 'pentest');
  // Findings + topology for the current chat (filled by record_finding/note_host).
  let pentest = $state({ findings: [], hosts: [] });
  // Bundled recon MCP tooling available on this machine (installed CLIs).
  let reconTools = $state([]);
  let reconError = $state('');
  let reconSetup = false;

  // Context meter: live/chat_context numbers; else the last reply's stats.
  let lastStats = $derived(stored.findLast((i) => i.stats?.ctx_limit)?.stats);
  let meter = $derived.by(() => {
    if (ctxInfo && ctxInfo.limit > 0) return ctxInfo;
    if (lastStats) return { used: lastStats.ctx_used ?? 0, limit: lastStats.ctx_limit, elided: ctxInfo?.elided ?? 0 };
    return ctxInfo;
  });
  let canCompact = $derived(!running && !compacting && !isDraft && stored.some((i) => i.kind === 'user'));

  // Stored + live items as turns: a user message, or everything the assistant did until the next one.
  let turns = $derived.by(() => {
    const out = [];
    for (const it of [...stored, ...live]) {
      if (it.kind === 'round') continue;
      if (it.kind === 'user') out.push({ user: it });
      else {
        let t = out[out.length - 1];
        if (!t || t.user) out.push((t = { items: [] }));
        t.items.push(it);
      }
    }
    return out;
  });

  // The compaction divider goes after the last turn holding a summarised message.
  let compactAfter = $derived.by(() => {
    const upto = current?.compaction?.upto_message_id;
    if (upto == null) return -1;
    let at = -1;
    turns.forEach((t, ti) => {
      const ids = t.user ? [t.user.id] : t.items.map((i) => i.msgId ?? i.id);
      if (ids.some((id) => id > 0 && id <= upto)) at = ti;
    });
    return at;
  });

  let ctx = $derived({ chat: current?.chat, presets, modelSettings: current?.model_settings, modelInfo });
  let thinkValues = $derived(modelInfo?.thinking?.values ?? (modelInfo?.capabilities?.includes('thinking') ? [false, true] : null));
  let thinkNow = $derived(current?.chat.overrides?.think ?? inherited('think', ctx)[0] ?? modelInfo?.thinking?.default ?? null);

  // Sidebar selection → this view.
  $effect(() => {
    const id = chatStore.openId;
    const nonce = chatStore.draftNonce;
    const have = chatModels.length;
    untrack(() => {
      if (id != null) {
        if (current?.chat.id !== id) open(id);
      } else if (have && (!isDraft || nonce !== seenNonce)) {
        seenNonce = nonce;
        startDraft();
      }
    });
  });

  // A rename in the sidebar must not be undone by this view's next update_chat.
  $effect(() => {
    const r = app.chatTitleChanged;
    if (r && current?.chat.id === r.id) untrack(() => (current.chat.title = r.title));
  });

  // Composer grows with its text, up to a limit.
  $effect(() => {
    input;
    if (!composer) return;
    composer.style.height = 'auto';
    composer.style.height = Math.min(composer.scrollHeight, 260) + 'px';
  });

  function resetView() {
    pending = [];
    clearTimeout(flushTimer);
    flushTimer = null;
    live = [];
    editing = null;
    status = '';
    ctxInfo = null;
    showSummary = false;
  }

  async function refreshContext() {
    const id = current?.chat.id;
    if (id == null) return;
    try {
      const c = await api.chatContext(id);
      if (current?.chat.id !== id) return;
      ctxInfo = { used: c.used ?? 0, limit: c.limit ?? 0, elided: ctxInfo?.elided ?? 0 };
      if (c.compaction !== undefined) current.compaction = c.compaction;
    } catch {
      // Older core without chat_context: the meter falls back to the last reply's stats.
    }
  }

  async function compact() {
    const id = current.chat.id;
    compacting = true;
    try {
      const info = await api.compactChat(id);
      if (current?.chat.id !== id) return;
      current = await api.chat(id);
      await refreshContext();
      toast(`Summarized ${info?.messages_covered ?? 'earlier'} messages for the model.`);
    } catch (e) {
      toast(`Couldn't compact: ${String(e).split('\n')[0]}`);
    } finally {
      compacting = false;
    }
  }

  async function undoCompaction() {
    const id = current.chat.id;
    try {
      await api.clearCompaction(id);
      if (current?.chat.id !== id) return;
      current = await api.chat(id);
      showSummary = false;
      await refreshContext();
      toast('The model sees the full conversation again.');
    } catch (e) {
      toast(String(e));
    }
  }

  function startDraft() {
    resetView();
    const names = chatModels.map((m) => m.name);
    const model = [chatStore.draftModel, chatStore.list[0]?.model, names[0]].find((m) => m && names.includes(m));
    if (!model) {
      current = null;
      return;
    }
    const row = app.models.find((m) => m.name === model);
    current = {
      chat: { id: null, title: 'New chat', model, preset_id: null, overrides: {}, system_prompt: '' },
      messages: [],
      model_settings: row?.settings ?? null,
      running: false,
    };
    running = false;
    afterModelChange(model);
    tick().then(() => composer?.focus());
  }

  async function open(id) {
    resetView();
    try {
      current = await api.chat(id);
    } catch (e) {
      toast(String(e));
      chatStore.openId = null;
      return;
    }
    running = current.running;
    afterModelChange(current.chat.model);
    refreshContext();
    refreshPentest();
    if (current.chat.overrides?.mode === 'pentest') ensureReconTools();
    await tick();
    scrollDown(true);
  }

  // Opening a chat, starting a draft or picking a model never loads it: that
  // happens on the first send, or with the Load button in the header.
  async function afterModelChange(model) {
    modelInfo = null;
    modelInfo = await api.modelInfo(model).catch(() => null);
    checkVram();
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

  async function saveChat() {
    if (!isDraft) await api.updateChat($state.snapshot(current.chat)).catch((e) => toast(String(e)));
  }

  async function setModel(model) {
    chatStore.draftModel = model;
    if (isDraft) {
      current.chat.model = model;
      current.model_settings = app.models.find((m) => m.name === model)?.settings ?? null;
      afterModelChange(model);
      return;
    }
    current.chat.model = model;
    await saveChat();
    await open(current.chat.id);
    loadChats();
  }

  async function setPreset(id) {
    current.chat.preset_id = id === '' ? null : Number(id);
    if (isDraft) return;
    await saveChat();
    current = await api.chat(current.chat.id);
  }

  async function refreshPentest() {
    const id = current?.chat.id;
    if (id == null) {
      pentest = { findings: [], hosts: [] };
      return;
    }
    try {
      pentest = await api.pentestData(id);
    } catch (e) {
      /* chat may have just been deleted */
    }
  }

  // Register the bundled recon MCP server and learn which tools are installed.
  async function ensureReconTools(force = false) {
    if (reconSetup && !force) return;
    reconSetup = true;
    try {
      const r = await api.setupPentestTools();
      reconTools = r.tools ?? [];
      reconError = r.error || '';
    } catch (e) {
      reconError = String(e);
    }
  }

  // Top-left switch: flip the chat into (or out of) pentest mode. Entering also
  // turns on auto permissions (so in-scope recon doesn't prompt for every command),
  // opens the panel, and sets up the recon tooling.
  function togglePentest() {
    const o = { ...(current.chat.overrides ?? {}) };
    if (isPentest) {
      delete o.mode;
      delete o.permissions;
    } else {
      o.mode = 'pentest';
      o.permissions = 'auto';
      if (!o.pentest) o.pentest = { targets: [], unscoped: false };
      app.pentestPanel = true;
      savePref('kestrel.pentest', '1');
      ensureReconTools();
    }
    setOverrides(o);
  }

  function togglePentestPanel() {
    app.pentestPanel = !app.pentestPanel;
    savePref('kestrel.pentest', app.pentestPanel ? '1' : '0');
  }

  async function setOverrides(o) {
    const promptChanged = (o.mode ?? null) !== (current.chat.overrides?.mode ?? null) || (o.workspace ?? null) !== (current.chat.overrides?.workspace ?? null);
    current.chat.overrides = o;
    await saveChat();
    // Mode and workspace change the system prompt, so the context use too.
    if (promptChanged && !isDraft) refreshContext();
  }

  async function saveSystem(text) {
    current.chat.system_prompt = text;
    await saveChat();
  }

  function setThink(v) {
    setOverrides({ ...(current.chat.overrides ?? {}), think: v });
  }
  function resetThink() {
    const o = { ...(current.chat.overrides ?? {}) };
    delete o.think;
    setOverrides(o);
  }

  function toggleControls() {
    app.controls = !app.controls;
    savePref('kestrel.controls', app.controls ? '1' : '0');
  }

  // The draft becomes a real chat with its first message.
  async function materialize() {
    const d = $state.snapshot(current.chat);
    const c = await api.createChat(d.model);
    if (d.preset_id != null || d.system_prompt || Object.keys(d.overrides ?? {}).length) {
      await api.updateChat({ ...c, preset_id: d.preset_id, system_prompt: d.system_prompt, overrides: d.overrides });
    }
    current = await api.chat(c.id);
    chatStore.openId = c.id;
  }

  async function send() {
    const text = input.trim();
    if (!text || running || compacting || !current) return;
    if (isDraft) {
      try {
        await materialize();
      } catch (e) {
        return toast(String(e));
      }
    }
    input = '';
    current.messages = [...current.messages, { id: -1, role: 'user', content: text, meta: {} }];
    live = [];
    running = true;
    stickToBottom = true;
    await tick();
    scrollDown(true);
    try {
      await api.send(current.chat.id, text);
    } catch (e) {
      running = false;
      toast(String(e));
    }
    loadChats();
  }

  async function stop() {
    if (current?.chat.id != null) await api.stop(current.chat.id);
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

  async function copy(text, key) {
    try {
      await navigator.clipboard.writeText(text);
    } catch {
      const ta = document.createElement('textarea');
      ta.value = text;
      document.body.appendChild(ta);
      ta.select();
      document.execCommand('copy');
      ta.remove();
    }
    copied = key;
    setTimeout(() => copied === key && (copied = ''), 1500);
  }

  // Copy buttons on code blocks (rendered markdown). Copies the block's source
  // text kept by the renderer, never the DOM: rendered text can differ from what
  // the clipboard would get (hidden spans, look-alike markup).
  function transcriptClick(e) {
    const b = e.target.closest?.('button.codecopy');
    if (!b) return;
    const text = codeSource(b.dataset.code ?? '');
    if (text === undefined) {
      b.textContent = 'Copy failed';
      setTimeout(() => (b.textContent = 'Copy'), 1500);
      return;
    }
    copy(text, 'code');
    b.textContent = 'Copied';
    setTimeout(() => (b.textContent = 'Copy'), 1500);
  }

  function scrollDown(force = false) {
    if (scroller && (force || stickToBottom)) scroller.scrollTop = scroller.scrollHeight;
  }
  function onScroll() {
    stickToBottom = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 80;
  }

  function keydown(e) {
    if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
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
    api.presets().then((p) => (presets = p));
    const subs = [
      listen('turn', async (e) => {
        if (current?.chat.id == null || e.payload.chat_id !== current.chat.id) return;
        let ev = e.payload.event;
        if (ev.type === 'status') {
          status = ev.message;
          return;
        }
        status = '';
        if (ev.type === 'context') {
          // Start of every round: how full the context is after fitting. `elided` counts
          // tool results dropped this round; `compacted` = auto-compacted this round.
          ctxInfo = { used: ev.used ?? 0, limit: ev.limit ?? 0, elided: (ctxInfo?.elided ?? 0) + (Number(ev.elided) || 0) };
          // The core sends its own notice saying what was summarised; pick up the summary.
          if (ev.compacted) refreshContext();
          return;
        }
        if (ev.type === 'pentest') {
          // record_finding / note_host: refresh the panel live.
          refreshPentest();
          return;
        }
        // Fast models send hundreds of events a second: apply them in batches, one
        // render and one scroll (layout) per batch instead of per token.
        pending.push(ev);
        flushTimer ??= setTimeout(flushTurn, 30);
      }),
      listen('turn_finished', async (e) => {
        if (current?.chat.id == null || e.payload.chat_id !== current.chat.id) return;
        flushTurn();
        const keep = live.filter((i) => i.kind === 'error');
        current = await api.chat(current.chat.id);
        running = false;
        status = '';
        live = keep;
        refreshContext();
        refreshPentest();
        loadChats();
        refreshModels();
      }),
    ];
    return () => subs.forEach((s) => s.then((f) => f()));
  });
</script>

{#snippet avatar()}
  <div class="av" aria-hidden="true">
    <svg width="15" height="15" viewBox="0 0 24 24"><path d="M3 9 L12 4 L21 9 L12 13 Z" fill="currentColor" /><path d="M12 13 L12 20 L8 16 Z" fill="currentColor" opacity=".6" /></svg>
  </div>
{/snippet}

<div class="chat">
  {#if current}
    <section class="conv" class:blank>
      <header class="nav row">
        <button class="ptoggle" class:on={isPentest} onclick={togglePentest} aria-pressed={isPentest} title={isPentest ? 'Pentest mode on — click to leave' : 'Switch this chat to pentest mode (networked shell, scope, findings)'}>
          <Icon name="shield" size={15} />Pentest
        </button>
        <ModelPicker value={current.chat.model} models={chatModels} disabled={running} onpick={setModel} />
        {#if modelLoaded}
          {#if isBasalt()}
            <span class="chip ok" title="{current.chat.model}: loaded by basalt{modelLoaded.ctx ? ` (context ${modelLoaded.ctx})` : ''}"><span class="led"></span>loaded{modelLoaded.ctx ? ` · ${Math.round(modelLoaded.ctx / 1024)}k` : ''}</span>
          {:else}
            <span class="chip ok" title="{current.chat.model}: {gb(modelLoaded.vram)} VRAM, {gb(modelLoaded.ram)} RAM (measured)"><span class="led"></span>{gb(modelLoaded.vram)}{modelLoaded.ram > 0.5e9 ? ` + ${gb(modelLoaded.ram)} RAM` : ''}</span>
          {/if}
          <button class="icon sm" onclick={unloadModel} disabled={!!modelBusy || running} aria-label="Unload" title={running ? 'Stop the reply first' : isBasalt() ? `Unload ${current.chat.model} from basalt` : `Unload ${current.chat.model}: frees ${gb(modelLoaded.vram)} VRAM, ${gb(modelLoaded.ram)} RAM`}><Icon name="eject" size={16} /></button>
        {:else}
          <button class="pill" onclick={loadModel} disabled={!!modelBusy || !!loadingModel} aria-label="Load" title="Load {current.chat.model} now"><Icon name="play" size={12} />{modelBusy === 'load' || loadingModel ? 'Loading…' : 'Load'}</button>
        {/if}
        <div class="grow"></div>
        <button class="icon" onclick={() => (showModelSettings = true)} aria-label="Model settings" title="Model settings: context, GPU layers, KV cache for {current.chat.model}"><Icon name="cpu" /></button>
        <button class="icon badged" class:on={app.controls} onclick={toggleControls} aria-label="Controls" aria-pressed={app.controls} title="Controls: system prompt, preset, workspace, sampling">
          <Icon name="sliders" />{#if overrideCount}<span class="badge">{overrideCount}</span>{/if}
        </button>
        {#if !isDraft}<button class="icon" onclick={() => askDelete([current.chat.id])} disabled={running} aria-label="Delete chat" title="Delete chat"><Icon name="trash" /></button>{/if}
      </header>

      {#if isPentest}
        <PentestBar
          chat={current.chat}
          onoverrides={setOverrides}
          findings={pentest.findings.length}
          hosts={pentest.hosts.length}
          tools={reconTools.length}
          panelOpen={app.pentestPanel}
          ontogglepanel={togglePentestPanel}
        />
      {/if}

      {#if loadingModel || status}
        <div class="banner info"><span class="spin"></span>{status || `Loading ${loadingModel}…`}</div>
      {:else if vram && vram.verdict === 'too_big'}
        <div class="banner bad">
          <span class="grow">{vram.summary}</span>
          <button class="small" onclick={() => (app.view = 'models')}>Adjust in Models</button>
        </div>
      {:else if vram && vram.verdict === 'split'}
        <div class="banner warn">
          <span class="grow"><b>{modelShort}</b>: {gb(vram.vram_bytes)} on the GPU, {gb(vram.ram_bytes)} in RAM{vram.expert_layers_on_cpu ? ' (MoE experts)' : ''}. Replies will be slower than all-GPU.</span>
          <button class="small" onclick={() => (app.view = 'models')}>Adjust in Models</button>
        </div>
      {/if}

      {#if !blank}
        <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
        <div class="transcript scroll" bind:this={scroller} onscroll={onScroll} onclick={transcriptClick}>
          <div class="inner">
            {#each turns as t, ti (ti)}
              {#if t.user}
                {@const it = t.user}
                <div class="msg user">
                  {#if editing?.id === it.id}
                    <div class="editbox">
                      <textarea rows="4" bind:value={editing.text}></textarea>
                      <div class="row end"><button class="ghost small" onclick={() => (editing = null)}>Cancel</button><button class="primary small" onclick={saveEdit}>Resend</button></div>
                    </div>
                  {:else}
                    <div class="bubble utext">{it.text}</div>
                    <div class="uacts row">
                      {#if !running && it.id > 0}<button class="icon sm edit" onclick={() => (editing = { id: it.id, text: it.text })} aria-label="Edit" title="Edit and resend"><Icon name="pencil" size={14} /></button>{/if}
                      <button class="icon sm" onclick={() => copy(it.text, 'u' + ti)} aria-label="Copy message" title="Copy"><Icon name={copied === 'u' + ti ? 'check' : 'copy'} size={14} /></button>
                    </div>
                  {/if}
                </div>
              {:else}
                {@const lastTurn = ti === turns.length - 1}
                {@const lastPlan = t.items.findLastIndex((x) => x.kind === 'tool' && x.name === 'update_plan')}
                <div class="turn">
                  {@render avatar()}
                  <div class="tbody">
                    <div class="who">{modelShort}</div>
                    {#each t.items as it, i (i)}
                      {@const lastItem = lastTurn && i === t.items.length - 1}
                      {#if it.kind === 'thinking'}
                        <ThinkingPanel item={it} hiddenByDefault={hideThinking} />
                      {:else if it.kind === 'answer'}
                        <div class="msg answer md">{@html renderMarkdown(it.text)}</div>
                      {:else if it.kind === 'tool' && it.name === 'update_plan'}
                        <PlanCard item={it} latest={i === lastPlan} />
                      {:else if it.kind === 'tool'}
                        <ToolCard item={it} />
                      {:else if it.kind === 'stop'}
                        <div class="notice stop"><Icon name="stop" size={14} />{it.message}</div>
                      {:else if it.kind === 'notice'}
                        <div class="notice"><Icon name="info" size={14} />{it.message}</div>
                      {:else if it.kind === 'error'}
                        <div class="error-box">{it.message}</div>
                      {/if}
                      {#if it.stats || (lastItem && canRegen)}
                        <div class="actions row" class:keep={lastItem}>
                          {#if it.kind === 'answer'}<button class="icon sm" onclick={() => copy(it.text, `${ti}.${i}`)} aria-label="Copy" title="Copy"><Icon name={copied === `${ti}.${i}` ? 'check' : 'copy'} size={15} /></button>{/if}
                          {#if lastItem && canRegen}<button class="icon sm" onclick={regenerate} aria-label="Regenerate" title="Regenerate"><Icon name="refresh" size={15} /></button>{/if}
                          {#if it.stats}<span class="stats">{statsLine(it.stats)}</span>{/if}
                        </div>
                      {/if}
                    {/each}
                  </div>
                </div>
              {/if}
              {#if ti === compactAfter}
                <div class="compacted row" role="separator">
                  <span class="line"></span>
                  <Icon name="compact" size={13} />
                  <span>Earlier messages are summarized for the model</span>
                  <button class="ghost small" onclick={() => (showSummary = true)}>View summary</button>
                  <button class="ghost small" onclick={undoCompaction} disabled={running || compacting} title="Send the full conversation again (if it fits)">Undo</button>
                  <span class="line"></span>
                </div>
              {/if}
            {/each}
            {#if running && !live.some((i) => i.kind !== 'round')}
              <div class="turn">
                {@render avatar()}
                <div class="tbody"><div class="who">{modelShort}</div><div class="typing" aria-label="Waiting for the model"><span></span><span></span><span></span></div></div>
              </div>
            {/if}
          </div>
        </div>
      {/if}

      <div class="dock">
        {#if blank}
          <div class="hello col">
            <div class="bigav">{@render avatar()}</div>
            <h1>{modelShort}</h1>
            <p class="faint">How can I help you today?</p>
          </div>
        {/if}
        <div class="composer">
          <textarea bind:this={composer} rows="1" placeholder="Message {modelShort}" bind:value={input} onkeydown={keydown}></textarea>
          <div class="bar row">
            <ModeMenu chat={current.chat} onoverrides={setOverrides} />
            <PermissionsMenu chat={current.chat} onoverrides={setOverrides} />
            <ToolsMenu chat={current.chat} {mode} {modelInfo} onoverrides={setOverrides} />
            <WorkspaceChip chat={current.chat} {mode} onoverrides={setOverrides} />
            {#if thinkValues}
              <div class="think row" title="Thinking for this chat">
                <span class="lbl">Think</span>
                <div class="seg">
                  {#each thinkValues as v}
                    <button class:on={thinkNow === v} onclick={() => setThink(v)}>{v === true ? 'on' : v === false ? 'off' : v}</button>
                  {/each}
                </div>
                {#if current.chat.overrides?.think != null}<button class="ghost small" title="Use the model default" onclick={resetThink}>↺</button>{/if}
              </div>
            {/if}
            {#if thinkingNow && (isLlama() || isBasalt())}<button class="pill" onclick={answerNow} title="End the thinking and let the model answer now"><Icon name="fast" size={13} />Answer now</button>{/if}
            <div class="grow"></div>
            {#if !isDraft && meter}
              <ContextMeter used={meter.used} limit={meter.limit} elided={meter.elided} compaction={current.compaction} compactAt={app.settings?.harness?.context?.auto_compact === false ? 0 : (app.settings?.harness?.context?.compact_at ?? 0.75)} {compacting} {canCompact} oncompact={compact} onviewsummary={() => (showSummary = true)} onundo={undoCompaction} />
            {/if}
            {#if running}
              <button class="send stop" onclick={stop} aria-label="Stop" title="Stop (Esc)"><Icon name="stop" size={14} stroke={2.4} /></button>
            {:else}
              <button class="send" onclick={send} disabled={!input.trim() || compacting} aria-label="Send" title={compacting ? 'Wait for the summary' : 'Send (Enter)'}><Icon name="arrowUp" size={18} stroke={2.2} /></button>
            {/if}
          </div>
        </div>
        <div class="hint">Enter to send · Shift+Enter for a new line{running ? ' · Esc stops' : ''}</div>
      </div>
    </section>

    {#if app.controls}
      {#key current.chat.id ?? `draft${chatStore.draftNonce}`}
        <ControlsPanel chat={current.chat} {presets} modelSettings={current.model_settings} {modelInfo} onoverrides={setOverrides} onpreset={setPreset} onsystem={saveSystem} onclose={toggleControls} />
      {/key}
    {/if}

    {#if isPentest && app.pentestPanel}
      <PentestPanel
        chat={current.chat}
        findings={pentest.findings}
        hosts={pentest.hosts}
        tools={reconTools}
        toolsError={reconError}
        onredetect={() => ensureReconTools(true)}
        onclose={togglePentestPanel}
        ondelete={async (id) => { await api.deleteFinding(id); refreshPentest(); }}
        onclear={async () => { await api.clearPentest(current.chat.id); refreshPentest(); }}
        onexport={() => toast('Report copied to clipboard')}
      />
    {/if}
  {:else if app.modelsLoaded}
    <section class="empty col">
      {#if app.modelsError}
        <h2>Couldn't list models</h2>
        <p class="error-box small">{app.modelsError}</p>
      {:else if !chatModels.length}
        <h2>No models installed</h2>
        <p class="muted">Download one to start chatting.</p>
        <button class="primary" onclick={() => (app.view = 'get')}>Get models</button>
      {:else}
        <h2>No chat open</h2>
        <p class="muted">Start one with <b>New chat</b>.</p>
      {/if}
    </section>
  {/if}
</div>

{#if showModelSettings && current}
  <ModelSettingsDialog model={current.chat.model} {modelInfo} {running} onclose={() => ((showModelSettings = false), checkVram())} />
{/if}

{#if showSummary && current?.compaction}
  <Modal title="Summary of earlier messages" wide onclose={() => (showSummary = false)}>
    <p class="faint small sumnote">The model sees this instead of the first {current.compaction.messages_covered} messages{current.compaction.created_at ? ` (written ${when(current.compaction.created_at)})` : ''}. The transcript keeps them all.</p>
    <div class="md">{@html renderMarkdown(current.compaction.summary)}</div>
    {#snippet actions()}
      <button class="ghost" onclick={undoCompaction} disabled={running || compacting}>Undo compaction</button>
      <button onclick={() => (showSummary = false)}>Close</button>
    {/snippet}
  </Modal>
{/if}

<style>
  .chat { display: flex; height: 100%; }
  .conv { flex: 1; min-width: 0; display: flex; flex-direction: column; position: relative; }

  /* navbar */
  .nav { height: 52px; flex: none; padding: 0 12px 0 10px; gap: 6px; }
  /* top-left pentest switch */
  .ptoggle {
    display: inline-flex; align-items: center; gap: 5px; flex: none;
    padding: 5px 11px; border-radius: var(--radius-lg); font-size: 12.5px; font-weight: 600;
    background: var(--bg-3); border: 1px solid var(--line-2); color: var(--text-2); cursor: pointer;
    transition: background .12s, color .12s, border-color .12s;
  }
  .ptoggle:hover { background: var(--bg-4); color: var(--text); }
  .ptoggle.on {
    background: color-mix(in srgb, #f38ba8 16%, var(--bg-3));
    border-color: #f38ba8; color: #f38ba8;
  }
  .chip { display: inline-flex; align-items: center; gap: 6px; font-size: 12px; color: var(--text-2); padding: 2px 9px; border-radius: var(--radius-pill); background: var(--bg-2); border: 1px solid var(--line); font-variant-numeric: tabular-nums; }
  .chip .led { width: 6px; height: 6px; border-radius: 50%; background: var(--ok); box-shadow: 0 0 6px var(--ok); }
  .badged { position: relative; }
  .badge { position: absolute; top: 1px; right: 0; min-width: 15px; height: 15px; padding: 0 4px; border-radius: var(--radius-pill); background: var(--accent); color: var(--accent-ink); font-size: 10px; font-weight: 700; line-height: 15px; }

  /* banners */
  .banner { display: flex; align-items: center; gap: 10px; margin: 0 auto 6px; width: min(820px, calc(100% - 40px)); padding: 7px 12px; font-size: 13px; border-radius: var(--radius-lg); border: 1px solid; }
  .banner.warn { background: var(--warn-bg); color: var(--warn); border-color: var(--warn-line); }
  .banner.info { background: var(--info-bg); color: var(--interactive-text); border-color: var(--info-line); }
  .banner.bad { background: var(--bad-bg); color: var(--bad); border-color: var(--bad-line); }
  .spin { width: 12px; height: 12px; border-radius: 50%; border: 2px solid currentColor; border-right-color: transparent; animation: spin .8s linear infinite; flex: none; }
  @keyframes spin { to { transform: rotate(360deg); } }

  /* transcript */
  .transcript { flex: 1; }
  .inner { max-width: 820px; margin: 0 auto; padding: 14px 24px 36px; }
  .msg.user { display: flex; flex-direction: column; align-items: flex-end; margin: 22px 0 6px; }
  .bubble { max-width: 78%; padding: 10px 16px; background: var(--bg-3); border-radius: 20px; border-bottom-right-radius: 6px; }
  .utext { white-space: pre-wrap; overflow-wrap: anywhere; }
  .uacts { gap: 0; margin-top: 3px; opacity: 0; transition: opacity .12s; }
  .msg.user:hover .uacts, .uacts:focus-within { opacity: 1; }
  .editbox { width: 100%; background: var(--bg-3); border-radius: var(--radius-xl); padding: 10px; }
  .editbox textarea { width: 100%; background: transparent; border: none; resize: vertical; }
  .end { justify-content: flex-end; margin-top: 6px; }

  .turn { display: flex; gap: 14px; margin: 14px 0 6px; }
  .av { width: 28px; height: 28px; flex: none; border-radius: 50%; display: grid; place-items: center; background: var(--accent-bg); color: var(--accent); border: 1px solid rgba(250, 178, 131, .25); }
  .tbody { flex: 1; min-width: 0; }
  .who { font-weight: 600; font-size: 13.5px; line-height: 28px; margin-bottom: 2px; }
  .msg.answer { margin: 4px 0; }
  .actions { gap: 2px; margin: 4px 0 10px -4px; opacity: 0; transition: opacity .12s; }
  .turn:hover .actions, .actions.keep, .actions:focus-within { opacity: 1; }
  .stats { font-size: 11.5px; color: var(--text-3); margin-left: 6px; font-variant-numeric: tabular-nums; }
  .notice { display: flex; align-items: center; gap: 8px; margin: 8px 0; padding: 8px 12px; border-radius: var(--radius-lg); background: var(--info-bg); border: 1px solid var(--info-line); color: var(--interactive-text); font-size: 13px; }
  .notice.stop { background: var(--warn-bg); border-color: var(--warn-line); color: var(--warn); font-weight: 500; }
  .typing { display: flex; gap: 4px; padding: 10px 0; }
  .typing span { width: 7px; height: 7px; border-radius: 50%; background: var(--text-3); animation: blink 1.2s infinite ease-in-out; }
  .typing span:nth-child(2) { animation-delay: .15s; }
  .typing span:nth-child(3) { animation-delay: .3s; }
  @keyframes blink { 0%, 80%, 100% { opacity: .25; transform: scale(.85); } 40% { opacity: 1; transform: scale(1); } }

  /* markdown code blocks with a header (rendered in lib/markdown.js) */
  .transcript :global(.codeblock) { margin: .7em 0; border: 1px solid var(--line); border-radius: var(--radius-lg); overflow: hidden; background: var(--bg-deep); }
  .transcript :global(.codehead) { display: flex; align-items: center; justify-content: space-between; padding: 4px 6px 4px 12px; font-size: 11.5px; color: var(--text-3); background: var(--bg-2); border-bottom: 1px solid var(--line); font-family: var(--mono); }
  .transcript :global(.codecopy) { background: none; border: none; color: var(--text-3); font-size: 11.5px; padding: 2px 8px; }
  .transcript :global(.codecopy:hover) { color: var(--text); background: var(--bg-4); }
  .transcript :global(.codeblock pre) { margin: 0; border: none; border-radius: 0; }

  /* composer */
  .dock { flex: none; padding: 4px 24px 10px; display: flex; flex-direction: column; align-items: center; position: relative; }
  /* the transcript fades out above the composer */
  .dock::before { content: ''; position: absolute; left: 0; right: 10px; bottom: 100%; height: 28px; background: linear-gradient(to bottom, transparent, var(--bg)); pointer-events: none; }
  .conv.blank .dock::before { display: none; }
  .conv.blank .dock { flex: 1; justify-content: center; padding-bottom: 14vh; }
  .hello { align-items: center; gap: 4px; margin-bottom: 22px; text-align: center; }
  .hello h1 { margin: 8px 0 0; font-size: 26px; }
  .hello p { margin: 0; font-size: 15px; }
  .bigav :global(.av) { width: 52px; height: 52px; }
  .bigav :global(.av svg) { width: 26px; height: 26px; }
  .composer {
    width: 100%; max-width: 772px; background: var(--bg-2); border: 1px solid var(--line-2); border-radius: 24px;
    padding: 10px 10px 8px 16px; transition: border-color .15s; box-shadow: 0 4px 24px rgba(0, 0, 0, .25);
  }
  .composer:focus-within { border-color: var(--line-3); }
  .composer textarea { width: 100%; resize: none; background: none; border: none; padding: 6px 2px; max-height: 260px; line-height: 1.5; font-size: 14.5px; }
  .bar { gap: 6px; padding-top: 4px; flex-wrap: wrap; row-gap: 6px; }

  /* compaction divider */
  .compacted { gap: 8px; margin: 18px 0 8px; color: var(--text-3); font-size: 12px; }
  .compacted .line { flex: 1; height: 1px; background: var(--line-2); }
  .compacted :global(.ic) { color: var(--info); }
  .compacted button { color: var(--interactive-text); }
  .sumnote { margin: 0 0 10px; }
  .think { gap: 6px; color: var(--text-3); margin-left: 4px; }
  .think .lbl { font-size: 12.5px; }
  .seg { display: flex; border: 1px solid var(--line-2); border-radius: var(--radius-pill); overflow: hidden; }
  .seg button { border: none; border-radius: 0; padding: 2px 10px; font-size: 12px; background: transparent; color: var(--text-2); }
  .seg button.on { background: var(--think-bg); color: var(--think); font-weight: 600; box-shadow: inset 0 0 0 1px var(--think-line); border-radius: var(--radius-pill); }
  .send { width: 34px; height: 34px; padding: 0; border-radius: 50%; display: grid; place-items: center; background: var(--text); color: var(--bg); border: none; }
  .send:hover:not(:disabled) { background: #fff; border: none; }
  .send:disabled { background: var(--bg-4); color: var(--text-3); opacity: 1; }
  .send.stop { background: var(--text); }
  .hint { font-size: 11.5px; color: var(--text-4); padding-top: 6px; }

  .empty { flex: 1; align-items: center; justify-content: center; }
  .empty h2 { margin: 0; }
</style>
