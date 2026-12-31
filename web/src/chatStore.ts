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
  generatedTitle?: boolean;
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

// A local title is available immediately, including offline and for old chats.
function topic(message: string) {
  return message.slice(0, 512).replace(/https?:\/\/\S+/gi, '')
    .replace(/^[\s#>*-]+/, '').replace(/\s+/g, ' ').trim()
    .replace(/^(?:(?:你好|您好|麻烦|能否|能不能|可以|请问|请|你|帮我|帮忙|给我|再|看一下|看下|查一下|查下|看看|搜索一下|做一个|写一份|出一份|出一个|关于)[，, ]*)+/, '')
    .replace(/^(?:could you |can you |please |help me )+/i, '')
    .split(/[，。！？；,!?;]|\s+[–—]\s+/).find(part => part.trim())?.trim()
    ?.replace(/^(?:请|帮我|你帮我|麻烦)(?:看下|查下|看看)?/, '')
    .replace(/(?:怎么解决|怎么处理|怎么办|是什么原因|有什么|有哪些|如何|一下|好吗|可以吗|了吗|吗|呢|吧|了)+$/g, '')
    .replace(/有什么|有哪些/g, '').trim() ?? '';
}

export function titleFromMessages(messages: Message[]): string {
  let fallback = '';
  for (const msg of messages) {
    if (msg.role !== 'user') continue;
    const phrase = topic(msg.content);
    fallback ||= phrase || msg.content.trim().slice(0, 12);
    if (!phrase || /^(你好|好的?|是的?|嗯+|确认|继续|谢谢|收到|ok|yes|thanks)$/i.test(phrase)) continue;
    const chars = Array.from(phrase);
    const limit = /[\u3400-\u9fff]/.test(phrase) ? 14 : 32;
    if (chars.length <= limit) return phrase;
    const short = chars.slice(0, limit).join('');
    return short.replace(/\s+\S*$/, part => part.length < 8 ? '' : part).trim() || short;
  }
  return fallback || messages.find(m => m.role === 'assistant' && !m.incomplete)?.content.trim().slice(0, 12) || '';
}

function displayChat(chat: Conversation) {
  return chat.generatedTitle ? chat : { ...chat, title: titleFromMessages(chat.messages) || chat.title };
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
      entries.push({ key, raw, user, rows: rows.map(displayChat) });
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
          rows.push(displayChat(chat));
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
          replace(user, id, read.result ? displayChat(read.result.chat) : undefined);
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

// Only merge metadata into an existing record. A slow title response must
// never recreate a deleted conversation or replace a newer reply.
function updateMetadata(user: string, id: string, patch: Partial<Pick<Conversation, 'title' | 'generatedTitle' | 'lastActiveAt'>>) {
  const chat = loadConversations(user).find(c => c.id === id);
  if (!chat) return;
  const updated = { ...chat, ...patch };
  if (!db) return persist(user, id, updated);
  replace(user, id, updated);
  const tx = db.transaction(STORE, 'readwrite');
  const store = tx.objectStore(STORE);
  const read = store.get([user, id]);
  read.onsuccess = () => {
    const row = read.result as RecordRow | undefined;
    if (row) store.put({ ...row, chat: { ...row.chat, ...patch } });
  };
  tx.onabort = () => failed(tx.error);
}

const titling = new Set<string>();
export async function nameHistoryChat(user: string, id: string, token: string) {
  const chat = loadConversations(user).find(c => c.id === id);
  const key = JSON.stringify([user, id]);
  if (!chat || chat.generatedTitle || titling.has(key)) return;
  const prompts = chat.messages.filter(m => m.role === 'user' && m.content.trim())
    .slice(0, 4).map(m => m.content.trim().slice(0, 240));
  if (!prompts.length) return;
  titling.add(key);
  try {
    const res = await fetch('/api/chat/title', {
      method: 'POST', headers: { Authorization: 'Bearer ' + token, 'Content-Type': 'application/json' },
      body: JSON.stringify(prompts), signal: AbortSignal.timeout(30000),
    });
    if (!res.ok) return;
    const { title } = await res.json();
    if (typeof title !== 'string' || !title.trim() || title.length > 32 || /[\r\n]/.test(title)) return;
    try {
      updateMetadata(user, id, { title: title.trim(), generatedTitle: true });
    } catch (error) { failed(error); }
  } catch {
    // Offline or no model configured: keep the locally extracted phrase.
  } finally {
    titling.delete(key);
  }
}

export function setActiveConvId(user: string, id: string) {
  try {
    localStorage.setItem(ACTIVE_KEY(user), id);
    updateMetadata(user, id, { lastActiveAt: Date.now() });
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
    title: old?.generatedTitle ? old.title : titleFromMessages(messages),
    generatedTitle: old?.generatedTitle,
    lastInputAt: messages.findLast(m => m.role === 'user')?.timestamp ?? old?.lastInputAt ?? createdAt,
  });
  trimHistory(user);
}

export function deleteConversation(user: string, id: string) {
  inFlight.get(user)?.delete(id);
  persist(user, id);
}
