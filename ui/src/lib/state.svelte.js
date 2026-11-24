// App-wide reactive state shared by the views.
import { api, listen } from './api.js';

export const app = $state({
  view: 'chat',
  settingsTab: 'general',
  settings: null,
  models: [],
  modelsError: '',
  snapshot: null,
  running: [],
  // Backend status (llama-server path/version, fit tool, Ollama reachability).
  backend: null,
  ollamaVersion: '',
  ollamaDown: false,
  toast: '',
});

export const isLlama = () => (app.settings?.backend ?? 'llamacpp') !== 'ollama';

export async function refreshModels() {
  try {
    app.models = await api.models();
    app.modelsError = '';
  } catch (e) {
    app.modelsError = String(e);
  }
}

export async function refreshSettings() {
  app.settings = await api.settings();
  app.backend = await api.backendStatus().catch(() => null);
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
      if (!isLlama()) {
        if (app.ollamaDown || !app.ollamaVersion) app.ollamaVersion = await api.ollamaStatus();
      }
      app.ollamaDown = false;
    } catch {
      app.ollamaDown = !isLlama();
      app.running = [];
    }
  };
  tick();
  setInterval(tick, 1000);
  // Models unloaded for being idle.
  listen('models_changed', () => refreshModels());
}
