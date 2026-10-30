// App-wide reactive state shared by the views.
import { api } from './api.js';

export const app = $state({
  view: 'chat',
  settings: null,
  models: [],
  modelsError: '',
  snapshot: null,
  running: [],
  ollamaVersion: '',
  ollamaDown: false,
  toast: '',
});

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
      if (app.ollamaDown || !app.ollamaVersion) app.ollamaVersion = await api.ollamaStatus();
      app.ollamaDown = false;
    } catch {
      app.ollamaDown = true;
      app.running = [];
    }
  };
  tick();
  setInterval(tick, 1000);
}
