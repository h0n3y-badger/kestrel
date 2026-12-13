<script>
  import { onMount } from 'svelte';
  import { api, listen } from '../lib/api.js';
  import { app, refreshModels, toast, isLlama, isOllama } from '../lib/state.svelte.js';
  import { gb, bytes, rate, duration } from '../lib/format.js';
  import HfTokenCard from './HfTokenCard.svelte';

  let source = $state('ollama'); // ollama | hf
  let query = $state('');
  let results = $state([]);
  let searching = $state(false);
  let picked = $state(null); // library model name or hf repo id
  let variants = $state([]); // [{name, size, note}]
  let variantsLoading = $state(false);
  let mmproj = $state([]);
  let downloads = $state({});
  let error = $state('');

  let gpuTotal = $derived(app.snapshot?.gpus?.[0]?.total ?? 0);
  let ramTotal = $derived(app.snapshot?.ram?.total ?? 0);
  let installed = $derived(new Set(app.models.map((m) => m.name)));
  // Ollama names (qwen3:8b), Ollama-store ids (ollama/qwen3:8b), or a finished
  // direct download of this exact name.
  function isInstalled(name) {
    return installed.has(name) || installed.has(name + ':latest') || installed.has('ollama/' + name) || (downloads[name]?.state === 'done' && installed.has(downloads[name]?.model_id));
  }

  // Rough fit at a 4k–8k context: weights + ~0.6 GB KV/compute + runtime, vs VRAM
  // minus the headroom from Settings. The Models view gives the exact estimate.
  function fit(size) {
    if (!gpuTotal || !size) return null;
    const headroom = (app.settings?.vram_headroom_mib ?? 1024) * 1048576 + 0.4e9;
    const need = size + 0.6e9;
    if (need <= gpuTotal - headroom) return ['ok', 'fits on the GPU'];
    if (size <= gpuTotal + ramTotal * 0.6) return ['warn', 'GPU + RAM (auto-balanced)'];
    return ['bad', 'too big for this PC'];
  }

  async function search() {
    error = '';
    searching = true;
    picked = null;
    variants = [];
    try {
      results = source === 'ollama' ? await api.searchLibrary(query) : await api.searchHf(query);
    } catch (e) {
      error = String(e);
      results = [];
    } finally {
      searching = false;
    }
  }

  async function pick(name) {
    picked = name;
    variants = [];
    mmproj = [];
    variantsLoading = true;
    try {
      if (source === 'ollama') {
        const tags = await api.libraryTags(name);
        variants = tags.map((t) => ({ name: t.name, size: t.size_bytes, note: `${t.context} context${t.latest ? ' · latest' : ''}` }));
      } else {
        const q = await api.hfQuants(name);
        mmproj = q.mmproj;
        variants = q.quants.map((x) => ({ name: x.pull_name, size: x.size, note: `${x.quant}${x.files.length > 1 ? ` · ${x.files.length} parts` : ''}` }));
      }
    } catch (e) {
      error = String(e);
    } finally {
      variantsLoading = false;
    }
  }

  async function download(name) {
    await api.startDownload(name);
  }

  onMount(() => {
    api.downloads().then((list) => {
      for (const d of list) downloads[d.name] = d;
    });
    const un = listen('download', (e) => {
      const d = e.payload;
      const wasDone = downloads[d.name]?.state === 'done';
      downloads[d.name] = d;
      if (d.state === 'done' && !wasDone) {
        toast(`Downloaded ${d.name}`);
        refreshModels();
      }
      if (d.state === 'failed') toast(`Download failed: ${d.error}`);
    });
    return () => un.then((f) => f());
  });
</script>

<div class="get col">
  <div class="searchbar row">
    <div class="src row">
      <button class:on={source === 'ollama'} onclick={() => ((source = 'ollama'), (results = []), (picked = null))}>Ollama library</button>
      <button class:on={source === 'hf'} onclick={() => ((source = 'hf'), (results = []), (picked = null))}>Hugging Face GGUF</button>
    </div>
    <input class="grow" placeholder={source === 'ollama' ? 'Search models, e.g. qwen3, gemma, coder' : 'Search GGUF repos, e.g. Qwen3 8B'} bind:value={query} onkeydown={(e) => e.key === 'Enter' && search()} />
    <button class="primary" onclick={search} disabled={searching}>{searching ? 'Searching…' : 'Search'}</button>
  </div>
  {#if source === 'hf' && !isOllama()}<HfTokenCard compact />{/if}
  {#if error}<div class="error-box">{error}</div>{/if}

  <div class="panes row grow">
    <div class="results scroll">
      {#each results as r}
        {@const id = source === 'ollama' ? r.name : r.id}
        <button class="res" class:active={picked === id} onclick={() => pick(id)}>
          <div class="row"><b class="grow">{id}</b>
            {#if source === 'ollama'}{#each r.capabilities as c}<span class="tag {c === 'thinking' ? 'think' : c === 'tools' ? 'accent' : ''}">{c}</span>{/each}{/if}
          </div>
          {#if source === 'ollama'}
            <div class="muted small desc">{r.description}</div>
            <div class="faint small">{r.sizes.join(' · ')}{r.pulls ? ` · ${r.pulls} pulls` : ''}</div>
          {:else}
            <div class="faint small">{r.downloads.toLocaleString()} downloads · {r.likes} likes</div>
          {/if}
        </button>
      {:else}
        <p class="faint pad">{searching ? '' : 'Search to find models.'}</p>
      {/each}
    </div>

    <div class="variants scroll grow">
      {#if picked}
        <h3>{picked}</h3>
        {#if variantsLoading}<p class="faint">Loading…</p>{/if}
        {#if mmproj.length}<p class="faint small">Includes a vision projector ({mmproj.length} file); it is downloaded with the model.</p>{/if}
        <table>
          <tbody>
            {#each variants as v}
              {@const f = fit(v.size)}
              {@const d = downloads[v.name]}
              <tr>
                <td class="mono">{v.name}</td>
                <td class="faint small">{v.note}</td>
                <td class="num">{gb(v.size)}</td>
                <td>{#if f}<span class="tag {f[0]}">{f[1]}</span>{/if}</td>
                <td class="act">
                  {#if isInstalled(v.name)}<span class="tag ok">installed</span>
                  {:else if d?.state === 'running'}<span class="faint small">downloading…</span>
                  {:else}<button class="small" onclick={() => download(v.name)}>{d?.state === 'paused' ? 'Resume' : 'Download'}</button>{/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      {:else}
        <p class="faint pad">Pick a result to see its sizes and quantizations. Badges compare each size with your {gb(gpuTotal, 0)} of VRAM.</p>
      {/if}
    </div>
  </div>

  {#if Object.keys(downloads).length}
    <div class="dl card">
      <div class="section-title">Downloads <span class="faint">({!isOllama() ? 'direct, 8 parallel streams per file, sha256-checked' : '16 parallel streams per file via Ollama'}; pausing keeps what is downloaded)</span></div>
      {#each Object.values(downloads) as d (d.name)}
        {@const p = d.total ? (d.completed / d.total) * 100 : 0}
        <div class="drow row">
          <span class="mono name">{d.name}</span>
          <span class="bar grow"><span class="fill" class:done={d.state === 'done'} style="width:{d.state === 'done' ? 100 : p}%"></span></span>
          <span class="num small">{d.state === 'done' ? 'done' : `${bytes(d.completed)} / ${bytes(d.total)}`}</span>
          <span class="num small">{d.state === 'running' ? rate(d.speed) : ''}</span>
          <span class="num small faint">{d.state === 'running' && d.eta_secs != null ? duration(d.eta_secs) + ' left' : d.state === 'running' ? d.status : d.state}</span>
          {#if d.state === 'running'}<button class="small" onclick={() => api.pauseDownload(d.name)}>Pause</button>
          {:else if d.state === 'paused' || d.state === 'failed'}<button class="small" onclick={() => download(d.name)}>Resume</button>{/if}
          {#if d.state !== 'running'}<button class="ghost small" onclick={async () => { await api.forgetDownload(d.name); delete downloads[d.name]; }}>✕</button>{/if}
        </div>
        {#if d.error}<div class="faint small err">{d.error}</div>{/if}
      {/each}
    </div>
  {/if}
</div>

<style>
  .get { height: 100%; padding: 14px 18px; gap: 10px; }
  .searchbar { gap: 10px; }
  .src { gap: 0; border: 1px solid var(--line); border-radius: 6px; overflow: hidden; }
  .src button { border: none; border-radius: 0; background: var(--bg); }
  .src button.on { background: var(--bg-4); }
  .panes { align-items: stretch; min-height: 0; gap: 14px; }
  .results { width: 420px; flex: none; }
  .res { display: block; width: 100%; text-align: left; background: none; border: 1px solid transparent; padding: 9px 10px; margin-bottom: 2px; }
  .res.active { background: var(--bg-3); border-color: var(--line); }
  .desc { margin: 2px 0; display: -webkit-box; -webkit-line-clamp: 2; line-clamp: 2; -webkit-box-orient: vertical; overflow: hidden; }
  .variants h3 { margin: 4px 0 10px; }
  table { border-collapse: collapse; width: 100%; }
  td { padding: 6px 8px; border-bottom: 1px solid var(--line); }
  .num { text-align: right; font-variant-numeric: tabular-nums; white-space: nowrap; }
  .act { text-align: right; }
  .pad { padding: 10px; }
  .dl { padding: 10px 14px; max-height: 32%; overflow: auto; flex: none; }
  .drow { gap: 12px; padding: 4px 0; }
  .name { width: 320px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .bar { height: 8px; background: var(--bg-4); border-radius: 4px; overflow: hidden; }
  .fill { display: block; height: 100%; background: var(--accent); transition: width .3s; }
  .fill.done { background: var(--ok); }
  .err { color: var(--bad); }
</style>
