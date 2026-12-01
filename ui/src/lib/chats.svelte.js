// Chat list shared by the sidebar and the chat view. As in Open WebUI, "New chat"
// opens a draft; the chat is only created (and listed) when its first message is sent.
import { api } from './api.js';
import { app, toast } from './state.svelte.js';

export const chatStore = $state({
  list: [],
  // Chat the chat view shows; null = a new-chat draft.
  openId: null,
  // Bumped on every "New chat" so a second click resets a draft that has edits.
  draftNonce: 0,
  // Model a new draft starts with (last one used).
  draftModel: '',
  // {ids, titles} while the delete confirmation is up.
  confirmDelete: null,
});

export async function loadChats() {
  try {
    chatStore.list = await api.chats();
  } catch (e) {
    toast(String(e));
  }
}

export function openChat(id) {
  chatStore.openId = id;
  app.view = 'chat';
}

export function newChat() {
  chatStore.openId = null;
  chatStore.draftNonce++;
  app.view = 'chat';
}

export function askDelete(ids) {
  if (!ids.length) return;
  chatStore.confirmDelete = { ids, titles: ids.map((id) => chatStore.list.find((c) => c.id === id)?.title ?? 'chat') };
}

/** Deletes the chats in the open confirmation. Returns the ids removed. */
export async function confirmDeleteChats() {
  const { ids } = chatStore.confirmDelete;
  chatStore.confirmDelete = null;
  try {
    await api.deleteChats(ids);
  } catch (e) {
    toast(String(e));
    return [];
  }
  await loadChats();
  if (chatStore.openId != null && ids.includes(chatStore.openId)) chatStore.openId = null;
  toast(ids.length > 1 ? `Deleted ${ids.length} chats.` : 'Chat deleted.');
  return ids;
}

/** Sidebar groups by last activity, like Open WebUI: Today, Yesterday, … then months. */
export function groupByDate(chats) {
  const now = new Date();
  const day0 = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
  const DAY = 86400000;
  const groups = [];
  let cur = null;
  for (const c of chats) {
    const t = new Date(c.updated_at).getTime();
    let label;
    if (t >= day0) label = 'Today';
    else if (t >= day0 - DAY) label = 'Yesterday';
    else if (t >= day0 - 7 * DAY) label = 'Previous 7 days';
    else if (t >= day0 - 30 * DAY) label = 'Previous 30 days';
    else {
      const d = new Date(t);
      label = d.getFullYear() === now.getFullYear() ? d.toLocaleDateString([], { month: 'long' }) : String(d.getFullYear());
    }
    if (cur?.label !== label) groups.push((cur = { label, chats: [] }));
    cur.chats.push(c);
  }
  return groups;
}
