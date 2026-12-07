<script>
  // One approval at a time, answered individually. Deliberately no "approve all".
  // Everything shown here can come from the model or an MCP server, so: which
  // chat asked is shown, invisible characters are made visible, nothing is
  // hidden off to the side, and long commands say so.
  import Modal from './Modal.svelte';
  import { api } from './api.js';
  import { diffLines } from './markdown.js';
  import { reveal, revealText, countInvisible } from './invisible.js';
  import { chatStore, openChat } from './chats.svelte.js';
  import { app } from './state.svelte.js';

  let { queue = $bindable([]) } = $props();
  let current = $derived(queue[0]);

  // The buttons arm a moment after a request appears, so a click meant for
  // something else (the request can pop up under the pointer) can't approve it.
  const ARM_MS = 600;
  let armed = $state(false);
  // "Show chat": the dialog steps aside so the chat that asked can be read.
  let peek = $state(false);
  let cmdBox = $state(null);
  let cmdOverflows = $state(false);
  let diffBox = $state(null);
  let diffOverflows = $state(false);

  let currentId = $derived(current?.id ?? '');
  $effect(() => {
    const id = currentId;
    peek = false;
    armed = false;
    if (!id) return;
    const t = setTimeout(() => (armed = true), ARM_MS);
    return () => clearTimeout(t);
  });

  // Whether a box hides part of its content behind its own scrollbar.
  function watchOverflow(el, set) {
    if (!el) return;
    const check = () => set(el.scrollHeight > el.clientHeight + 1 || el.scrollWidth > el.clientWidth + 1);
    check();
    const ro = new ResizeObserver(check);
    ro.observe(el);
    return () => ro.disconnect();
  }
  $effect(() => watchOverflow(cmdBox, (v) => (cmdOverflows = v)));
  $effect(() => watchOverflow(diffBox, (v) => (diffOverflows = v)));

  async function answer(ok) {
    if (!armed) return;
    const req = current;
    queue = queue.slice(1);
    await api.resolveApproval(req.id, ok);
  }

  const toolLabel = {
    write_file: 'File write',
    run_shell: 'Shell command',
    create_note: 'New note',
    update_note: 'Note edit',
  };

  // MCP tools are named server__tool (see ToolCard); their description and
  // tool name are written by the server.
  let isMcp = $derived(!!current?.tool?.includes('__'));
  let chat = $derived(current ? chatStore.list.find((c) => c.id === current.chat_id) : null);
  let onScreen = $derived(!!current && app.view === 'chat' && chatStore.openId === current.chat_id);
  let command = $derived(current?.command ?? '');
  let cmdLines = $derived(command ? command.split('\n').length : 0);
  let lines = $derived(current?.diff ? diffLines(current.diff).map((l) => ({ ...l, shown: reveal(l.text) })) : []);
  let hidden = $derived(
    current ? [current.title, current.tool, current.path, current.command, current.diff, current.details].reduce((n, s) => n + countInvisible(s), 0) : 0,
  );

  function showChat() {
    openChat(current.chat_id);
    peek = true;
  }
</script>

{#snippet text(s)}{#each reveal(s).parts as p}{#if p.hidden}<span class="invis">{p.text}</span>{:else}{p.text}{/if}{/each}{/snippet}

{#if current && peek}
  <div class="peekbar row" role="status">
    <span class="grow">An approval is waiting{#if chat} for “{revealText(chat.title)}”{/if}. Nothing runs until you answer it.</span>
    <button class="primary small" onclick={() => (peek = false)}>Back to the request</button>
  </div>
{:else if current}
  <Modal title={revealText(current.title)} wide={!!current.diff || command.length > 400}>
    <div class="col">
      <div class="row">
        <span class="tag accent">{isMcp ? `MCP tool ${revealText(current.tool.split('__').slice(1).join('__'))} (server ${revealText(current.tool.split('__')[0])})` : (toolLabel[current.tool] ?? revealText(current.tool))}</span>
        {#if queue.length > 1}<span class="faint small">{queue.length - 1} more waiting</span>{/if}
      </div>
      <div class="chatline row" data-chat={current.chat_id}>
        <span class="grow">
          From chat
          {#if chat}<b>“{@render text(chat.title || 'Untitled')}”</b>{:else}<b>#{current.chat_id}</b> (not in the chat list){/if}
          {#if onScreen}<span class="faint">(the chat on screen)</span>{:else}<span class="warntext">(not the chat on screen)</span>{/if}
        </span>
        {#if chat}<button class="ghost small" onclick={showChat}>Show chat</button>{/if}
      </div>
      {#if hidden}
        <div class="hiddenwarn" role="alert">
          {hidden} invisible or look-alike character{hidden === 1 ? '' : 's'} (shown as ⟨U+…⟩). What runs may not be what it looks like — deny unless you expected them.
        </div>
      {/if}
      {#if current.path}
        <div><div class="section-title">{current.tool === 'web_fetch' || current.tool === 'fetch_url' ? 'Address' : 'Path'}</div><code class="path">{@render text(current.path)}</code></div>
      {/if}
      {#if current.command}
        <div>
          <div class="row cmdhead">
            <div class="section-title grow">{isMcp ? 'Arguments sent to the server' : 'Command (runs exactly as shown)'}</div>
            <span class="faint small cmdsize">{cmdLines} line{cmdLines === 1 ? '' : 's'} · {command.length} character{command.length === 1 ? '' : 's'}</span>
          </div>
          <pre class="cmd" bind:this={cmdBox}>{@render text(current.command)}</pre>
          {#if cmdOverflows}<div class="overflow">The command is longer than this box: scroll inside it to see the whole command before approving.</div>{/if}
        </div>
      {/if}
      {#if current.diff}
        <div>
          <div class="section-title">Changes</div>
          <div class="diff" bind:this={diffBox}>
            {#each lines as l}<div class={l.kind}>{#each l.shown.parts as p}{#if p.hidden}<span class="invis">{p.text}</span>{:else}{p.text}{/if}{/each}{#if !l.text}{' '}{/if}</div>{/each}
          </div>
          {#if diffOverflows}<div class="overflow">Scroll inside the changes to see all of them.</div>{/if}
        </div>
      {/if}
      {#if current.details}
        {#if isMcp}
          <div class="untrusted">
            <div class="section-title">Server's description (untrusted):</div>
            <div class="small details">{@render text(current.details)}</div>
          </div>
        {:else}
          <div class="faint small details">{@render text(current.details)}</div>
        {/if}
      {/if}
    </div>
    {#snippet actions()}
      <button class="danger" disabled={!armed} onclick={() => answer(false)}>Deny</button>
      <button class="primary" disabled={!armed} onclick={() => answer(true)}>Approve once</button>
    {/snippet}
  </Modal>
{/if}

<style>
  .details { white-space: pre-wrap; overflow-wrap: anywhere; }
  .path { display: block; padding: 6px 8px; background: var(--bg); border-radius: 6px; margin-top: 4px; white-space: pre-wrap; word-break: break-all; }
  .cmd { margin: 4px 0 0; padding: 10px; background: var(--bg-deep); border: 1px solid var(--line); border-radius: 6px; white-space: pre-wrap; word-break: break-all; max-height: 40vh; overflow: auto; }
  .cmdhead { align-items: baseline; }
  .diff { max-height: 52vh; margin-top: 4px; }
  /* Wrap instead of scrolling sideways: nothing may sit out of view to the right. */
  .diff div { white-space: pre-wrap; word-break: break-all; overflow-wrap: anywhere; }
  .invis { display: inline-block; padding: 0 3px; margin: 0 1px; border-radius: 4px; background: var(--bad-bg); color: var(--bad); border: 1px solid var(--bad-line); font-family: var(--mono); font-size: 11px; line-height: 1.4; white-space: nowrap; }
  .hiddenwarn { padding: 7px 10px; border-radius: 6px; background: var(--bad-bg); border: 1px solid var(--bad-line); color: #f9b4b1; font-size: 12.5px; }
  .overflow { margin-top: 4px; padding: 4px 8px; border-radius: 6px; background: var(--warn-bg); color: var(--warn); font-size: 12px; }
  .chatline { gap: 8px; font-size: 12.5px; color: var(--text-2); overflow-wrap: anywhere; }
  .warntext { color: var(--warn); }
  .untrusted { padding: 8px 10px; border: 1px dashed var(--warn-line); border-radius: 6px; background: var(--bg); color: var(--text-2); font-style: italic; }
  .untrusted .section-title { color: var(--warn); font-style: normal; margin-bottom: 4px; }
  .peekbar {
    position: fixed; bottom: 18px; left: 50%; transform: translateX(-50%); z-index: 55; gap: 12px; max-width: min(720px, 92vw);
    padding: 9px 12px 9px 16px; background: var(--bg-3); border: 1px solid var(--warn-line); border-radius: var(--radius-lg); box-shadow: var(--shadow); font-size: 13px;
  }
</style>
