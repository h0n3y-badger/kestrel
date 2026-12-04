<script>
  // llama.cpp runtime picker (like LM Studio's Runtime settings). The compute
  // backend, runtime and devices live in `s` and go through Save; installs and
  // removals act immediately. Backend: crates/kestrel-core/src/runtime.rs.
  import { onMount, untrack } from 'svelte';
  import { api, listen } from '../lib/api.js';
  import { app, refreshSettings, toast } from '../lib/state.svelte.js';
  import Modal from '../lib/Modal.svelte';
  import Icon from '../lib/Icon.svelte';

  /** `onremoved(patch)`: the backend already saved `patch` (e.g. runtime cleared). */
  let { s, onremoved = null } = $props();

  const KINDS = ['cuda', 'rocm', 'vulkan', 'sycl', 'openvino'];
  const LABELS = { cuda: 'CUDA', rocm: 'ROCm', vulkan: 'Vulkan', sycl: 'SYCL', openvino: 'OpenVINO', metal: 'Metal', cpu: 'CPU', custom: 'Chosen devices' };
  const SOURCES = { custom: 'custom path', local: 'local build', kestrel: 'installed by Kestrel', bundled: 'bundled', path: 'on PATH', ollama: "Ollama's copy" };
  const label = (k) => LABELS[k] ?? k.toUpperCase();
  const vram = (mib) => (mib / 1024).toFixed(1) + ' GB';
  // Runtimes are tens to hundreds of MB, so whole MB below 1 GB ("120 MB").
  const size = (n) => (n == null ? '–' : n >= 1e9 ? (n / 1e9).toFixed(2) + ' GB' : Math.round(n / 1e6) + ' MB');

  let view = $state(null); // {runtimes, selection, error, hardware}
  let loading = $state(false);
  let offers = $state(null);
  let offersError = $state('');
  let offersLoading = $state(false);
  let installs = $state({}); // variant -> runtime-install payload
  let del = $state(null); // Runtime to remove
  let removing = $state(false);
  let showCustom = $state(untrack(() => !!s.llama_server));

  let runtimes = $derived(view?.runtimes ?? []);
  let pinned = $derived(s.runtime ? runtimes.find((r) => r.id === s.runtime) : null);
  // Runtimes the compute choice is judged against: the pinned one, else all.
  let pool = $derived(pinned ? [pinned] : runtimes);
  let extraKinds = $derived([...new Set(runtimes.flatMap((r) => r.devices.map((d) => d.backend)))].filter((k) => !KINDS.includes(k)));
  let kinds = $derived([...KINDS, ...extraKinds]);
  let deviceRuntime = $derived(pinned ?? view?.selection?.runtime ?? runtimes.find((r) => r.devices.length) ?? null);
  // Choices not saved yet: `selection` describes the saved settings.
  let pending = $derived(
    !!app.settings && (s.runtime !== app.settings.runtime || s.compute !== app.settings.compute || JSON.stringify(s.devices) !== JSON.stringify(app.settings.devices) || s.llama_server !== app.settings.llama_server),
  );

  function available(kind) {
    return pool.some((r) => r.devices.some((d) => d.backend === kind));
  }

  function hint(kind) {
    if (pool.some((r) => r.backends.includes(kind))) return `${label(kind)} library present, but it found no device`;
    if (pinned) return `${pinned.label} has no ${label(kind)}; pick Auto or another runtime`;
    return `No runtime has ${label(kind)}; install one below`;
  }

  /** "CUDA on NVIDIA GeForce RTX 5070 Ti" / "CPU only". */
  function computeOn(compute, gpus = []) {
    if (!compute || compute === 'cpu' || !gpus?.length) return 'CPU only';
    return `${label(compute)} on ${[...new Set(gpus.map((d) => d.description))].join(' + ')}`;
  }

  function describe(sel) {
    return sel ? `${sel.runtime.label} · ${computeOn(sel.compute, sel.gpus)}` : '';
  }

  async function load(refresh = false) {
    loading = true;
    try {
      view = await api.runtimes(refresh);
    } catch (e) {
      toast(String(e));
    } finally {
      loading = false;
    }
  }

  async function loadOffers() {
    offersLoading = true;
    offersError = '';
    try {
      offers = await api.runtimeOffers();
    } catch (e) {
      offersError = String(e);
    } finally {
      offersLoading = false;
    }
  }

  async function refresh() {
    await load(true);
    await refreshSettings();
    if (offersError || !offers) loadOffers();
  }

  function setCompute(k) {
    s.compute = k;
    if (k === 'custom' && !s.devices.length && deviceRuntime) {
      // Start from what Auto would use.
      s.devices = (view?.selection?.gpus ?? []).map((d) => d.name);
    }
  }

  function toggleDevice(name, on) {
    s.devices = on ? [...s.devices.filter((d) => d !== name), name] : s.devices.filter((d) => d !== name);
  }

  async function install(variant) {
    installs[variant] = { variant, state: 'running', done: 0, total: offers?.find((o) => o.variant === variant)?.size ?? 0 };
    try {
      await api.installRuntime(variant);
    } catch (e) {
      installs[variant] = { variant, state: 'error', done: 0, total: 0, error: String(e) };
    }
  }

  async function doRemove() {
    removing = true;
    const r = del;
    try {
      const freed = await api.removeRuntime(r.id);
      toast(`Removed ${r.label}, freed ${size(freed)}.`);
      if (s.runtime === r.id) onremoved?.({ runtime: '' });
      del = null;
      await refreshSettings(); // the app.settings effect re-lists runtimes
      if (offers) loadOffers();
    } catch (e) {
      toast(String(e));
    } finally {
      removing = false;
    }
  }

  // Saved settings changed (Save, or a remove): re-ask what Auto picks.
  $effect(() => {
    app.settings;
    untrack(() => view && load());
  });

  onMount(() => {
    load();
    loadOffers();
    // Installs started before this page opened.
    api.runtimeInstalls().then((list) => {
      for (const d of list) if (!installs[d.variant]) installs[d.variant] = d;
    }).catch(() => {});
    const un = listen('runtime-install', (e) => {
      const d = e.payload;
      installs[d.variant] = d;
      if (d.state === 'done') {
        toast(`Installed llama.cpp ${d.variant}.`);
        refreshSettings(); // the app.settings effect re-lists runtimes
        loadOffers();
      } else if (d.state === 'error') {
        toast(`Install failed: ${d.error}`);
      }
    });
    return () => un.then((f) => f());
  });
</script>

<div class="rt col">
  <div class="row">
    <b class="grow">Runtime</b>
    <button class="ghost small row" onclick={refresh} disabled={loading} title="Look for runtimes again and re-probe their devices">
      <Icon name="refresh" size={13} />{loading ? 'Probing…' : 'Refresh'}
    </button>
  </div>

  {#if app.backend}
    <div class="status small">
      {#if app.backend.runtime_error}
        <div class="warn-box">{app.backend.runtime_error}</div>
      {:else if app.backend.runtime_label}
        <div>
          <span class="faint">Runtime:</span> {app.backend.runtime_label} <span class="faint mono">{app.backend.version}</span> · {computeOn(app.backend.compute, app.backend.devices)}
        </div>
        <div class="faint">
          Memory preview: {app.backend.fit_tool ? `llama.cpp's own dry run (${app.backend.fit_tool})` : "Kestrel's estimate (no llama-fit-params next to the server)"}
        </div>
      {/if}
      {#if app.backend.ollama_store}<div class="faint">Ollama store: <code>{app.backend.ollama_store}</code></div>{/if}
    </div>
  {/if}

  <div class="col tight">
    <span class="lbl">Compute backend</span>
    <div class="seg row">
      <button class:on={s.compute === 'auto' || !s.compute} onclick={() => setCompute('auto')}>Auto <span class="rec">recommended</span></button>
      {#each kinds as k}
        <button class:on={s.compute === k} disabled={view && !available(k) && s.compute !== k} title={view && !available(k) ? hint(k) : ''} onclick={() => setCompute(k)}>{label(k)}</button>
      {/each}
      <button class:on={s.compute === 'cpu'} onclick={() => setCompute('cpu')}>CPU only</button>
      <button class:on={s.compute === 'custom'} disabled={view && !runtimes.some((r) => r.devices.length)} onclick={() => setCompute('custom')}>Choose devices…</button>
    </div>
    {#if view}
      {@const missing = kinds.filter((k) => !available(k) && KINDS.includes(k))}
      {#if s.compute && !['auto', 'cpu', 'custom'].includes(s.compute) && !available(s.compute)}
        <span class="tag warn">{hint(s.compute)}</span>
      {:else if missing.length}
        <span class="faint small">Greyed out: {missing.map(label).join(', ')}: no installed runtime can use them here. {pinned ? 'Pick Auto or another runtime, or install one below.' : 'Install one below if you have that hardware.'}</span>
      {/if}
    {/if}
    {#if s.compute === 'custom'}
      <div class="devices col">
        {#if deviceRuntime?.devices.length}
          <span class="faint small">Devices of {deviceRuntime.label}:</span>
          {#each deviceRuntime.devices as d}
            <label class="chk">
              <input type="checkbox" checked={s.devices.includes(d.name)} onchange={(e) => toggleDevice(d.name, e.currentTarget.checked)} />
              <span class="tag">{d.name}</span> {d.description} <span class="faint">{vram(d.total_mib)}</span>
            </label>
          {/each}
          {#if !s.devices.length}<span class="tag warn">Pick at least one device</span>{/if}
          {#if new Set(deviceRuntime.devices.filter((d) => s.devices.includes(d.name)).map((d) => d.backend)).size > 1}
            <span class="faint small">Mixing backends (e.g. CUDA0 + Vulkan0 on the same card) counts that card twice; usually pick one kind.</span>
          {/if}
        {:else}
          <span class="faint small">This runtime found no GPU.</span>
        {/if}
      </div>
    {/if}
  </div>

  <div class="col tight">
    <span class="lbl">Runtime to use</span>
    {#if view?.error && view.error !== app.backend?.runtime_error}<div class="warn-box small">{view.error}</div>{/if}
    <div class="list col">
      <button class="opt" class:on={!s.runtime} onclick={() => (s.runtime = '')}>
        <span class="radio" class:on={!s.runtime}></span>
        <span class="col grow body">
          <span class="row"><b>Auto</b><span class="tag accent">recommended</span></span>
          <span class="faint small">
            {#if view?.auto}{app.settings?.runtime ? 'Would pick' : 'Currently picks'}: {describe(view.auto)}
            {:else if view}Nothing usable yet
            {:else}Looking for runtimes…{/if}
            {#if pending}<span class="tag warn">save to apply your changes</span>{/if}
          </span>
        </span>
      </button>
      {#each runtimes as r (r.id)}
        {@const inUse = view?.selection?.runtime.id === r.id}
        <div class="opt" class:on={s.runtime === r.id} role="button" tabindex="0" onclick={() => (s.runtime = r.id)} onkeydown={(e) => (e.key === 'Enter' || e.key === ' ') && (e.preventDefault(), (s.runtime = r.id))}>
          <span class="radio" class:on={s.runtime === r.id}></span>
          <span class="col grow body">
            <span class="row wrap">
              <b>{r.label}</b>
              {#if r.version}<span class="faint small mono">{r.version}</span>{/if}
              <span class="tag">{SOURCES[r.source] ?? r.source}</span>
              {#each r.backends as b}<span class="tag" class:accent={r.devices.some((d) => d.backend === b)}>{label(b)}</span>{/each}
              {#if inUse}<span class="tag ok">in use</span>{/if}
            </span>
            {#each r.devices as d}
              <span class="small dev"><span class="mono faint">{d.name}</span> {d.description} <span class="faint">· {vram(d.total_mib) + (d.free_mib ? ` (${vram(d.free_mib)} free)` : '')}</span></span>
            {:else}
              {#if !r.probe_error}<span class="faint small dev">No GPU found: CPU only</span>{/if}
            {/each}
            {#if r.probe_error}<span class="small bad">{r.probe_error}</span>{/if}
            <span class="faint small mono path" title={r.server}>{r.server}</span>
          </span>
          {#if r.source === 'kestrel'}
            <span class="col side">
              <span class="faint small">{size(r.size)}</span>
              <button class="danger small" onclick={(e) => (e.stopPropagation(), (del = r))}>Remove</button>
            </span>
          {/if}
        </div>
      {:else}
        {#if view}<div class="faint small empty">No llama-server found. Install one below; CPU and Vulkan work on any PC.</div>{/if}
      {/each}
    </div>
  </div>

  <div class="col tight">
    <div class="row">
      <span class="lbl grow">Get more runtimes <span class="faint">(official llama.cpp builds{offers?.[0] ? `, ${offers[0].tag}` : ''})</span></span>
      {#if offersError}<button class="ghost small" onclick={loadOffers} disabled={offersLoading}>Retry</button>{/if}
    </div>
    <span class="faint small">CPU and Vulkan work on any PC (Vulkan covers AMD, Intel and NVIDIA through the normal graphics driver). CUDA is fastest on NVIDIA.</span>
    {#if offersLoading && !offers}
      <span class="faint small">Asking GitHub for the newest builds…</span>
    {:else if offersError}
      <div class="warn-box small">Couldn't list builds from GitHub: {offersError}. Check the connection (or proxy) and retry; installed runtimes keep working.</div>
    {/if}
    {#if offers}
      <div class="list col">
        {#each offers as o (o.variant)}
          {@const job = installs[o.variant]}
          <div class="offer row">
            <span class="col grow body">
              <span class="row wrap">
                <b>{o.label}</b>
                <span class="faint small">{size(o.size)}</span>
                {#if o.recommended}<span class="tag ok">Recommended for this PC</span>{/if}
                {#if o.installed}<span class="tag">installed</span>{/if}
              </span>
              {#if o.note}<span class="faint small">{o.note}</span>{/if}
              {#if job?.state === 'running'}
                <span class="row prog">
                  <span class="bar grow"><span style="width: {job.total ? (100 * job.done) / job.total : 0}%"></span></span>
                  <span class="faint small">{size(job.done)} / {size(job.total || o.size)}</span>
                </span>
              {:else if job?.state === 'error'}
                <span class="small bad">{job.error}</span>
              {:else if job?.state === 'cancelled'}
                <span class="faint small">Cancelled.</span>
              {/if}
            </span>
            {#if job?.state === 'running'}
              <button class="small" onclick={() => api.cancelRuntimeInstall(o.variant)}>Cancel</button>
            {:else if !o.installed}
              <button class="small row" class:primary={o.recommended} onclick={() => install(o.variant)}><Icon name="download" size={13} />Install</button>
            {/if}
          </div>
        {/each}
      </div>
    {/if}
  </div>

  {#if view?.hardware}
    {@const hw = view.hardware}
    <span class="faint small">
      This PC: {[hw.nvidia && `NVIDIA GPU${hw.nvidia_driver ? ` (driver ${hw.nvidia_driver})` : ''}`, hw.amd && 'AMD GPU', hw.intel && 'Intel GPU'].filter(Boolean).join(', ') || 'no GPU found'}
    </span>
  {/if}

  <details bind:open={showCustom}>
    <summary class="small">Advanced: custom llama-server path</summary>
    <label class="field">
      llama-server binary (wins under Auto when set)
      <input class="mono" bind:value={s.llama_server} placeholder="/path/to/llama-server (empty = pick from the runtimes above)" />
    </label>
  </details>
</div>

{#if del}
  <Modal title="Remove {del.label}?" onclose={() => (del = null)}>
    <div class="col">
      <div class="row big"><span class="grow">Size on disk</span><b>{size(del.size)}</b></div>
      <div class="row big"><span class="grow">Space freed by removing</span><b class="freed">{size(del.size)}</b></div>
      <p class="faint small mono">{del.managed_dir ?? del.server}</p>
      {#if view?.selection?.runtime.id === del.id}<p class="faint small">Models running on it are unloaded first; the next load picks another runtime.</p>{/if}
      {#if s.runtime === del.id}<p class="faint small">It's your selected runtime, so the choice goes back to Auto.</p>{/if}
    </div>
    {#snippet actions()}
      <button onclick={() => (del = null)}>Cancel</button>
      <button class="danger" onclick={doRemove} disabled={removing}>{removing ? 'Removing…' : `Remove and free ${size(del.size)}`}</button>
    {/snippet}
  </Modal>
{/if}

<style>
  .rt { gap: 14px; }
  .tight { gap: 6px; }
  .lbl { font-size: 13px; color: var(--text-2); }
  .status { line-height: 1.8; color: var(--text-2); }
  .status code { padding: 1px 5px; background: var(--bg); border-radius: 5px; }
  .warn-box { background: var(--warn-bg); border: 1px solid var(--warn-line); color: var(--warn); border-radius: var(--radius); padding: 6px 10px; line-height: 1.5; }
  .seg { gap: 0; border: 1px solid var(--line-2); border-radius: 6px; overflow: hidden; align-self: flex-start; flex-wrap: wrap; }
  .seg button { border: none; border-radius: 0; background: var(--bg); border-right: 1px solid var(--line); }
  .seg button:last-child { border-right: none; }
  .seg button.on { background: var(--accent); color: var(--accent-ink); font-weight: 600; }
  .seg .rec { font-size: 10.5px; opacity: .75; font-weight: 500; }
  .devices { padding: 8px 10px; background: var(--bg); border: 1px solid var(--line); border-radius: var(--radius); gap: 6px; }
  label.chk { display: flex; flex-direction: row; align-items: center; gap: 7px; font-size: 13px; }
  .list { gap: 0; border: 1px solid var(--line-2); border-radius: var(--radius); overflow: hidden; }
  .opt, .offer { display: flex; align-items: flex-start; gap: 10px; padding: 9px 12px; text-align: left; background: var(--bg); border: none; border-bottom: 1px solid var(--line); border-radius: 0; color: var(--text); cursor: pointer; font-size: 13px; }
  .offer { cursor: default; align-items: center; }
  .opt:last-child, .offer:last-child { border-bottom: none; }
  .opt:hover { background: var(--bg-3); }
  .opt.on { background: var(--accent-bg); }
  .body { gap: 3px; }
  .wrap { flex-wrap: wrap; gap: 4px 8px; }
  .radio { flex: none; width: 14px; height: 14px; margin-top: 2px; border-radius: 50%; border: 1.5px solid var(--line-3); }
  .radio.on { border-color: var(--accent); background: radial-gradient(var(--accent) 0 3.5px, transparent 4.5px); }
  .dev { color: var(--text-2); }
  .path { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-size: 11px; }
  .bad { color: var(--bad); }
  .side { align-items: flex-end; gap: 4px; flex: none; }
  .empty { padding: 10px 12px; }
  .prog { gap: 10px; margin-top: 2px; }
  .bar { height: 6px; background: var(--bg-4); border-radius: 3px; overflow: hidden; display: block; }
  .bar span { display: block; height: 100%; background: var(--accent); transition: width .15s; }
  details summary { cursor: pointer; color: var(--text-2); }
  .field { display: flex; flex-direction: column; gap: 4px; font-size: 13px; margin-top: 8px; }
  .big { font-size: 14px; }
  .freed { color: var(--ok); }
  button.row { display: inline-flex; gap: 5px; }
</style>
