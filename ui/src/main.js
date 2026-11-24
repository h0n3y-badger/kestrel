import { mount } from 'svelte';
import { invoke } from '@tauri-apps/api/core';
import './app.css';
import App from './App.svelte';

mount(App, { target: document.getElementById('app') });

// Debug builds started with KESTREL_AUTOTEST run a UI self-test (release builds return null).
invoke('autotest_scenario').then((spec) => {
  if (spec) import('./autotest/index.js').then((m) => m.runAutotest(spec));
});
