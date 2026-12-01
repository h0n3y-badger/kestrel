<script>
  // One approval at a time, answered individually. Deliberately no "approve all".
  import Modal from './Modal.svelte';
  import { api } from './api.js';
  import { diffLines } from './markdown.js';

  let { queue = $bindable([]) } = $props();
  let current = $derived(queue[0]);

  async function answer(ok) {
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
</script>

{#if current}
  <Modal title={current.title} wide={!!current.diff}>
    <div class="col">
      <div class="row">
        <span class="tag accent">{toolLabel[current.tool] ?? current.tool}</span>
        {#if queue.length > 1}<span class="faint small">{queue.length - 1} more waiting</span>{/if}
      </div>
      {#if current.path}
        <div><div class="section-title">Path</div><code class="path">{current.path}</code></div>
      {/if}
      {#if current.command}
        <div>
          <div class="section-title">Command (runs exactly as shown)</div>
          <pre class="cmd">{current.command}</pre>
        </div>
      {/if}
      {#if current.diff}
        <div>
          <div class="section-title">Changes</div>
          <div class="diff">
            {#each diffLines(current.diff) as l}<div class={l.kind}>{l.text || ' '}</div>{/each}
          </div>
        </div>
      {/if}
      <div class="faint small">{current.details}</div>
    </div>
    {#snippet actions()}
      <button class="danger" onclick={() => answer(false)}>Deny</button>
      <button class="primary" onclick={() => answer(true)}>Approve once</button>
    {/snippet}
  </Modal>
{/if}

<style>
  .path { display: block; padding: 6px 8px; background: var(--bg); border-radius: 6px; margin-top: 4px; word-break: break-all; }
  .cmd { margin: 4px 0 0; padding: 10px; background: var(--bg-deep); border: 1px solid var(--line); border-radius: 6px; white-space: pre-wrap; word-break: break-all; }
  .diff { max-height: 52vh; margin-top: 4px; }
</style>
