<script>
  // Hugging Face token: save (optionally passphrase-encrypted), unlock, lock,
  // change/remove the passphrase, remove. Acts immediately (not via Save).
  import { onMount } from 'svelte';
  import { api } from '../lib/api.js';
  import { toast } from '../lib/state.svelte.js';

  let { compact = false, ollama = false } = $props();

  let st = $state(null);
  let token = $state('');
  let pass = $state('');
  let pass2 = $state('');
  let usePass = $state(false);
  let busy = $state(false);
  let changing = $state(false);

  const SOURCES = {
    kestrel: 'saved in Kestrel',
    env_hf_token: 'from $HF_TOKEN',
    env_hub_token: 'from $HUGGING_FACE_HUB_TOKEN',
    hf_cli: 'from the Hugging Face CLI login',
  };

  async function refresh() {
    try {
      st = await api.hfTokenStatus();
    } catch (e) {
      toast(String(e));
    }
  }

  function wipe() {
    token = '';
    pass = '';
    pass2 = '';
  }

  async function run(fn, done) {
    busy = true;
    try {
      const r = await fn();
      wipe();
      changing = false;
      if (done) toast(typeof done === 'function' ? done(r) : done);
    } catch (e) {
      toast(String(e));
      pass = '';
      pass2 = '';
    } finally {
      busy = false;
      refresh();
    }
  }

  const mismatch = $derived(usePass && pass !== pass2);
  const shortPass = $derived(usePass && pass.length > 0 && [...pass].length < 8);

  function saveToken() {
    if (mismatch || shortPass) return;
    run(() => api.setHfToken(token.trim(), usePass ? pass : null), (user) => `Token saved for ${user}${usePass ? ' (encrypted)' : ''}.`);
  }

  function setPass() {
    if (mismatch || shortPass) return;
    if (!usePass && !confirm('Store the token without encryption? It stays readable only by your user, but anything running as you can read the file.')) return;
    run(() => api.setHfPassphrase(usePass ? pass : null), usePass ? 'Passphrase set. Older unencrypted copies (snapshots, backups) still exist: consider replacing the token on huggingface.co.' : 'Passphrase removed.');
  }

  function remove() {
    if (!confirm('Remove the Hugging Face token saved in Kestrel? (Environment variables and the HF CLI login are not touched.)')) return;
    run(() => api.clearHfToken(), 'Token removed.');
  }

  onMount(refresh);
</script>

{#if st}
  {#if compact}
    {#if st.locked}
      <form class="row unlock" onsubmit={(e) => (e.preventDefault(), run(() => api.unlockHfToken(pass), 'Token unlocked.'))}>
        <span class="small grow">🔒 Your Hugging Face token is locked; gated or private repos need it.</span>
        <input type="password" autocomplete="current-password" placeholder="Passphrase" bind:value={pass} />
        <button class="primary" disabled={busy || !pass}>{busy ? 'Unlocking…' : 'Unlock'}</button>
      </form>
    {/if}
  {:else}
    <div class="card pad col">
      <div class="section-title">Hugging Face token</div>
      <div class="small">
        {#if st.source}
          Using <code>{st.masked}</code>, {SOURCES[st.source]}{#if st.source === 'kestrel'}{st.encrypted ? ' (encrypted, unlocked)' : ' (not encrypted)'}{/if}.
        {:else if st.locked}
          🔒 A passphrase-protected token is saved but locked. Until you unlock it, Kestrel uses no token at all (not even $HF_TOKEN or the CLI login).
        {:else if st.unreadable}
          The saved token file can't be read (damaged, or from a newer Kestrel). Remove it and add the token again.
        {:else}
          No token. Gated and private repos (401 Unauthorized) need one: accept the repo's terms on huggingface.co, then add a <b>read</b> token from huggingface.co → Settings → Access Tokens.
        {/if}
      </div>
      {#if st.loose_permissions}<div class="tag bad">The token file is readable by other users; save the token again to fix that.</div>{/if}
      {#if ollama}<div class="faint small">With the Ollama backend, downloads go through Ollama, which doesn't use this token.</div>{/if}

      {#if st.locked}
        <form class="row" onsubmit={(e) => (e.preventDefault(), run(() => api.unlockHfToken(pass), 'Token unlocked.'))}>
          <input class="grow" type="password" autocomplete="current-password" placeholder="Passphrase" bind:value={pass} />
          <button class="primary" disabled={busy || !pass}>{busy ? 'Unlocking…' : 'Unlock'}</button>
          <button onclick={(e) => (e.preventDefault(), remove())} disabled={busy}>Remove</button>
        </form>
      {:else if st.unreadable}
        <div class="row"><button onclick={remove} disabled={busy}>Remove</button></div>
      {:else if st.saved && !changing}
        <div class="row wrap">
          {#if st.encrypted}<button onclick={() => run(() => api.lockHfToken(), 'Token locked.')} disabled={busy}>Lock now</button>{/if}
          <button onclick={() => ((changing = true), (usePass = true))} disabled={busy}>{st.encrypted ? 'Change or remove passphrase' : 'Encrypt with a passphrase'}</button>
          <button onclick={() => ((changing = 'token'), (usePass = st.encrypted))} disabled={busy}>Replace token</button>
          <button onclick={remove} disabled={busy}>Remove</button>
        </div>
      {/if}

      {#if !st.saved || changing}
        <form class="col" onsubmit={(e) => (e.preventDefault(), changing === true ? setPass() : saveToken())}>
          {#if changing !== true}
            <input class="mono" type="password" autocomplete="off" spellcheck="false" placeholder="hf_…" bind:value={token} />
          {/if}
          <label class="chk"><input type="checkbox" bind:checked={usePass} /> Encrypt with a passphrase (asked once per app start)</label>
          {#if usePass}
            <div class="grid2">
              <input type="password" autocomplete="new-password" placeholder="Passphrase (8+ characters)" bind:value={pass} />
              <input type="password" autocomplete="new-password" placeholder="Repeat passphrase" bind:value={pass2} />
            </div>
            {#if shortPass}<span class="faint small">At least 8 characters.</span>{:else if mismatch && pass2}<span class="faint small">The passphrases differ.</span>{/if}
          {/if}
          <div class="row">
            <button class="primary" disabled={busy || (changing !== true && !token.trim()) || mismatch || shortPass || (usePass && !pass)}>
              {busy ? 'Working…' : changing === true ? (usePass ? 'Set passphrase' : 'Remove passphrase') : 'Check and save'}
            </button>
            {#if changing}<button onclick={(e) => (e.preventDefault(), (changing = false), wipe())}>Cancel</button>{/if}
          </div>
        </form>
        <div class="faint small">
          Sent only to huggingface.co, and only when a repo needs it (searches stay anonymous; never sent to the download CDN). Without a passphrase it is stored readable only by you (like the HF CLI does); with one, it is encrypted (Argon2id + ChaCha20-Poly1305). A forgotten passphrase can't be recovered: remove the token and add it again.
          {#if st.cli_path}Kestrel also picks up <code>$HF_TOKEN</code> and <code>{st.cli_path}</code>.{/if}
        </div>
      {/if}
    </div>
  {/if}
{/if}

<style>
  .unlock { padding: 8px 12px; border: 1px solid var(--line-2); border-radius: var(--radius-lg); background: var(--bg-2); gap: 8px; align-items: center; }
  form { gap: 8px; }
  .pad { padding: 14px 16px; gap: 10px; }
  .grid2 { display: grid; grid-template-columns: 1fr 1fr; gap: 10px 22px; }
  label.chk { flex-direction: row; align-items: center; gap: 7px; }
</style>
