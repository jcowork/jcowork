import type { TurnEvent } from './utils/chatTurn';
export interface Message {
  role: 'user' | 'assistant' | 'system';
  content: string;
  timestamp: number;
  streaming?: boolean;
  incomplete?: boolean; // visible snapshot, not a final answer for load_history
  events?: TurnEvent[];
  details?: string;
  images?: string[]; // data URLs of attached images (user messages)
  kind?: string; // 'image_html' marks assistant messages that deliver converted image HTML; 'task_result' marks persisted background task notices
  taskId?: string; // background task id for kind === 'task_result'
}

export interface Conversation {
  id: string;
  title: string;
  messages: Message[];
  createdAt: number;
  lastInputAt: number;
  lastActiveAt?: number;
}

const CONVS_KEY = (userId: string) => `jcowork_convs_${userId}`;
const ACTIVE_KEY = (userId: string) => `jcowork_active_conv_${userId}`;
const LEGACY_KEY = (userId: string) => `jcowork_chat_${userId}`;

export function newConversationId(): string {
  return Date.now().toString(36) + Math.random().toString(36).slice(2, 8);
}

// Title = first user query, truncated
export function titleFromMessages(messages: Message[]): string {
  const first = messages.find((m) => m.role === 'user');
  if (!first) return '';
  const t = first.content.trim().replace(/\s+/g, ' ');
  return t.length > 40 ? t.slice(0, 40) + '…' : t;
}

// One durable record per account + conversation. The synchronous mirror lets a
// newly opened chat see the last reply even before its transaction commits.
const chats = new Map<string, Conversation[]>();
const empty: Conversation[] = [];
const listeners = new Set<() => void>();
const external = new Set<(user: string, id: string) => void>();
const STORE = 'conversations';
let db: IDBDatabase | undefined;
let channel: BroadcastChannel | undefined;
let storageError = false;

export function subscribeChats(listener: () => void) {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

export function onExternalChat(listener: (user: string, id: string) => void) {
  external.add(listener);
  return () => { external.delete(listener); };
}

export const chatStorageError = () => storageError;
function failed(error: unknown) {
  console.error('Chat storage error', error);
  storageError = true;
  listeners.forEach(fn => fn());
}

export function loadConversations(user: string): Conversation[] {
  return chats.get(user) ?? empty;
}

function replace(user: string, id: string, value?: Conversation) {
  const next = loadConversations(user).filter(c => c.id !== id);
  if (value) next.push(value);
  chats.set(user, next);
  listeners.forEach(fn => fn());
}

function legacyChats() {
  const entries: { key: string; raw: string; user: string; rows: Conversation[] }[] = [];
  for (const key of Object.keys(localStorage)) {
    const single = key.startsWith(LEGACY_KEY(''));
    if (!single && !key.startsWith(CONVS_KEY(''))) continue;
    const user = key.slice((single ? LEGACY_KEY : CONVS_KEY)('').length);
    const raw = localStorage.getItem(key);
    if (!raw) continue;
    try {
      const parsed = JSON.parse(raw);
      if (!Array.isArray(parsed)) throw new Error('Invalid chat history');
      let rows: Conversation[] = parsed;
      if (single) {
        const messages = parsed as Message[];
        const createdAt = messages[0]?.timestamp ?? Date.now();
        rows = messages.length ? [{
          id: 'legacy_' + user, messages, title: titleFromMessages(messages), createdAt,
          lastInputAt: messages.findLast(m => m.role === 'user')?.timestamp ?? createdAt,
        }] : [];
      }
      if (rows.some(c => !c.id || !Array.isArray(c.messages))) throw new Error('Invalid conversation');
      entries.push({ key, raw, user, rows });
    } catch (error) { failed(error); }
  }
  return entries;
}

type RecordRow = { user: string; id: string; chat: Conversation };

export async function initializeChatStore() {
  let legacy: ReturnType<typeof legacyChats> = [];
  try {
    legacy = legacyChats();
    const database = await new Promise<IDBDatabase>((resolve, reject) => {
      const req = indexedDB.open('jcowork-chat', 1);
      req.onupgradeneeded = () => req.result.createObjectStore(STORE, { keyPath: ['user', 'id'] });
      req.onsuccess = () => resolve(req.result);
      req.onerror = () => reject(req.error);
    });
    // Serialize migration across the desktop and quick windows. Never replace
    // newer records or remove the old copy before the entire commit succeeds.
    await new Promise<void>((resolve, reject) => {
      const tx = database.transaction(STORE, 'readwrite');
      const store = tx.objectStore(STORE);
      const request = store.getAll();
      request.onsuccess = () => {
        const existing = new Set<string>();
        for (const { user, id, chat } of request.result as RecordRow[]) {
          const rows = chats.get(user) ?? [];
          rows.push(chat);
          chats.set(user, rows);
          existing.add(JSON.stringify([user, id]));
        }
        for (const { user, rows, key, raw } of legacy) {
          if (localStorage.getItem(key) !== raw) continue;
          for (const chat of rows) {
            const id = chat.id;
            const pair = JSON.stringify([user, id]);
            if (existing.has(pair)) continue;
            existing.add(pair);
            store.put({ user, id, chat });
            replace(user, id, chat);
          }
        }
      };
      tx.oncomplete = () => resolve();
      tx.onabort = () => reject(tx.error);
    });
    db = database;
    for (const { key, raw } of legacy) {
      if (localStorage.getItem(key) === raw) localStorage.removeItem(key);
    }
    for (const user of chats.keys()) trimHistory(user);
    if (typeof BroadcastChannel !== 'undefined') {
      channel = new BroadcastChannel('jcowork-chat');
      channel.onmessage = ({ data: { user, id } }) => {
        const before = loadConversations(user).find(c => c.id === id);
        const read = database.transaction(STORE).objectStore(STORE).get([user, id]);
        read.onsuccess = () => {
          if (loadConversations(user).find(c => c.id === id) !== before) return;
          replace(user, id, read.result?.chat);
          external.forEach(fn => fn(user, id));
        };
        read.onerror = () => failed(read.error);
      };
    }
  } catch (error) {
    failed(error);
    for (const { user, rows } of legacy) {
      for (const row of rows) {
        if (!loadConversations(user).some(c => c.id === row.id)) replace(user, row.id, row);
      }
    }
  }
}

export const HISTORY_LIMIT = 30;

export function activity(chat: Conversation) {
  return Math.max(chat.lastActiveAt ?? 0, chat.lastInputAt, chat.messages.at(-1)?.timestamp ?? 0, chat.createdAt);
}

export function expiredHistory(rows: Conversation[], active: string | null, running: Set<string>) {
  const history = rows.filter(c => c.id !== active && c.messages.length);
  // Count running chats toward the limit, but never interrupt an active turn.
  return history
    .sort((a, b) => Number(running.has(b.id)) - Number(running.has(a.id))
      || activity(b) - activity(a) || b.createdAt - a.createdAt || b.id.localeCompare(a.id))
    .slice(HISTORY_LIMIT)
    .filter(c => !running.has(c.id));
}

const inFlight = new Map<string, Set<string>>();
function trimHistory(user: string) {
  const rows = loadConversations(user);
  if (rows.length <= HISTORY_LIMIT || storageError) return;
  const active = getActiveConvId(user);
  for (const { id } of expiredHistory(rows, active, inFlight.get(user) ?? new Set())) {
    persist(user, id);
  }
}

function persist(user: string, id: string, chat?: Conversation) {
  replace(user, id, chat);
  try {
    if (!db) {
      localStorage.setItem(CONVS_KEY(user), JSON.stringify(loadConversations(user)));
      return;
    }
    const tx = db.transaction(STORE, 'readwrite');
    const store = tx.objectStore(STORE);
    if (chat) store.put({ user, id, chat });
    else store.delete([user, id]);
    tx.onabort = () => failed(tx.error);
    tx.oncomplete = () => channel?.postMessage({ user, id });
  } catch (error) { failed(error); }
}

export function getActiveConvId(user: string): string | null {
  try { return localStorage.getItem(ACTIVE_KEY(user)); }
  catch { return null; }
}

export function setActiveConvId(user: string, id: string) {
  try {
    localStorage.setItem(ACTIVE_KEY(user), id);
    const chat = loadConversations(user).find(c => c.id === id);
    if (chat) {
      const lastActiveAt = Date.now();
      const updated = { ...chat, lastActiveAt };
      if (db) {
        // A view updates recency only, never an older copy of the messages.
        replace(user, id, updated);
        const tx = db.transaction(STORE, 'readwrite');
        const store = tx.objectStore(STORE);
        const read = store.get([user, id]);
        read.onsuccess = () => {
          const row = read.result as RecordRow | undefined;
          if (row) store.put({ ...row, chat: { ...row.chat, lastActiveAt } });
        };
        tx.onabort = () => failed(tx.error);
      } else persist(user, id, updated);
    }
    trimHistory(user);
  }
  catch (error) { failed(error); }
}

export function createConversation(project = '') {
  return (project ? 'p_' + project + '_' : '') + newConversationId();
}

export function updateConvMessages(user: string, id: string, messages: Message[], streaming = false) {
  if (!messages.length) return;
  const running = inFlight.get(user) ?? new Set<string>();
  if (streaming) running.add(id);
  else running.delete(id);
  inFlight.set(user, running);
  const old = loadConversations(user).find(c => c.id === id);
  const createdAt = old?.createdAt ?? messages[0].timestamp;
  persist(user, id, {
    id, messages, createdAt, lastActiveAt: Date.now(),
    title: titleFromMessages(messages),
    lastInputAt: messages.findLast(m => m.role === 'user')?.timestamp ?? old?.lastInputAt ?? createdAt,
  });
  trimHistory(user);
}

export function deleteConversation(user: string, id: string) {
  inFlight.get(user)?.delete(id);
  persist(user, id);
}
