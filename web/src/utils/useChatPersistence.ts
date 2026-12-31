import { useEffect, useLayoutEffect, useRef } from 'react';
import { loadConversations, onExternalChat, updateConvMessages, type Message } from '../chatStore';
import { contextMessages, snapshotMessages } from './chatTurn';

export function savedMessages(user: string, id: string): Message[] {
  return loadConversations(user).find(c => c.id === id)?.messages ?? [];
}

export function restoreContext(ws: WebSocket, messages: Message[]) {
  const history = contextMessages(messages)
    .filter(m => (m.role === 'user' || m.role === 'assistant') && m.content.trim())
    .map(({ role, content, kind }) => ({ role, content, kind }));
  ws.send(JSON.stringify({ type: 'load_history', history }));
}

// Both chat windows are keyed by account + conversation. A mount or an
// external refresh is a read, never a reason to rewrite the stored record.
export function useChatPersistence(
  user: string, id: string, messages: Message[], setMessages: (messages: Message[]) => void,
  socket: { current: WebSocket | null },
) {
  const current = useRef(messages);
  const dirty = useRef(false);
  const timer = useRef<number | undefined>(undefined);

  useLayoutEffect(() => {
    if (!user || current.current === messages) return;
    const previous = current.current;
    current.current = messages;
    dirty.current = true;
    const flush = () => {
      window.clearTimeout(timer.current);
      timer.current = undefined;
      if (!dirty.current) return;
      dirty.current = false;
      updateConvMessages(user, id, snapshotMessages(current.current), current.current.some(m => m.streaming));
    };
    if (!messages.some(m => m.streaming) || messages.findLast(m => m.role === 'user') !== previous.findLast(m => m.role === 'user')) {
      flush();
    } else if (timer.current === undefined) {
      timer.current = window.setTimeout(flush, 1000);
    }
  }, [user, id, messages]);

  useEffect(() => {
    if (!user) return;
    const flush = () => {
      if (!dirty.current) return;
      dirty.current = false;
      updateConvMessages(user, id, snapshotMessages(current.current), current.current.some(m => m.streaming));
    };
    const unsubscribe = onExternalChat((account, conv) => {
      if (user !== account || id !== conv || current.current.some(m => m.streaming)) return;
      const next = savedMessages(user, id);
      current.current = next;
      setMessages(next);
      // Only the originating window should resume a pending turn.
      const last = next.at(-1);
      if ((!last || (last.role === 'assistant' && !last.incomplete)) && socket.current?.readyState === WebSocket.OPEN) {
        restoreContext(socket.current, next);
      }
    });
    window.addEventListener('pagehide', flush);
    document.addEventListener('visibilitychange', flush);
    return () => {
      unsubscribe();
      window.removeEventListener('pagehide', flush);
      document.removeEventListener('visibilitychange', flush);
      window.clearTimeout(timer.current);
      // Don't resurrect a conversation explicitly deleted during generation.
      if (savedMessages(user, id).length) flush();
    };
  }, [user, id, setMessages, socket]);

  return current;
}
