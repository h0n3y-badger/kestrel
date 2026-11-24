<script>
  // Pops up when a search engine answers a web_search with a captcha / bot check
  // or rate limit. Kestrel can't solve captchas (and solving one in a browser
  // doesn't help: the block is per IP), so the choices are: wait it out, retry,
  // drop the engine, or route searches through a proxy.
  import { onMount } from 'svelte';
  import Modal from './Modal.svelte';
  import { api, listen } from './api.js';
  import { app, refreshSettings, toast } from './state.svelte.js';

  let hit = $state(null);
  let muted = false;
  try { muted = localStorage.getItem('kestrel.web_blocked.muted') === '1'; } catch {}

  onMount(() => {
    const un = listen('turn', (e) => {
      const ev = e.payload.event;
      if (ev.type === 'web_blocked' && !muted) hit = { engines: ev.engines, message: ev.message };
    });
    return () => un.then((f) => f());
  });

  const close = () => (hit = null);

  async function retry() {
    for (const e of hit.engines) await api.webUnbench(e);
    toast(`${hit.engines.join(', ')} will be tried again on the next search.`);
    close();
  }

  async function disable() {
    const s = await api.settings();
    s.web.engines = s.web.engines.filter((e) => !hit.engines.includes(e));
    if (!s.web.engines.length) return toast('That would leave no engines; set a proxy instead.');
    await api.saveSettings(s);
    await refreshSettings();
    toast(`Turned off ${hit.engines.join(', ')}. Re-enable it under Settings → Web search.`);
    close();
  }

  function proxy() {
    app.settingsTab = 'web';
    app.view = 'settings';
    close();
  }

  function mute() {
    muted = true;
    try { localStorage.setItem('kestrel.web_blocked.muted', '1'); } catch {}
    close();
  }
</script>

{#if hit}
  <Modal title="Search engine blocked by a captcha" onclose={close}>
    <p>{hit.message}</p>
    <p class="faint small">
      These checks are tied to your IP address, so solving the captcha in a browser won't unblock Kestrel.
      They usually clear on their own after a few minutes of not searching. A proxy (Tor, i2pd's outproxy, a VPN's SOCKS port)
      gives searches a different address.
    </p>
    {#snippet actions()}
      <button class="ghost small" onclick={mute}>Don't show again</button>
      <div class="grow"></div>
      <button onclick={disable}>Turn {hit.engines.length > 1 ? 'them' : 'it'} off</button>
      <button onclick={proxy}>Set a proxy…</button>
      <button onclick={retry}>Retry now</button>
      <button class="primary" onclick={close}>OK</button>
    {/snippet}
  </Modal>
{/if}
