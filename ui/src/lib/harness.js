// Harness helpers shared by the chat screen, the Tools menu and Settings → Harness.
// Resolution mirrors crates/kestrel-core/src/harness.rs (see docs/harness.md).

// Tool groups: key in chat.overrides.tools / ModeConfig.tools, and the app setting.
export const TOOL_GROUPS = [
  { key: 'fs_read', label: 'Read files', hint: 'list, read, find, search', app: (s) => s.tools_fs_read },
  { key: 'fs_write', label: 'Write files', hint: 'asks every time', app: (s) => s.tools_fs_write },
  { key: 'memory', label: 'Search notes', hint: 'your memory', app: (s) => s.tools_memory },
  { key: 'notes_write', label: 'Save notes', hint: 'asks every time', app: (s) => s.tools_notes_write },
  { key: 'web', label: 'Web search', hint: 'search + read pages', app: (s) => s.tools_web },
  { key: 'shell', label: 'Shell', hint: 'sandboxed, asks', app: (s) => s.shell?.enabled },
  { key: 'core', label: 'Planning & calculator', hint: 'update_plan, calculate', app: (s) => s.tools_core ?? true },
];

export const BUDGET_FIELDS = [
  { key: 'tool_calls', label: 'Tool calls per reply' },
  { key: 'total_tokens', label: 'Reply budget (tokens)' },
  { key: 'thinking_tokens', label: 'Thinking budget per block (tokens)' },
  { key: 'wall_seconds', label: 'Time limit (s)' },
];

/** The mode id a chat asks for: its override, else the app default. */
export function modeIdOf(chat, settings) {
  const o = chat?.overrides?.mode;
  return typeof o === 'string' && o ? o : settings?.harness?.default_mode || 'chat';
}

/** The ModeView a chat runs in, or null when the harness is off (= plain, app tools).
 *  Unknown ids fall back to `chat`, as in the core. */
export function effectiveMode(chat, settings, modes) {
  if (!settings?.harness?.enabled || !modes?.length) return null;
  const id = modeIdOf(chat, settings);
  return modes.find((m) => m.id === id) ?? modes.find((m) => m.id === 'chat') ?? null;
}

/** 12345 → "12.1k", 40960 → "40k", 900 → "900". */
export function ktok(n) {
  if (n == null) return '–';
  if (n < 1000) return String(Math.round(n));
  const k = n / 1024;
  return (k >= 100 ? Math.round(k) : Math.round(k * 10) / 10) + 'k';
}

/** Parse tool-call arguments that may arrive as a JSON string. */
export function argsOf(a) {
  if (typeof a !== 'string') return a ?? {};
  try {
    return JSON.parse(a);
  } catch {
    return {};
  }
}

/** The steps of an update_plan item (stored meta.args.steps, live plan event or call args). */
export function planSteps(item) {
  const s = item.steps ?? argsOf(item.args).steps;
  return Array.isArray(s) ? s.filter((x) => x && typeof x.step === 'string') : [];
}
