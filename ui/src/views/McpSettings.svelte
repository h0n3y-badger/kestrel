<script>
  // Settings → MCP servers: tools from other programs, offered to the model as
  // <server>__<tool>. Stdio servers are started by Kestrel; HTTP ones are reached
  // at their URL (Streamable HTTP).
  import { onMount } from 'svelte';
  import { api } from '../lib/api.js';
  import { toast } from '../lib/state.svelte.js';

  let { s } = $props();

  let status = $state({});
  let tests = $state({});
  let busy = $state({});
  let importText = $state('');
  let showImport = $state(false);
  let binary = $state(null);

  const PRESETS = [
    { label: 'Custom (command)', make: () => ({ name: 'my-server', transport: 'stdio' }) },
    { label: 'Custom (HTTP URL)', make: () => ({ name: 'my-http', transport: 'http', url: 'http://127.0.0.1:8000/mcp' }) },
    { label: 'Filesystem (npx)', make: () => ({ name: 'files', command: 'npx', args: ['-y', '@modelcontextprotocol/server-filesystem', '~/Projects'], approval: 'read_only' }) },
    { label: 'Git (uvx)', make: () => ({ name: 'git', command: 'uvx', args: ['mcp-server-git'], approval: 'read_only' }) },
    { label: 'Time (uvx)', make: () => ({ name: 'time', command: 'uvx', args: ['mcp-server-time'], approval: 'auto' }) },
    {
      label: 'kestrel-search (same as built-in web search)',
      make: () => ({ name: 'kestrel-search', command: binary ?? '~/.local/bin/kestrel-search', args: ['mcp'], approval: 'read_only' }),
    },
  ];

  function blank(p) {
    return { name: '', enabled: true, transport: 'stdio', command: '', args: [], env: {}, cwd: '', url: '', headers: {}, approval: 'ask', disabled_tools: [], ...p };
  }

  function uniqueName(n) {
    let name = n, i = 2;
    while (s.mcp_servers.some((x) => x.name === name)) name = `${n}-${i++}`;
    return name;
  }

  function add(i) {
    const srv = blank(PRESETS[i].make());
    srv.name = uniqueName(srv.name);
    s.mcp_servers = [...s.mcp_servers, srv];
  }

  function remove(i) {
    s.mcp_servers = s.mcp_servers.filter((_, j) => j !== i);
  }

  // args: shell-like split, with "double" or 'single' quotes
  function splitArgs(t) {
    const out = [];
    const re = /"((?:[^"\\]|\\.)*)"|'([^']*)'|(\S+)/g;
    let m;
    while ((m = re.exec(t))) out.push(m[1] !== undefined ? m[1].replace(/\\(.)/g, '$1') : m[2] ?? m[3]);
    return out;
  }
  const joinArgs = (a) => a.map((x) => (/[\s"']/.test(x) || x === '' ? JSON.stringify(x) : x)).join(' ');
  const kvText = (o, sep) => Object.entries(o ?? {}).map(([k, v]) => `${k}${sep}${v}`).join('\n');
  function parseKv(t, sep) {
    const o = {};
    for (const line of t.split('\n')) {
      const i = line.indexOf(sep);
      if (i > 0) o[line.slice(0, i).trim()] = line.slice(i + sep.length).trim();
    }
    return o;
  }

  // Claude Desktop / Cursor / VS Code style: {"mcpServers": {name: {command, args, env} | {url, headers}}}
  function doImport() {
    try {
      const j = JSON.parse(importText);
      const map = j.mcpServers ?? j.servers ?? j;
      let n = 0;
      for (const [name, c] of Object.entries(map)) {
        const http = !!(c.url ?? c.serverUrl);
        const srv = blank({
          name: uniqueName(name.replace(/[^A-Za-z0-9_-]/g, '-').replace(/_{2,}/g, '_').slice(0, 32)),
          transport: http ? 'http' : 'stdio',
          command: c.command ?? '',
          args: c.args ?? [],
          env: c.env ?? {},
          cwd: c.cwd ?? '',
          url: c.url ?? c.serverUrl ?? '',
          headers: c.headers ?? {},
        });
        s.mcp_servers = [...s.mcp_servers, srv];
        n++;
      }
      toast(`Imported ${n} server${n === 1 ? '' : 's'}. Save to use them.`);
      importText = '';
      showImport = false;
    } catch (e) {
      toast(`Couldn't read that JSON: ${e.message ?? e}`);
    }
  }

  async function test(srv) {
    busy[srv.name] = true;
    try {
      tests[srv.name] = { ok: true, ...(await api.mcpTest($state.snapshot(srv))) };
    } catch (e) {
      tests[srv.name] = { ok: false, error: String(e) };
    }
    busy[srv.name] = false;
  }

  async function refresh(connect = false) {
    try {
      const list = await api.mcpStatus(connect);
      status = Object.fromEntries(list.map((x) => [x.name, x]));
    } catch (e) {
      toast(String(e));
    }
  }

  async function reconnect(name) {
    await api.mcpReconnect(name);
    await refresh(true);
  }

  function toolsOf(srv) {
    return tests[srv.name]?.tools ?? status[srv.name]?.tools ?? [];
  }

  function toggleTool(srv, tool, on) {
    srv.disabled_tools = on ? srv.disabled_tools.filter((t) => t !== tool) : [...srv.disabled_tools, tool];
  }

  onMount(() => {
    refresh(false);
    api.webMcpBinary().then((b) => (binary = b));
  });
</script>

<div class="card pad col">
  <div class="row">
    <div class="section-title grow">MCP servers</div>
    <button class="ghost small" onclick={() => (showImport = !showImport)}>Import JSON…</button>
    <button class="ghost small" onclick={() => refresh(true)}>Connect saved servers</button>
    <select onchange={(e) => { if (e.target.value !== '') add(+e.target.value); e.target.value = ''; }}>
      <option value="">Add server…</option>
      {#each PRESETS as p, i}<option value={i}>{p.label}</option>{/each}
    </select>
  </div>
  <span class="faint small">
    Their tools are offered to tool-capable models as <code>server__tool</code>. Command servers run as your user, outside Kestrel's shell sandbox;
    add only ones you trust. Save before a chat can use changes.
  </span>
  {#if showImport}
    <div class="sub col">
      <span class="faint small">Paste an <code>mcpServers</code> block from Claude Desktop, Cursor, VS Code or a server's README.</span>
      <textarea rows="7" class="mono" bind:value={importText} placeholder={'{\n  "mcpServers": {\n    "files": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "~/Projects"] }\n  }\n}'}></textarea>
      <div class="row"><div class="grow"></div><button onclick={doImport} disabled={!importText.trim()}>Import</button></div>
    </div>
  {/if}
</div>

{#each s.mcp_servers as srv, i (i)}
  {@const st = status[srv.name]}
  {@const t = tests[srv.name]}
  <div class="card pad col">
    <div class="row">
      <label class="chk"><input type="checkbox" bind:checked={srv.enabled} /></label>
      <input class="name mono" bind:value={srv.name} title="name: letters, digits, - and _" />
      <div class="seg row">
        <button class:on={srv.transport !== 'http'} onclick={() => (srv.transport = 'stdio')}>Command</button>
        <button class:on={srv.transport === 'http'} onclick={() => (srv.transport = 'http')}>HTTP</button>
      </div>
      <div class="grow"></div>
      {#if st?.connected}<span class="tag ok">connected · {st.tools.length} tools</span>
      {:else if st?.error}<span class="tag bad">failed</span>
      {:else if !srv.enabled}<span class="tag">off</span>{/if}
      <button class="small" onclick={() => test(srv)} disabled={busy[srv.name]}>{busy[srv.name] ? 'Testing…' : 'Test'}</button>
      {#if st}<button class="ghost small" onclick={() => reconnect(srv.name)}>Reconnect</button>{/if}
      <button class="ghost small" onclick={() => remove(i)}>Remove</button>
    </div>

    {#if srv.transport === 'http'}
      <div class="grid2">
        <label>URL <input class="mono" bind:value={srv.url} placeholder="https://host/mcp" /></label>
        <label>Headers (one <code>Name: value</code> per line)
          <textarea rows="2" class="mono" value={kvText(srv.headers, ': ')} onchange={(e) => (srv.headers = parseKv(e.target.value, ':'))} placeholder="Authorization: Bearer …"></textarea>
        </label>
      </div>
    {:else}
      <div class="grid2">
        <label>Command <input class="mono" bind:value={srv.command} placeholder="npx, uvx, /path/to/server" /></label>
        <label>Arguments <input class="mono" value={joinArgs(srv.args)} onchange={(e) => (srv.args = splitArgs(e.target.value))} placeholder={'-y @scope/server "a path with spaces"'} /></label>
        <label>Environment (one <code>KEY=value</code> per line)
          <textarea rows="2" class="mono" value={kvText(srv.env, '=')} onchange={(e) => (srv.env = parseKv(e.target.value, '='))} placeholder="API_KEY=…"></textarea>
        </label>
        <label>Working directory <input class="mono" bind:value={srv.cwd} placeholder="~ (default)" /></label>
      </div>
    {/if}

    <label>Ask before each tool call
      <select bind:value={srv.approval}>
        <option value="ask">always ask (safest)</option>
        <option value="read_only">only for tools the server doesn't mark read-only</option>
        <option value="auto">never ask</option>
      </select>
    </label>

    {#if t && !t.ok}<pre class="err">{t.error}</pre>{/if}
    {#if st?.error && !t}<pre class="err">{st.error}</pre>{/if}
    {#if t?.ok}<span class="small ok">✓ {t.server_info?.name ?? srv.name} {t.server_info?.version ?? ''} answered with {t.tools.length} tools.</span>{/if}

    {#if toolsOf(srv).length}
      <details>
        <summary class="small">Tools ({toolsOf(srv).length - srv.disabled_tools.filter((d) => toolsOf(srv).some((x) => x.name === d)).length} offered)</summary>
        <div class="col tools">
          {#each toolsOf(srv) as tool}
            <label class="chk">
              <input type="checkbox" checked={!srv.disabled_tools.includes(tool.name)} onchange={(e) => toggleTool(srv, tool.name, e.target.checked)} />
              <code>{tool.name}</code>{#if tool.read_only}<span class="tag">read-only</span>{/if}
              <span class="faint small desc">{tool.description}</span>
            </label>
          {/each}
        </div>
      </details>
    {/if}
    {#if (t?.log ?? st?.log ?? []).length}
      <details><summary class="small faint">Server log</summary><pre>{(t?.log ?? st?.log).join('\n')}</pre></details>
    {/if}
  </div>
{:else}
  <div class="card pad faint">No MCP servers yet. Pick one from "Add server…" or import a config.</div>
{/each}

<style>
  .pad { padding: 14px 16px; gap: 10px; }
  .sub { border-top: 1px solid var(--line); padding-top: 10px; gap: 6px; }
  .grid2 { display: grid; grid-template-columns: 1fr 1fr; gap: 10px 22px; }
  label { display: flex; flex-direction: column; gap: 4px; font-size: 13px; }
  label.chk { flex-direction: row; align-items: center; gap: 7px; }
  .name { width: 180px; font-weight: 600; }
  .seg { gap: 0; border: 1px solid var(--line); border-radius: 6px; overflow: hidden; }
  .seg button { border: none; border-radius: 0; background: var(--bg); padding: 4px 10px; }
  .seg button.on { background: var(--accent); color: var(--accent-ink); font-weight: 600; }
  code { padding: 1px 5px; background: var(--bg); border-radius: 4px; }
  pre { white-space: pre-wrap; font-size: 12px; background: var(--bg); padding: 6px 8px; border-radius: 5px; margin: 0; max-height: 220px; overflow: auto; }
  pre.err { color: var(--bad); }
  .ok { color: var(--ok); }
  .tools { gap: 4px; padding: 6px 0 0 4px; }
  .desc { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; max-width: 520px; }
  textarea { width: 100%; }
</style>
