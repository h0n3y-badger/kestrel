// Thin wrappers over the Tauri commands in src-tauri/src/main.rs.
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';

export { listen };

export const api = {
  settings: () => invoke('get_settings'),
  saveSettings: (settings) => invoke('save_settings', { settings }),
  defaultDenylist: () => invoke('default_denylist'),

  models: () => invoke('list_models'),
  modelInfo: (name) => invoke('model_info', { name }),
  saveModelSettings: (name, settings) => invoke('save_model_settings', { name, settings }),
  memoryPlan: (name, settings) => invoke('memory_plan', { name, settings }),
  importGguf: (path) => invoke('import_gguf', { path }),
  serverLog: (name) => invoke('server_log', { name }),
  basaltStatus: () => invoke('basalt_status'),
  basaltStop: () => invoke('basalt_stop'),
  loadModel: (name) => invoke('load_model', { name }),
  unloadModel: (name) => invoke('unload_model', { name }),
  running: () => invoke('running_models'),
  deletePreview: (name) => invoke('delete_preview', { name }),
  deleteModel: (name) => invoke('delete_model', { name }),

  presets: () => invoke('list_presets'),
  savePreset: (id, name, value) => invoke('save_preset', { id, name, value }),
  deletePreset: (id) => invoke('delete_preset', { id }),

  chats: () => invoke('list_chats'),
  createChat: (model) => invoke('create_chat', { model }),
  chat: (id) => invoke('get_chat', { id }),
  updateChat: (chat) => invoke('update_chat', { chat }),
  deleteChat: (id) => invoke('delete_chat', { id }),
  deleteChats: (ids) => invoke('delete_chats', { ids }),
  send: (chatId, text) => invoke('send_message', { chatId, text }),
  rewindAndSend: (chatId, fromMessageId, text) => invoke('rewind_and_send', { chatId, fromMessageId, text }),
  stop: (chatId) => invoke('stop_reply', { chatId }),
  answerNow: (chatId) => invoke('answer_now', { chatId }),
  resolveApproval: (id, approved) => invoke('resolve_approval', { id, approved }),

  notes: () => invoke('list_notes'),
  saveNote: (id, title, body) => invoke('save_note', { id, title, body }),
  deleteNote: (id) => invoke('delete_note', { id }),
  pinNote: (id, pinned) => invoke('pin_note', { id, pinned }),

  // Harness (docs/harness.md, CONTRACT sections).
  harnessModes: () => invoke('harness_modes'),
  builtinModes: () => invoke('builtin_modes'),
  defaultBasePrompt: () => invoke('default_base_prompt'),
  previewSystemPrompt: (chatId) => invoke('preview_system_prompt', { chatId }),
  chatContext: (chatId) => invoke('chat_context', { chatId }),
  compactChat: (chatId) => invoke('compact_chat', { chatId }),
  clearCompaction: (chatId) => invoke('clear_compaction', { chatId }),
  // Pentest mode (crates/kestrel-core/src/pentest.rs): findings list + topology hosts.
  pentestData: (chatId) => invoke('pentest_data', { chatId }),
  deleteFinding: (id) => invoke('delete_finding', { id }),
  clearPentest: (chatId) => invoke('clear_pentest', { chatId }),
  // Register/enable the bundled recon MCP server; returns the tools whose CLIs are installed.
  setupPentestTools: () => invoke('setup_pentest_tools'),
  checkWorkspace: (path) => invoke('check_workspace', { path }),
  audit: (limit, filter) => invoke('list_audit', { limit, filter }),

  searchLibrary: (query) => invoke('search_library', { query }),
  libraryTags: (name) => invoke('library_tags', { name }),
  searchHf: (query) => invoke('search_hf', { query }),
  hfQuants: (repo) => invoke('hf_quants', { repo }),
  hfTokenStatus: () => invoke('hf_token_status'),
  setHfToken: (token, passphrase) => invoke('set_hf_token', { token, passphrase: passphrase || null }),
  unlockHfToken: (passphrase) => invoke('unlock_hf_token', { passphrase }),
  lockHfToken: () => invoke('lock_hf_token'),
  setHfPassphrase: (passphrase) => invoke('set_hf_passphrase', { passphrase: passphrase || null }),
  clearHfToken: () => invoke('clear_hf_token'),
  // llama.cpp runtimes (crates/kestrel-core/src/runtime.rs); progress: `runtime-install` events.
  runtimes: (refresh = false) => invoke('list_runtimes', { refresh }),
  runtimeOffers: () => invoke('runtime_offers'),
  installRuntime: (variant) => invoke('install_runtime', { variant }),
  cancelRuntimeInstall: (variant) => invoke('cancel_runtime_install', { variant }),
  runtimeInstalls: () => invoke('runtime_installs'),
  removeRuntime: (id) => invoke('remove_runtime', { id }),
  startDownload: (name) => invoke('start_download', { name }),
  pauseDownload: (name) => invoke('pause_download', { name }),
  forgetDownload: (name) => invoke('forget_download', { name }),
  downloads: () => invoke('list_downloads'),

  webStatus: () => invoke('web_status'),
  webUnbench: (engine) => invoke('web_unbench', { engine }),
  webTestProxy: (proxy) => invoke('web_test_proxy', { proxy }),
  webMcpBinary: () => invoke('web_mcp_binary'),
  mcpStatus: (connect) => invoke('mcp_status', { connect }),
  mcpTest: (server) => invoke('mcp_test', { server }),
  mcpReconnect: (name) => invoke('mcp_reconnect', { name }),

  system: () => invoke('system_snapshot'),
  ollamaStatus: () => invoke('ollama_status'),
  backendStatus: () => invoke('backend_status'),
};
