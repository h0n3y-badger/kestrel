<script>
  // Settings → Web search: the built-in kestrel-search engine behind web_search / web_fetch.
  import { onMount } from 'svelte';
  import { api } from '../lib/api.js';
  import { toast } from '../lib/state.svelte.js';

  let { s } = $props();

  const ENGINES = [
    ['ddg', 'DuckDuckGo Lite', 'good general results; shows a bot check after rapid searches'],
    ['bing', 'Bing', 'fast, broad'],
    ['wikipedia', 'Wikipedia', 'a few encyclopedia hits (API)'],
    ['mojeek', 'Mojeek', 'independent index; captchas some IPs'],
    ['marginalia', 'Marginalia', 'small/indie web; slow'],
  ];
  const PROXIES = [
    ['', 'No proxy'],
    ['socks5h://127.0.0.1:9050', 'Tor (tor daemon, port 9050)'],
    ['socks5h://127.0.0.1:9150', 'Tor Browser (port 9150)'],
    ['http://127.0.0.1:4444', 'I2P outproxy (i2pd HTTP proxy, port 4444)'],
    ['socks5h://127.0.0.1:1080', 'SOCKS5 on port 1080 (ssh -D, VPN apps)'],
    ['custom', 'Custom…'],
  ];

  let preset = $state(PROXIES.some(([v]) => v === s.web.proxy) ? s.web.proxy : 'custom');
  let testing = $state(false);
  let proxyResult = $state('');
  let benched = $state([]);
  let binary = $state(null);

  function pick(v) {
    preset = v;
    proxyResult = '';
    if (v !== 'custom') s.web.proxy = v;
    // The Tor presets tick "this proxy is Tor"; any other preset clears it.
    if (v !== 'custom') s.web.tor = v.endsWith(':9050') || v.endsWith(':9150');
  }

  function toggle(id, on) {
    s.web.engines = on ? [...s.web.engines.filter((e) => e !== id), id] : s.web.engines.filter((e) => e !== id);
  }

  async function test() {
    testing = true;
    proxyResult = '';
    try {
      const r = await api.webTestProxy(s.web.proxy);
      proxyResult = `✓ reached wikipedia.org through ${s.web.proxy || 'a direct connection'}: HTTP ${r.status} in ${r.ms} ms`;
    } catch (e) {
      proxyResult = `✗ ${e}`;
    }
    testing = false;
  }

  async function refreshBenched() {
    try { benched = (await api.webStatus()).benched; } catch { benched = []; }
  }

  async function unbench(e) {
    await api.webUnbench(e);
    await refreshBenched();
    toast(e ? `${e} will be tried again.` : 'All engines will be tried again.');
  }

  function copy(t) {
    navigator.clipboard?.writeText(t);
    toast('Copied.');
  }

  // Kestrel picks circuits by SOCKS user name, so it needs a plain socks5(h) URL.
  let torSocks = $derived(/^socks5h?:\/\/[^@/]+$/i.test((s.web.proxy ?? '').trim().replace(/\/$/, '')));
  let torOn = $derived(!!s.web.proxy && !!s.web.tor && torSocks);

  let bin = $derived(binary ?? '~/.local/bin/kestrel-search');
  let claudeCmd = $derived(`claude mcp add kestrel-search -- ${bin} mcp`);
  let jsonCfg = $derived(JSON.stringify({ mcpServers: { 'kestrel-search': { command: bin, args: ['mcp'] } } }, null, 2));

  onMount(() => {
    refreshBenched();
    api.webMcpBinary().then((b) => (binary = b));
  });
</script>

<div class="card pad col">
  <div class="row"><div class="section-title grow">Web search (built in)</div>
    <label class="chk"><input type="checkbox" bind:checked={s.tools_web} /> Let models search the web and read pages</label>
  </div>
  <span class="faint small">Kestrel's own metasearch engine runs inside the app: no SearXNG, no extra service. Models get <code>web_search</code> and <code>web_fetch</code>.</span>

  <div class="sub col">
    <b>Engines</b>
    <div class="col engines">
      {#each ENGINES as [id, name, note]}
        <label class="chk"><input type="checkbox" checked={s.web.engines.includes(id)} onchange={(e) => toggle(id, e.target.checked)} /> {name} <span class="faint small">— {note}</span></label>
      {/each}
    </div>
    {#if benched.length}
      <div class="row wrap">
        {#each benched as [e, secs]}
          <span class="tag warn">{e}: captcha / rate limit, skipped for {Math.ceil(secs / 60)} more min</span>
          <button class="ghost small" onclick={() => unbench(e)}>Retry now</button>
        {/each}
      </div>
    {/if}
  </div>

  <div class="sub col">
    <b>Proxy</b>
    <span class="faint small">All search and page requests go through it. Use <code>socks5h://</code> so names are resolved by the proxy too.</span>
    <div class="row wrap">
      <select value={preset} onchange={(e) => pick(e.target.value)}>
        {#each PROXIES as [v, label]}<option value={v}>{label}</option>{/each}
      </select>
      {#if preset === 'custom'}
        <input class="mono grow" bind:value={s.web.proxy} placeholder="socks5h://host:port  or  http://user:pass@host:port" />
      {/if}
      <button onclick={test} disabled={testing}>{testing ? 'Testing…' : 'Test'}</button>
    </div>
    <label class="chk" class:off={!s.web.proxy}><input type="checkbox" bind:checked={s.web.tor} disabled={!s.web.proxy} /> This proxy is Tor</label>
    <label class="chk indent" class:off={!torOn}><input type="checkbox" bind:checked={s.web.tor_new_circuit} disabled={!torOn} /> New Tor circuit when an engine shows a captcha <span class="faint small">— switch exit and ask that engine once more before skipping it</span></label>
    {#if s.web.tor && s.web.proxy && !torSocks}<span class="tag warn">Circuits can only be picked through a SOCKS5 Tor port without a user name (socks5h://host:port), not an HTTP proxy.</span>{/if}
    {#if proxyResult}<span class="small" class:bad={proxyResult.startsWith('✗')}>{proxyResult}</span>{/if}
    {#if s.web.proxy}<span class="faint small">Over Tor or I2P expect slower searches, and more captchas from some engines. Raise the engine timeout if results come back empty.</span>{/if}
  </div>

  <div class="sub col">
    <b>Reading pages (web_fetch)</b>
    <label>Ask before opening a URL
      <select bind:value={s.web_fetch_approval}>
        <option value="unlisted">only when it wasn't in a search result or your message (recommended)</option>
        <option value="always">always</option>
        <option value="never">never</option>
      </select>
    </label>
    <label class="chk"><input type="checkbox" bind:checked={s.web.allow_private_fetch} /> Allow local and private addresses (localhost, LAN, Tailscale, Yggdrasil)</label>
    {#if s.web.allow_private_fetch}<span class="tag warn">A web page could then get the model to open your router's or other machines' pages.</span>{/if}
  </div>

  <div class="sub grid3">
    <label>Results per search <input type="number" min="1" max="30" bind:value={s.web.max_results} /></label>
    <label>Safe search
      <select bind:value={s.web.safesearch}><option value={0}>off</option><option value={1}>moderate</option><option value={2}>strict</option></select>
    </label>
    <label>Language / region <input bind:value={s.web.language} placeholder="en-US" /></label>
    <label>Engine timeout (ms) <input type="number" min="500" step="250" bind:value={s.web.timeout_ms} /></label>
    <label>Wait for slower engines (ms) <input type="number" min="0" step="100" bind:value={s.web.grace_ms} /></label>
    <label>Page text per call (chars) <input type="number" min="1000" step="1000" bind:value={s.web.fetch_max_chars} /></label>
    <label>Skip a blocked engine for (s) <input type="number" min="0" step="60" bind:value={s.web.bench_secs} /></label>
    <label>Cache results for (s) <input type="number" min="0" step="60" bind:value={s.web.cache_ttl_secs} /></label>
  </div>
</div>

<div class="card pad col">
  <div class="section-title">Use Kestrel's search in other apps</div>
  <span class="faint small">The same engine ships as a standalone MCP server: <code>kestrel-search mcp</code>. {#if !binary}(Not installed yet: run <code>packaging/install-kestrel-search.sh</code>.){/if}
    <code>kestrel-search serve</code> also answers SearXNG-style <code>/search?q=…&amp;format=json</code> on 127.0.0.1:8484.</span>
  <div class="row"><code class="grow mono">{claudeCmd}</code><button class="ghost small" onclick={() => copy(claudeCmd)}>Copy</button></div>
  <div class="row"><pre class="grow mono">{jsonCfg}</pre><button class="ghost small" onclick={() => copy(jsonCfg)}>Copy</button></div>
</div>

<style>
  .pad { padding: 14px 16px; gap: 10px; }
  .sub { border-top: 1px solid var(--line); padding-top: 10px; gap: 6px; }
  .grid3 { display: grid; grid-template-columns: repeat(3, 1fr); gap: 10px 22px; }
  label { display: flex; flex-direction: column; gap: 4px; font-size: 13px; }
  label.chk { flex-direction: row; align-items: center; gap: 7px; }
  label.chk.off { opacity: .45; }
  label.indent { margin-left: 22px; }
  .engines { gap: 4px; }
  .wrap { flex-wrap: wrap; gap: 6px 12px; }
  code, pre { padding: 4px 8px; background: var(--bg); border-radius: 5px; margin: 0; }
  pre { white-space: pre-wrap; font-size: 12px; }
  .bad { color: var(--bad, #e66); }
</style>
