// Stored messages and live turn events both become a flat list of items:
// user, thinking, answer, tool (incl. memory lookups), stop, notice, error.

export function itemsFromMessages(messages) {
  const items = [];
  const pendingTools = [];
  for (const m of messages) {
    if (m.role === 'user') {
      items.push({ kind: 'user', id: m.id, text: m.content });
    } else if (m.role === 'assistant') {
      if (m.thinking) items.push({ kind: 'thinking', id: m.id, text: m.thinking, done: true, tokens: m.meta?.stats?.thinking_tokens });
      if (m.content) items.push({ kind: 'answer', id: m.id, text: m.content, stats: m.meta?.stats });
      for (const tc of m.tool_calls ?? []) {
        const it = { kind: 'tool', id: m.id, name: tc.function.name, args: tc.function.arguments, result: null };
        items.push(it);
        pendingTools.push(it);
      }
      if (m.meta?.notice) items.push({ kind: 'notice', id: m.id, message: m.meta.notice });
      if (m.meta?.stop) items.push({ kind: 'stop', id: m.id, message: m.meta.stop.message });
    } else if (m.role === 'tool') {
      const it = pendingTools.shift();
      const res = { output: m.content, ok: m.meta?.ok ?? true, decision: m.meta?.decision ?? '' };
      if (it) it.result = res;
      else items.push({ kind: 'tool', id: m.id, name: m.tool_name, args: m.meta?.args ?? {}, result: res });
    }
  }
  return items;
}

/** Apply one live TurnEvent to the live item list (mutates and returns it). */
export function applyEvent(items, ev) {
  const last = items[items.length - 1];
  switch (ev.type) {
    case 'start':
      items.push({ kind: 'round', round: ev.round });
      break;
    case 'thinking':
      if (last?.kind === 'thinking' && !last.done) {
        last.text += ev.text;
        last.tokens += 1;
      } else items.push({ kind: 'thinking', text: ev.text, tokens: 1, started: performance.now(), done: false });
      break;
    case 'content': {
      const t = items.findLast((i) => i.kind === 'thinking' && !i.done);
      if (t) {
        t.done = true;
        t.seconds = (performance.now() - t.started) / 1000;
      }
      if (last?.kind === 'answer') last.text += ev.text;
      else items.push({ kind: 'answer', text: ev.text });
      break;
    }
    case 'tool_call':
      for (const t of items) if (t.kind === 'thinking') t.done = true;
      items.push({ kind: 'tool', callId: ev.call_id, name: ev.name, args: ev.args, needsApproval: ev.needs_approval, result: null });
      break;
    case 'tool_result': {
      const it = items.findLast((i) => i.kind === 'tool' && i.callId === ev.call_id);
      if (it) it.result = { output: ev.output, ok: ev.ok, decision: ev.decision };
      break;
    }
    case 'memory_lookup': {
      const it = items.findLast((i) => i.kind === 'tool' && i.callId === ev.call_id);
      if (it) it.lookup = { query: ev.query, method: ev.method, hits: ev.hits, kind: ev.kind };
      break;
    }
    case 'stopped':
      items.push({ kind: 'stop', message: ev.message });
      break;
    case 'web_blocked':
      items.push({ kind: 'notice', message: ev.message });
      break;
    case 'notice':
      items.push({ kind: 'notice', message: ev.message });
      break;
    case 'error':
      items.push({ kind: 'error', message: ev.message });
      break;
    case 'done': {
      for (const t of items) if (t.kind === 'thinking') t.done = true;
      const a = items.findLast((i) => i.kind === 'answer');
      if (a) a.stats = ev.stats;
      else items.push({ kind: 'statsonly', stats: ev.stats });
      break;
    }
  }
  return items;
}
