// App-wide reactive state shared by the views.
import { api, listen } from './api.js';

export const app = $state({
  view: 'chat',
  settingsTab: 'general',
  settings: null,
  models: [],
  modelsError: '',
  modelsLoaded: false,
  snapshot: null,
  running: [],
  // Backend status (llama-server path/version, fit tool, Ollama reachability).
  backend: null,
  ollamaVersion: '',
  ollamaDown: false,
  basaltDown: false,
  toast: '',
  // Layout: sidebar open (else icon rail), chat Controls panel open.
  sidebar: pref('kestrel.sidebar', '1') === '1',
  controls: pref('kestrel.controls', '0') === '1',
  // Pentest panel (topology + findings) open.
  pentestPanel: pref('kestrel.pentest', '1') === '1',
  // {id, title} after the sidebar renames a chat, so an open chat view keeps the new title.
  chatTitleChanged: null,
  // Harness modes as the backend resolves them (ModeView[]: built-ins first).
  modes: [],
});

function pref(key, dflt) {
  try {
    return localStorage.getItem(key) ?? dflt;
  } catch {
    return dflt;
  }
}

export function savePref(key, value) {
  try {
    localStorage.setItem(key, value);
  } catch {}
}

export const backendKind = () => app.settings?.backend ?? 'llamacpp';
export const isLlama = () => backendKind() === 'llamacpp';
export const isOllama = () => backendKind() === 'ollama';
export const isBasalt = () => backendKind() === 'basalt';

export async function refreshModels() {
  try {
    app.models = await api.models();
    app.modelsError = '';
  } catch (e) {
    app.modelsError = String(e);
  } finally {
    app.modelsLoaded = true;
  }
}

export async function refreshSettings() {
  app.settings = await api.settings();
  app.backend = await api.backendStatus().catch(() => null);
  // Modes come from the settings (edits, custom modes), so they follow every save.
  app.modes = await api.harnessModes().catch(() => []);
}

/** Change a few settings outside the Settings view (e.g. "Allow writes here"):
 *  re-reads the saved settings first so nothing unsaved elsewhere is written. */
export async function patchSettings(fn) {
  const s = await api.settings();
  fn(s);
  await api.saveSettings(s);
  await refreshSettings();
}

export function toast(msg) {
  app.toast = msg;
  setTimeout(() => {
    if (app.toast === msg) app.toast = '';
  }, 4000);
}

let polling = false;
export function startPolling() {
  if (polling) return;
  polling = true;
  const tick = async () => {
    try {
      app.snapshot = await api.system();
    } catch {}
    try {
      app.running = await api.running();
      if (isOllama()) {
        if (app.ollamaDown || !app.ollamaVersion) app.ollamaVersion = await api.ollamaStatus();
      }
      app.ollamaDown = false;
      app.basaltDown = false;
    } catch {
      app.ollamaDown = isOllama();
      app.basaltDown = isBasalt();
      app.running = [];
    }
  };
  tick();
  setInterval(tick, 1000);
  // Models unloaded for being idle.
  listen('models_changed', () => refreshModels());
}
