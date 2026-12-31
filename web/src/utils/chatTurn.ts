import type { Message } from '../chatStore';

export type TurnEvent =
  | { type: 'status' | 'text'; content: string }
  | { type: 'start' | 'end'; name: string; content: string }
  | { type: 'image'; content: string };

export function beginReply(timestamp: number): Message {
  return { role: 'assistant', timestamp, streaming: true, content: '', events: [] };
}

type Update = TurnEvent | { type: 'delta'; content: string } | { type: 'done' } | { type: 'interrupted' };

// The gateway streams text before it knows whether this round will call tools.
// Keep it inside the disclosure until done confirms it is the final answer.
export function updateReply(messages: Message[], update: Update): Message[] {
  const index = messages.findLastIndex(m => m.role === 'user' || m.events !== undefined);
  const reply = messages[index];
  if (!reply?.events) return messages;
  // An error can be followed by a gateway fallback answer.
  if (!reply.streaming && !(update.type === 'delta' && !reply.content)) return messages;
  const events = reply.events;
  let next: Message;
  if (update.type === 'done') {
    next = { ...reply, streaming: false };
  } else if (update.type === 'interrupted') {
    next = { ...reply, streaming: false, content: '',
      events: reply.content ? [...events, { type: 'text', content: reply.content }] : events };
  } else if (update.type === 'delta') {
    next = { ...reply, streaming: true, content: reply.content + update.content };
  } else {
    const steps = events.slice();
    if (update.type === 'start' && reply.content) steps.push({ type: 'text', content: reply.content });
    steps.push(update);
    next = { ...reply, events: steps, content: update.type === 'start' ? '' : reply.content };
  }
  const result = messages.slice();
  result[index] = next;
  return result;
}

// Keep in-progress text visible after a disconnect, but don't tell the
// gateway a partial answer is complete: that would suppress task replay.
export function snapshotMessages(messages: Message[]): Message[] {
  return messages.filter(m => m.role !== 'system').map(m =>
    m.streaming ? { ...m, streaming: false, incomplete: true } : m);
}

// Converted images still belong in model history. Other process details are UI-only.
export function contextMessages(messages: Message[]): Message[] {
  return messages.flatMap(m => {
    if (!m.events) return m.incomplete ? [] : [m];
    const images = m.events.flatMap(e => e.type === 'image'
      ? [{ role: 'assistant' as const, kind: 'image_html', content: e.content, timestamp: m.timestamp }]
      : []);
    return m.incomplete ? images : [...images, m];
  });
}

// The gateway replays the agent loop from the beginning. Conversions happen
// before that loop, and independent background results are not replayed.
export function resumeReply(messages: Message[], timestamp: number): Message[] {
  const lastUser = messages.findLastIndex(m => m.role === 'user');
  if (lastUser < 0) return messages;
  const tail = messages.slice(lastUser + 1);
  if (tail.some(m => m.role === 'assistant' && !m.kind && !m.incomplete && !m.streaming && m.content)) return messages;
  const reply = beginReply(timestamp);
  reply.events = tail.flatMap(m => m.kind === 'image_html'
    ? [{ type: 'image' as const, content: m.content }]
    : m.events?.filter(e => e.type === 'image') ?? []);
  return [...messages.slice(0, lastUser + 1), reply, ...tail.filter(m => m.kind === 'task_result')];
}
