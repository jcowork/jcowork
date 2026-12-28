import { useState, useEffect, useRef, useCallback, useMemo } from 'react';
import ReactMarkdown from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { useT } from '../i18n';
import { WS_BASE } from '../config';
import {
  type Message,
  type Conversation,
  loadConversations,
  updateConvMessages,
  touchConversation,
} from '../chatStore';
import { loadAccounts } from '../accountStore';
import { useIsNarrow } from '../utils/useIsNarrow';
import { useChatEngine } from './ChatEngine';
import ProjectScope from './ProjectScope';
import VoiceCall from './VoiceCall';
import BackgroundTasks from './BackgroundTasks';
import { formatTaskResultMessage, type BackgroundTask } from '../utils/tasks';
import { MicButton, DictationChip } from './MicButton';
import { useDictation } from '../utils/useDictation';
import type { VoiceClient } from '../utils/voiceClient';
import GenUiCard, { GenUiSkeleton, GenUiDegraded } from './GenUi';
import { parseSegments, collectSpeeches } from '../utils/genUi';
import type { UiEvent } from '../utils/genUi';
import { Broadcaster, loadBroadcastPref, saveBroadcastPref } from '../utils/broadcast';

interface ContextDoc {
  name: string;
  path: string;
  content: string;
}

interface SelectedImage {
  name: string;
  data: string; // data URL
}

interface ChatProps {
  onProjectChange: (project: string, draft: string) => void;
  userId: string;
  token: string;
  conversationId: string;
  onConversationsSync?: (userId: string, convs: Conversation[]) => void;
  /** Notifies parent when this Chat's streaming state changes (for background task indicators). */
  onStreamingChange?: (userId: string, isStreaming: boolean) => void;
  /** False while another tab is active — Chat stays mounted but hidden,
  *  so running tasks keep streaming in the background. */
  visible?: boolean;
  /** False while another account is active (view switches keep it true). */
  accountActive?: boolean;
}

// Copy button for message bubbles
function CopyButton({ text }: { text: string }) {
  const [copied, setCopied] = useState(false);
  const handleCopy = async (e: React.MouseEvent) => {
    e.stopPropagation();
    try {
      await navigator.clipboard.writeText(text);
      setCopied(true);
      setTimeout(() => setCopied(false), 2000);
    } catch {
      // fallback
      const ta = document.createElement('textarea');
      ta.value = text;
      document.body.appendChild(ta);
      ta.select();
      document.execCommand('copy');
      document.body.removeChild(ta);
      setCopied(true);
      setTimeout(() => setCopied(false), 2000);
    }
  };
  return (
    <button
      onClick={handleCopy}
      title={copied ? 'Copied!' : 'Copy'}
      style={{
        background: 'none',
        border: 'none',
        color: copied ? '#4caf50' : '#888',
        cursor: 'pointer',
        fontSize: 12,
        padding: '2px 6px',
        borderRadius: 4,
        transition: 'color 0.2s',
      }}
    >
      {copied ? '✓' : '⧉'}
    </button>
  );
}

// Download button for message bubbles
function DownloadButton({ text, filename }: { text: string; filename?: string }) {
  const handleDownload = (e: React.MouseEvent) => {
    e.stopPropagation();
    // Detect HTML content
    const isHtml = text.trimStart().startsWith('<!DOCTYPE') || text.trimStart().startsWith('<html');
    const blob = new Blob([text], { type: isHtml ? 'text/html;charset=utf-8' : 'text/plain;charset=utf-8' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = filename || (isHtml ? 'presentation.html' : 'message.txt');
    document.body.appendChild(a);
    a.click();
    document.body.removeChild(a);
    URL.revokeObjectURL(url);
  };
  return (
    <button
      onClick={handleDownload}
      title="Download"
      style={{
        background: 'none',
        border: 'none',
        color: '#888',
        cursor: 'pointer',
        fontSize: 12,
        padding: '2px 6px',
        borderRadius: 4,
        transition: 'color 0.2s',
      }}
      onMouseEnter={e => (e.currentTarget.style.color = '#ccc')}
      onMouseLeave={e => (e.currentTarget.style.color = '#888')}
    >
      ⬇
    </button>
  );
}

function getFileIcon(name: string): string {
  const ext = name.split('.').pop()?.toLowerCase() || '';
  switch (ext) {
    case 'pdf': return '📕';
    case 'html': case 'htm': return '🌐';
    case 'md': return '📝';
    case 'xlsx': case 'xls': return '📊';
    case 'docx': case 'doc': return '📃';
    case 'pptx': case 'ppt': return '📊';
    case 'py': return '🐍';
    case 'js': case 'ts': case 'tsx': case 'jsx': return '⚡';
    case 'json': return '📋';
    case 'csv': return '📊';
    case 'txt': return '📄';
    default: return '📄';
  }
}

function escapeRegExp(s: string): string {
  return s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

function loadMessages(userId: string, conversationId: string): Message[] {
  const conv = loadConversations(userId).find((c) => c.id === conversationId);
  // Filter out streaming messages from previous sessions
  return (conv?.messages ?? []).filter((m) => !m.streaming);
}

// Assistant message body: markdown segments render normally; ```a2ui blocks
// render as native interactive cards (declarative protocol — the model never
// supplies HTML/JS). Parsing is memoized per content so streaming deltas only
// re-parse the message being written.
function AssistantBody({ content, streaming, createdAt, busy, onEvent, onReplay }: {
  content: string;
  streaming: boolean;
  createdAt: number;
  busy: boolean;
  onEvent: (evt: UiEvent) => void;
  onReplay: (speech: string) => void;
}) {
  const segments = useMemo(() => parseSegments(content, streaming), [content, streaming]);
  if (segments.length === 1 && segments[0].type === 'markdown') {
    return <ReactMarkdown remarkPlugins={[remarkGfm]}>{segments[0].text}</ReactMarkdown>;
  }
  return (
    <>
      {segments.map((seg, i) => {
        if (seg.type === 'markdown') {
          return <ReactMarkdown key={i} remarkPlugins={[remarkGfm]}>{seg.text}</ReactMarkdown>;
        }
        if (seg.type === 'ui') {
          return <GenUiCard key={`${seg.desc.id}-${i}`} desc={seg.desc} createdAt={createdAt} busy={busy} onEvent={onEvent} onReplay={onReplay} />;
        }
        if (seg.type === 'ui_pending') return <GenUiSkeleton key={i} />;
        return <GenUiDegraded key={i} reason={seg.reason} raw={seg.raw} title={seg.title} speech={seg.speech} />;
      })}
    </>
  );
}

export default function Chat({ userId, token, conversationId, onProjectChange, onConversationsSync, onStreamingChange, visible = true, accountActive = true }: ChatProps) {
  const t = useT();
  const [messages, setMessages] = useState<Message[]>(() => loadMessages(userId, conversationId));
  const project = conversationId.startsWith('p_') ? conversationId.split('_')[1] : '';
  const [input, setInput] = useState(() => sessionStorage.getItem('chatDraft:' + conversationId) || '');
  useEffect(() => { sessionStorage.removeItem('chatDraft:' + conversationId); }, [conversationId]);
  // Header title: nickname saved in memory wins, else the login username.
  const accountName = useMemo(
    () => loadAccounts().find((a) => a.userId === userId)?.username ?? '',
    [userId],
  );
  const [nickname, setNickname] = useState('');
  useEffect(() => {
    if (!visible || project) return;
    let cancelled = false;
    (async () => {
      try {
        const res = await fetch('/api/memory', { headers: { Authorization: `Bearer ${token}` } });
        if (!res.ok) return;
        const items: { id: string; content: string }[] = await res.json();
        // Nickname is free-text memory like "昵称：小明" / "称呼我为老王";
        // the last matching entry wins (memories come back oldest first).
        let found = '';
        for (const item of items) {
          const m = item.content.match(/(?:昵称|称呼)(?:[是为叫:：=,，\s]|我)*([^\n]{1,40})/);
          if (!m?.[1]) continue;
          const cleaned = m[1]
            .split(/[\s,，。;；、!？?!]/)[0]
            .replace(/^["'“”‘’「『]+|["'“”‘’」』]+$/g, '');
          if (cleaned) found = cleaned;
        }
        if (!cancelled) setNickname(found);
      } catch {
        // Title falls back to the username.
      }
    })();
    return () => { cancelled = true; };
  }, [visible, token]);
  // Public users available for @mention autocomplete
  const [publicUsers, setPublicUsers] = useState<{ userId: string; username: string }[]>([]);
  const [mentionIndex, setMentionIndex] = useState(0);
  const [mentionDismissed, setMentionDismissed] = useState(false);
  const [connected, setConnected] = useState(false);
  const [streaming, setStreaming] = useState(false);
  const [statusMsg, setStatusMsg] = useState<string>('');
  const [alarmActive, setAlarmActive] = useState(false);
  // Background tasks delegated to the daemon for this conversation.
  const [tasks, setTasks] = useState<BackgroundTask[]>([]);
  // History collapsing: by default only the most recent messages are shown;
  // earlier ones sit behind a clickable expand toggle.
  const [showFullHistory, setShowFullHistory] = useState(false);
  const wsRef = useRef<WebSocket | null>(null);
  const mountedRef = useRef(true);
  const messagesEndRef = useRef<HTMLDivElement>(null);
  // --- Tab-switch preservation (App keeps Chat mounted but hidden) ---
  const scrollRef = useRef<HTMLDivElement>(null);   // messages scroll container
  const savedScrollRef = useRef(0);                 // scrollTop captured while visible
  const activityRef = useRef(false);                // content arrived while hidden
  const visibleRef = useRef(visible);               // mirror for WS closures
  const prevVisibleRef = useRef(visible);           // previous visibility (transitions)
  const alarmRef = useRef<{ ctx: AudioContext | null; timer: number | null; playing: boolean }>({ ctx: null, timer: null, playing: false });

  // Document picker state
  const [showDocPicker, setShowDocPicker] = useState(false);
  const [workspaceFiles, setWorkspaceFiles] = useState<string[]>([]);
  const [workspaceFilesLoading, setWorkspaceFilesLoading] = useState(false);
  const [selectedDocs, setSelectedDocs] = useState<ContextDoc[]>([]);
  const [docPickerSearch, setDocPickerSearch] = useState('');
  const [showAllDocs, setShowAllDocs] = useState(false);
  const docPickerRef = useRef<HTMLDivElement>(null);

  // URL input state
  const [showUrlInput, setShowUrlInput] = useState(false);
  const [urlInput, setUrlInput] = useState('');
  const [urlFetching, setUrlFetching] = useState(false);
  const urlInputRef = useRef<HTMLDivElement>(null);

  // Image attachment state
  const [selectedImages, setSelectedImages] = useState<SelectedImage[]>([]);
  const imageInputRef = useRef<HTMLInputElement>(null);
  const cameraInputRef = useRef<HTMLInputElement>(null);

  // Attach "+" menu (mobile): folds doc picker / link / photo into one button
  const isNarrow = useIsNarrow();
  const [attachOpen, setAttachOpen] = useState(false);
  const attachRef = useRef<HTMLDivElement>(null);

  // Voice call overlay + server-side availability (null = not yet fetched)
  const [voiceOpen, setVoiceOpen] = useState(false);
  const { engine, ready: engineReady, selector: engineSelector, engineStatus } = useChatEngine(userId, token, conversationId, visible, streaming || voiceOpen);
  const [voiceEnabled, setVoiceEnabled] = useState<boolean | null>(null);

  // ── 播报 (generative-UI spoken broadcast) ──
  // Platform TTS reads each interface's `speech` script when the turn lands.
  // Global mute toggle in the header; per-card replay stays available.
  const [broadcastOn, setBroadcastOn] = useState(() => loadBroadcastPref(userId));
  const broadcasterRef = useRef<Broadcaster | null>(null);
  if (!broadcasterRef.current) broadcasterRef.current = new Broadcaster();
  const broadcastOnRef = useRef(broadcastOn);
  broadcastOnRef.current = broadcastOn;
  const voiceOpenRef = useRef(voiceOpen);
  voiceOpenRef.current = voiceOpen;
  // Live call client (set by VoiceCall): while a call is open, generative-UI
  // events ride the voice channel so action replies are spoken in the call.
  const voiceClientRef = useRef<VoiceClient | null>(null);
  const accountActiveRef = useRef(accountActive);
  accountActiveRef.current = accountActive;
  const streamingRef = useRef(streaming);
  streamingRef.current = streaming;
  const lastSpokenRef = useRef('');
  // Switching accounts ends this account's call: the mic belongs to the
  // active conversation, and a hidden live call would keep playing answers
  // over the new account's call (double playback, mutual barge-in).
  useEffect(() => {
    if (!accountActive && voiceOpen) setVoiceOpen(false);
  }, [accountActive, voiceOpen]);
  // Mirror of the latest messages for closures that run after hang-up
  const messagesRef = useRef<Message[]>(messages);

  // Reset conversation-scoped state when switching to a different conversation
  // (clicking "+" for a new task chat, or picking a history item). The Chat
  // instance stays mounted per account, so a `conversationId` prop change must
  // explicitly reload messages — otherwise the previous conversation keeps
  // rendering and its messages leak into the new conversation through the
  // persistence effect below. Uses React's "adjust state during render" pattern
  // so the reload happens before effects run (no stale writes, no remount).
  const [loadedConvId, setLoadedConvId] = useState(conversationId);
  if (loadedConvId !== conversationId) {
    setLoadedConvId(conversationId);
    setMessages(loadMessages(userId, conversationId));
    setInput('');
    setStatusMsg('');
    setSelectedDocs([]);
    setSelectedImages([]);
    setStreaming(false);
    setShowDocPicker(false);
    setShowUrlInput(false);
    setUrlInput('');
    setShowFullHistory(false);
    setVoiceOpen(false);
    setTasks([]);
    broadcasterRef.current?.cancel();
    lastSpokenRef.current = '';
  }

  // ── Background task protocol (daemon) ──
  // Text WS and voice WS both forward task events; upserts are idempotent
  // and the persisted task_result message is deduped by task id.
  const upsertTask = useCallback((incoming: BackgroundTask) => {
    if (!incoming?.id) return;
    setTasks((prev) => {
      const idx = prev.findIndex((t) => t.id === incoming.id);
      const next = idx >= 0
        ? prev.map((t, i) => (i === idx ? { ...t, ...incoming } : t))
        : [...prev, incoming];
      next.sort((a, b) => (a.created_at < b.created_at ? -1 : a.created_at > b.created_at ? 1 : 0));
      return next;
    });
  }, []);

  const applyTaskEvent = useCallback((data: Record<string, unknown>) => {
    const type = typeof data?.type === 'string' ? data.type : '';
    switch (type) {
      case 'task_list': {
        const list = Array.isArray(data.tasks) ? (data.tasks as BackgroundTask[]) : [];
        setTasks([...list].sort((a, b) =>
          a.created_at < b.created_at ? -1 : a.created_at > b.created_at ? 1 : 0
        ));
        break;
      }
      case 'task_update':
        upsertTask(data as unknown as BackgroundTask);
        break;
      case 'task_result': {
        const task = data as unknown as BackgroundTask;
        upsertTask(task);
        if (!task.id) break;
        // Persist the spoken announcement (plus full result) as an assistant
        // notice; one message per task, even if both WS channels report it.
        const content = formatTaskResultMessage(task);
        setMessages((prev) => {
          if (prev.some((m) => m.kind === 'task_result' && m.taskId === task.id)) return prev;
          return [
            ...prev,
            {
              role: 'assistant',
              content,
              timestamp: Date.now(),
              kind: 'task_result',
              taskId: task.id,
            } as Message,
          ];
        });
        break;
      }
      case 'task_cancel_ack': {
        if (data.ok && data.task) {
          upsertTask(data.task as BackgroundTask);
        }
        if (!data.ok) {
          setStatusMsg(String(data.error || '取消任务失败'));
          window.setTimeout(() => setStatusMsg(''), 3000);
        }
        break;
      }
    }
  }, [upsertTask]);

  const cancelTask = useCallback((taskId: string) => {
    const ws = wsRef.current;
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      setStatusMsg('连接已断开，无法取消任务');
      window.setTimeout(() => setStatusMsg(''), 3000);
      return;
    }
    ws.send(JSON.stringify({ type: 'task_cancel', task_id: taskId }));
  }, []);

  const connect = useCallback(() => {
    let wsUrl: string;
    if (WS_BASE) {
      // Tauri custom-protocol: use absolute WebSocket URL
      wsUrl = `${WS_BASE}/api/ws?token=${encodeURIComponent(token)}&conv=${encodeURIComponent(conversationId)}`;
    } else {
      // Browser mode: derive from current page location
      const protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
      wsUrl = `${protocol}//${window.location.host}/api/ws?token=${encodeURIComponent(token)}&conv=${encodeURIComponent(conversationId)}`;
    }
    if (project) wsUrl += '&project=' + encodeURIComponent(project);
    const ws = new WebSocket(wsUrl);

    ws.onopen = () => {
      setConnected(true);
      // Restore conversation context: send persisted messages to the backend so
      // the model inherits the historical topic when continuing a chat.
      const hist = loadMessages(userId, conversationId)
        .filter((m) => (m.role === 'user' || m.role === 'assistant') && m.content.trim())
        .map((m) => ({ role: m.role, content: m.content, kind: m.kind }));
      if (hist.length > 0) {
        ws.send(JSON.stringify({ type: 'load_history', history: hist }));
      }
      // Rehydrate background task cards (the server also pushes task_list
      // after load_history; duplicate lists are idempotent).
      ws.send(JSON.stringify({ type: 'task_list' }));
    };
    ws.onclose = () => {
      // Only the ACTIVE socket drives connection state and reconnects.
      // Stale sockets (StrictMode remounts, conversation switches) just close.
      if (wsRef.current !== ws) return;
      setConnected(false);
      // Unstick the UI if a task was streaming when the connection dropped;
      // if the task is still running server-side, the reconnect will send
      // `task_resume` which re-enables the streaming state.
      setStreaming(false);
      if (mountedRef.current) {
        setTimeout(connect, 3000);
      }
    };
    ws.onmessage = (event) => {
      const data = JSON.parse(event.data);
      // Track background activity so we can jump to the latest content on return
      if (!visibleRef.current) activityRef.current = true;
      if (data.type === 'text_delta') {
        setMessages((prev) => {
          const last = prev[prev.length - 1];
          if (last?.role === 'assistant' && last.streaming) {
            return [
              ...prev.slice(0, -1),
              { ...last, content: last.content + data.content },
            ];
          }
          return [
            ...prev,
            { role: 'assistant', content: data.content, timestamp: Date.now(), streaming: true } as Message,
          ];
        });
      } else if (data.type === 'image_html') {
        // Converted image HTML is delivered as its own finalized assistant
        // message BEFORE the answer turn starts. It persists via the normal
        // save path and is reloaded as conversation context on reconnect.
        setMessages((prev) => [
          ...prev,
          {
            role: 'assistant',
            content: `🖼️ \`${data.name}\` ${t('imageHtmlConverted')}\n\n\`\`\`html\n${data.html}\n\`\`\``,
            timestamp: Date.now(),
            kind: 'image_html',
          } as Message,
        ]);
      } else if (data.type === 'done') {
        setStreaming(false);
        setStatusMsg('');
        setMessages((prev) => {
          const last = prev[prev.length - 1];
          if (last?.role === 'assistant') {
            return [...prev.slice(0, -1), { ...last, streaming: false }];
          }
          return prev;
        });
        // 播报：once the turn completes, read the interface's spoken script.
        // Deferred so the persisted-messages mirror has flushed; gated on
        // visibility/account and never doubles the live voice call's TTS.
        window.setTimeout(() => {
          if (!broadcastOnRef.current || !visibleRef.current || !accountActiveRef.current || voiceOpenRef.current) return;
          const last = [...messagesRef.current].reverse().find((m) => m.role === 'assistant' && !m.streaming);
          if (!last) return;
          const fingerprint = `${last.timestamp}:${last.content.length}`;
          if (lastSpokenRef.current === fingerprint) return;
          const speeches = collectSpeeches(last.content);
          if (speeches.length === 0) return;
          lastSpokenRef.current = fingerprint;
          const ok = broadcasterRef.current?.speak(speeches.join(' '));
          if (!ok) {
            setStatusMsg(t('broadcastUnavailable'));
            window.setTimeout(() => setStatusMsg(''), 4000);
          }
        }, 80);
      } else if (data.type === 'ui_event_ack') {
        if (data.ok === false) {
          setStatusMsg(data.error || 'UI event rejected');
          window.setTimeout(() => setStatusMsg(''), 3000);
        }
      } else if (data.type === 'tool_call_start') {
        let argsDisplay = '';
        if (data.arguments) {
          try {
            const parsed = typeof data.arguments === 'string' ? JSON.parse(data.arguments) : data.arguments;
            argsDisplay = '\nArguments: ' + JSON.stringify(parsed, null, 2);
          } catch {
            argsDisplay = '\nArguments: ' + String(data.arguments);
          }
        }
        setMessages((prev) => [
          ...prev,
          { role: 'system', content: `Calling tool: ${data.name}${argsDisplay}`, timestamp: Date.now() },
        ]);
      } else if (data.type === 'tool_call_end') {
        const result = typeof data.result === 'string' ? data.result : JSON.stringify(data.result ?? '', null, 2);
        setMessages((prev) => [
          ...prev,
          {
            role: 'system',
            content: `Tool ${data.name} completed`,
            details: result,
            timestamp: Date.now(),
          },
        ]);
      } else if (data.type === 'task_resume') {
        // The server re-attached this connection to a background task that
        // was started before a disconnect (e.g. app switch). Drop any partial
        // replay from a previous attempt, then let the replayed events
        // rebuild the streaming message. Converted-HTML delivery messages
        // (kind: 'image_html') are final, not part of the replay — keep them.
        setStreaming(true);
        setMessages((prev) => {
          const lastUser = prev.map((m) => m.role).lastIndexOf('user');
          if (lastUser < 0) return prev;
          const kept = prev.slice(lastUser + 1).filter(
            (m) => m.kind === 'image_html' || m.kind === 'task_result'
          );
          return [...prev.slice(0, lastUser + 1), ...kept];
        });
      } else if (data.type === 'reminder') {
        setMessages((prev) => [
          ...prev,
          { role: 'system', content: `🔔 Reminder: ${data.message}`, timestamp: Date.now() },
        ]);
        playAlarm();
      } else if (data.type === 'stopped') {
        setStreaming(false);
        setStatusMsg(t('generationStopped'));
        setMessages((prev) => {
          const last = prev[prev.length - 1];
          if (last?.role === 'assistant' && last.streaming) {
            return [...prev.slice(0, -1), { ...last, streaming: false }];
          }
          return prev;
        });
        // Clear status after 2s
        setTimeout(() => setStatusMsg(''), 2000);
      } else if (data.type === 'error') {
        setStreaming(false);
        setStatusMsg('');
        setMessages((prev) => [
          ...prev,
          { role: 'system', content: `Error: ${data.message}`, timestamp: Date.now() },
        ]);
      } else if (data.type === 'status') {
        // Show transient status message (CoT steps)
        setStatusMsg(data.message || '');
      } else if (
        data.type === 'task_list'
        || data.type === 'task_update'
        || data.type === 'task_result'
        || data.type === 'task_cancel_ack'
      ) {
        applyTaskEvent(data);
      }
    };

    wsRef.current = ws;
  }, [userId, token, conversationId, applyTaskEvent]);

  useEffect(() => {
    mountedRef.current = true;
    connect();
    return () => {
      mountedRef.current = false;
      wsRef.current?.close();
      broadcasterRef.current?.cancel();
    };
  }, [connect]);

  // Keep the visibility mirror in sync (WS closures read the ref)
  useEffect(() => {
    visibleRef.current = visible;
  }, [visible]);

  // Fetch public accounts for @mention autocomplete (token-scoped)
  useEffect(() => {
    let cancelled = false;
    if (project) return;
    fetch('/api/public-users', {
      headers: { Authorization: `Bearer ${token}` },
    })
      .then((res) => (res.ok ? res.json() : []))
      .then((data) => {
        if (cancelled) return;
        setPublicUsers(
          (Array.isArray(data) ? data : []).map((u: { user_id: string; username: string }) => ({
            userId: u.user_id,
            username: u.username,
          })),
        );
      })
      .catch(() => { if (!cancelled) setPublicUsers([]); });
    return () => { cancelled = true; };
  }, [token]);

  // Notify parent when streaming state changes (for background task indicators)
  useEffect(() => {
    onStreamingChange?.(userId, streaming);
  }, [userId, streaming]);

  // Voice availability: gate the mic button on the server-side configuration
  useEffect(() => {
    let cancelled = false;
    fetch('/api/voice/config', { headers: { Authorization: `Bearer ${token}` } })
      .then((res) => (res.ok ? res.json() : null))
      .then((data) => { if (!cancelled) setVoiceEnabled(data ? !!data.enabled : false); })
      .catch(() => { if (!cancelled) setVoiceEnabled(false); });
    return () => { cancelled = true; };
  }, [token]);

  // Track scroll position while visible; display:none resets scrollTop on hide
  useEffect(() => {
    if (!visible) return;
    const el = scrollRef.current;
    if (!el) return;
    const onScroll = () => { savedScrollRef.current = el.scrollTop; };
    el.addEventListener('scroll', onScroll);
    return () => el.removeEventListener('scroll', onScroll);
  }, [visible]);

  // On tab return: jump to the live bottom if content arrived while hidden
  // (or a stream is still running), otherwise restore the saved position.
  useEffect(() => {
    if (visible && !prevVisibleRef.current) {
      requestAnimationFrame(() => {
        const el = scrollRef.current;
        if (!el) return;
        el.scrollTop = (activityRef.current || streaming) ? el.scrollHeight : savedScrollRef.current;
        activityRef.current = false;
      });
    }
    prevVisibleRef.current = visible;
  }, [visible, streaming]);

  useEffect(() => {
    if (visibleRef.current) {
      messagesEndRef.current?.scrollIntoView({ behavior: 'smooth' });
    }
  }, [messages]);

  // Close doc picker on outside click
  useEffect(() => {
    const handleClickOutside = (e: MouseEvent) => {
      if (docPickerRef.current && !docPickerRef.current.contains(e.target as Node)) {
        setShowDocPicker(false);
      }
      if (urlInputRef.current && !urlInputRef.current.contains(e.target as Node)) {
        setShowUrlInput(false);
      }
      if (attachRef.current && !attachRef.current.contains(e.target as Node)) {
        setAttachOpen(false);
      }
    };
    document.addEventListener('mousedown', handleClickOutside);
    return () => document.removeEventListener('mousedown', handleClickOutside);
  }, []);

  // Persist messages into the conversation store when they change
  useEffect(() => {
    messagesRef.current = messages;
    // Don't save streaming or system tool messages
    const toSave = messages.filter((m) => !m.streaming && m.role !== 'system');
    updateConvMessages(userId, conversationId, toSave);
  }, [userId, conversationId, messages]);

  const clearHistory = () => {
    setMessages([]);
    updateConvMessages(userId, conversationId, []);
  };

  const playAlarm = () => {
    // Stop any existing alarm first
    stopAlarm();
    try {
      // Resume or create AudioContext (handle autoplay policy)
      let ctx = alarmRef.current.ctx;
      if (!ctx || ctx.state === 'closed') {
        ctx = new AudioContext();
        alarmRef.current.ctx = ctx;
      }
      if (ctx.state === 'suspended') {
        ctx.resume();
      }
      alarmRef.current.playing = true;
      setAlarmActive(true);

      const playBeep = () => {
        if (!alarmRef.current.playing || !alarmRef.current.ctx) return;
        const currentCtx = alarmRef.current.ctx;
        if (currentCtx.state === 'closed') return;
        try {
          const osc = currentCtx.createOscillator();
          const gain = currentCtx.createGain();
          osc.connect(gain);
          gain.connect(currentCtx.destination);
          osc.frequency.value = 880; // A5 note
          osc.type = 'sine';
          gain.gain.setValueAtTime(0.3, currentCtx.currentTime);
          gain.gain.exponentialRampToValueAtTime(0.01, currentCtx.currentTime + 0.5);
          osc.start(currentCtx.currentTime);
          osc.stop(currentCtx.currentTime + 0.5);
        } catch (e) {
          // Ignore errors from closed context
        }
      };

      // Play exactly 2 beeps (immediately and after 1 second), then finish
      playBeep();
      const secondBeepTimer = window.setTimeout(() => playBeep(), 1000);

      // Auto-stop shortly after the second beep ends
      alarmRef.current.timer = window.setTimeout(() => {
        clearTimeout(secondBeepTimer);
        stopAlarm();
      }, 2600);
    } catch (e) {
      console.error('Failed to play alarm:', e);
    }
  };

  const stopAlarm = () => {
    alarmRef.current.playing = false;
    if (alarmRef.current.timer) {
      clearTimeout(alarmRef.current.timer);
      alarmRef.current.timer = null;
    }
    if (alarmRef.current.ctx) {
      alarmRef.current.ctx.close();
      alarmRef.current.ctx = null;
    }
    setAlarmActive(false);
  };

  const stopGeneration = () => {
    if (!streaming) return;
    broadcasterRef.current?.cancel();
    wsRef.current?.send(JSON.stringify({ type: 'stop' }));
  };

  // ── Generative-UI interaction loop ──
  // value/context events only update server-side context (no agent turn);
  // action events become a structured user message and run a normal turn,
  // so the persisted bubble matches the gateway's task fingerprint.
  const handleUiEvent = (evt: UiEvent) => {
    // During a live call the voice channel owns the turn: its reply is
    // spoken through the call TTS and barge-in semantics stay consistent.
    // The user bubble arrives back as a `ui_turn` event, not optimistically.
    const vc = voiceOpenRef.current ? voiceClientRef.current : null;
    if (vc) {
      if (evt.kind === 'action' && vc.isTurnRunning()) {
        setStatusMsg(t('uiBusy'));
        window.setTimeout(() => setStatusMsg(''), 3000);
        return;
      }
      let vmodel: string | undefined;
      if (evt.kind === 'action') {
        const saved = localStorage.getItem(`jcowork_model_${userId}`);
        if (saved) {
          try {
            const parsed = JSON.parse(saved);
            if (parsed.provider && parsed.model) vmodel = `${parsed.provider}:${parsed.model}`;
          } catch {}
        }
      }
      if (!vc.sendUiEvent(evt, vmodel)) {
        setStatusMsg(t('uiVoiceOffline'));
        window.setTimeout(() => setStatusMsg(''), 3000);
      }
      return;
    }
    const ws = wsRef.current;
    if (!ws || ws.readyState !== WebSocket.OPEN) return;
    if (evt.kind === 'action') {
      if (!engineReady) return;
      if (streamingRef.current) {
        setStatusMsg(t('uiBusy'));
        window.setTimeout(() => setStatusMsg(''), 3000);
        return;
      }
      const msg: Message = { role: 'user', content: evt.content, timestamp: Date.now() };
      setMessages((prev) => [...prev, msg]);
      setStreaming(true);
      onConversationsSync?.(userId, touchConversation(userId, conversationId));
    }
    // Action turns must run on the model the user chats with (same source
    // as sendMessage); value/context events never start a turn.
    let model: string | undefined;
    if (evt.kind === 'action') {
      const saved = localStorage.getItem(`jcowork_model_${userId}`);
      if (saved) {
        try {
          const parsed = JSON.parse(saved);
          if (parsed.provider && parsed.model) model = `${parsed.provider}:${parsed.model}`;
        } catch {}
      }
    }
    ws.send(JSON.stringify({ type: 'ui_event', event: evt, model, engine }));
  };

  const replaySpeech = (speech: string) => {
    const ok = broadcasterRef.current?.speak(speech);
    if (!ok) {
      setStatusMsg(t('broadcastUnavailable'));
      window.setTimeout(() => setStatusMsg(''), 4000);
    }
  };

  const toggleBroadcast = () => {
    const next = !broadcastOn;
    setBroadcastOn(next);
    saveBroadcastPref(userId, next);
    if (!next) broadcasterRef.current?.cancel();
  };

  // ── Voice call integration ──
  const openVoice = async () => {
    // Re-check on click: an admin may have configured the service on the
    // Settings page since this chat loaded.
    let enabled = voiceEnabled;
    try {
      const res = await fetch('/api/voice/config', { headers: { Authorization: `Bearer ${token}` } });
      if (res.ok) {
        const data = await res.json();
        enabled = !!data.enabled;
        setVoiceEnabled(enabled);
      }
    } catch {}
    if (enabled === false) {
      setStatusMsg(t('voiceNotConfigured'));
      setTimeout(() => setStatusMsg(''), 4000);
      return;
    }
    setVoiceOpen(true);
  };

  // Voice turns write into the same message list as typed ones, so the
  // persistence effect and conversation title/history rules apply unchanged.
  const handleVoiceUser = (text: string) => {
    setMessages((prev) => [...prev, { role: 'user', content: text, timestamp: Date.now() } as Message]);
    onConversationsSync?.(userId, touchConversation(userId, conversationId));
  };

  const handleVoiceDelta = (content: string) => {
    setMessages((prev) => {
      const last = prev[prev.length - 1];
      if (last?.role === 'assistant' && last.streaming) {
        return [...prev.slice(0, -1), { ...last, content: last.content + content }];
      }
      return [...prev, { role: 'assistant', content, timestamp: Date.now(), streaming: true } as Message];
    });
  };

  const handleVoiceEnd = () => {
    setMessages((prev) => {
      const last = prev[prev.length - 1];
      if (last?.role === 'assistant' && last.streaming) {
        return [...prev.slice(0, -1), { ...last, streaming: false }];
      }
      return prev;
    });
  };

  // After hang-up: push the voice turns into the chat WS context so typed
  // follow-ups continue the same topic. A reply cut short by hang-up is
  // included as final text (its streaming flag is only a UI marker).
  const resyncHistory = () => {
    const ws = wsRef.current;
    if (!ws || ws.readyState !== WebSocket.OPEN) return;
    const hist = messagesRef.current
      .filter((m) => (m.role === 'user' || m.role === 'assistant') && m.content.trim())
      .map((m) => ({ role: m.role, content: m.content, kind: m.kind }));
    ws.send(JSON.stringify({ type: 'load_history', history: hist }));
  };

  const closeVoice = () => {
    handleVoiceEnd();
    setVoiceOpen(false);
    resyncHistory();
  };

  // WeChat-style dictation: mic inside the input field, live transcript
  // on screen, 5s idle auto-send unless the user sends or types first.
  const inputLiveRef = useRef(input);
  inputLiveRef.current = input;
  const sendMessageRef = useRef<() => void>(() => {});
  const dictation = useDictation({
    token,
    enabled: connected && engineReady && !streaming && !voiceOpen,
    readInput: () => inputLiveRef.current,
    writeInput: (v) => setInput(v),
    autoSend: () => sendMessageRef.current(),
    onError: (m) => {
      setStatusMsg(m);
      setTimeout(() => setStatusMsg(''), 5000);
    },
  });

  const sendMessage = async () => {
    if ((!input.trim() && selectedImages.length === 0) || !connected || !engineReady || streaming) return;
    dictation.endSession();

    const images = selectedImages.length > 0 ? selectedImages : undefined;
    const msg: Message = {
      role: 'user',
      content: input,
      timestamp: Date.now(),
      images: images?.map((img) => img.data),
    };
    setMessages((prev) => [...prev, msg]);
    setStreaming(true);

    // Record the user input (drives title + 1h history rule)
    const updated = [...messages, msg].filter((m) => !m.streaming && m.role !== 'system');
    onConversationsSync?.(userId, updateConvMessages(userId, conversationId, updated));
    onConversationsSync?.(userId, touchConversation(userId, conversationId));

    // Read model from localStorage (set by Settings page)
    let model: string | undefined;
    const saved = localStorage.getItem(`jcowork_model_${userId}`);
    if (saved) {
      try {
        const parsed = JSON.parse(saved);
        if (parsed.provider && parsed.model) {
          model = `${parsed.provider}:${parsed.model}`;
        }
      } catch {}
    }

    // Build context_documents from selected docs
    const context_documents = selectedDocs.length > 0
      ? selectedDocs.map(d => ({ name: d.name, path: d.path, content: d.content }))
      : undefined;

    wsRef.current?.send(
      JSON.stringify({ content: input, model, engine, context_documents, images })
    );
    setInput('');
    setSelectedImages([]);
    // Keep selected docs visible until the user manually removes them
  };

  sendMessageRef.current = sendMessage;

  // Read chosen image files as data URLs and add them as attachments
  const handleImageFiles = (files: FileList | null) => {
    if (!files) return;
    Array.from(files).forEach((file) => {
      if (!file.type.startsWith('image/')) return;
      const reader = new FileReader();
      reader.onload = () => {
        const data = reader.result as string;
        setSelectedImages((prev) =>
          prev.some((img) => img.data === data) ? prev : [...prev, { name: file.name, data }]
        );
      };
      reader.readAsDataURL(file);
    });
  };

  const removeImage = (index: number) => {
    setSelectedImages((prev) => prev.filter((_, i) => i !== index));
  };

  // Fetch workspace files for the doc picker
  const fetchWorkspaceFiles = async () => {
    setWorkspaceFilesLoading(true);
    try {
      const res = await fetch('/api/workspace/files-recursive?path=.', {
        headers: { Authorization: `Bearer ${token}` },
      });
      if (res.ok) {
        const files: string[] = await res.json();
        setWorkspaceFiles(files);
      }
    } catch (e) {
      console.error('Failed to fetch workspace files:', e);
    }
    setWorkspaceFilesLoading(false);
  };

  const openDocPicker = () => {
    setShowDocPicker(true);
    setDocPickerSearch('');
    fetchWorkspaceFiles();
  };

  const selectDoc = async (filePath: string) => {
    // Don't add if already selected
    if (selectedDocs.some(d => d.path === filePath)) return;

    const name = filePath.split('/').pop() || filePath;
    const ext = name.split('.').pop()?.toLowerCase() || '';

    // Binary file types that can't be read as text
    const binaryExtensions = ['xlsx', 'xls', 'pptx', 'ppt'];
    // Formats parsed into Markdown by the index service during upload
    const indexedDocExtensions = ['pdf', 'doc', 'docx'];

    try {
      if (indexedDocExtensions.includes(ext)) {
        // PDF / Word: get extracted text from workspace index (parsed during upload)
        const res = await fetch(`/api/workspace/index/content?path=${encodeURIComponent(filePath)}`, {
          headers: { Authorization: `Bearer ${token}` },
        });
        if (res.ok) {
          const data = await res.json();
          const text = data.content || '[No indexed content found]';
          setSelectedDocs(prev => [...prev, { name, path: filePath, content: text }]);
        } else {
          const docType = ext === 'pdf' ? 'PDF' : 'Word document';
          setSelectedDocs(prev => [...prev, { name, path: filePath, content: `[${docType} not indexed. Please re-upload or re-index the directory.]` }]);
        }
      } else if (binaryExtensions.includes(ext)) {
        // Binary files: add with placeholder content
        setSelectedDocs(prev => [...prev, {
          name,
          path: filePath,
          content: `[Binary file: ${name}. Content not directly readable as text. The file is attached for reference.]`,
        }]);
      } else {
        // Text files: fetch content directly
        const res = await fetch(`/api/workspace/download?path=${encodeURIComponent(filePath)}`, {
          headers: { Authorization: `Bearer ${token}` },
        });
        if (res.ok) {
          const content = await res.text();
          setSelectedDocs(prev => [...prev, { name, path: filePath, content }]);
        }
      }
    } catch (e) {
      console.error('Failed to fetch doc:', e);
    }
    setShowDocPicker(false);
  };

  const removeDoc = (index: number) => {
    setSelectedDocs(prev => prev.filter((_, i) => i !== index));
  };

  // Fetch URL content and add as context document
  const handleUrlSubmit = async () => {
    const url = urlInput.trim();
    if (!url) return;

    // Don't add if already selected
    if (selectedDocs.some(d => d.path === url)) {
      setShowUrlInput(false);
      setUrlInput('');
      return;
    }

    setUrlFetching(true);
    try {
      const res = await fetch('/api/fetch-url', {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          Authorization: `Bearer ${token}`,
        },
        body: JSON.stringify({ url }),
      });
      if (res.ok) {
        const data = await res.json();
        const name = data.title || url;
        setSelectedDocs(prev => [...prev, {
          name,
          path: url,
          content: data.text || '[Failed to extract content]',
        }]);
      } else {
        const err = await res.json().catch(() => ({}));
        console.error('URL fetch failed:', err.error || res.statusText);
      }
    } catch (e) {
      console.error('URL fetch error:', e);
    }
    setUrlFetching(false);
    setShowUrlInput(false);
    setUrlInput('');
  };

  const filteredFiles = workspaceFiles.filter(f =>
    f.toLowerCase().includes(docPickerSearch.toLowerCase())
  );

  // Older messages collapse behind an expand toggle; by default only the
  // most recent HISTORY_VISIBLE_COUNT messages render.
  const HISTORY_VISIBLE_COUNT = 3;
  const collapsedCount = Math.max(0, messages.length - HISTORY_VISIBLE_COUNT);
  const historyStartIdx = showFullHistory ? 0 : collapsedCount;

  // ── @mention autocomplete ──
  // Active while the input ends with (start-of-line or whitespace) + @token.
  const mentionMatch = input.match(/(^|\s)@(\S*)$/);
  const mentionCandidates = mentionMatch
    ? publicUsers.filter((u) => u.username.toLowerCase().includes(mentionMatch[2].toLowerCase()))
    : [];
  const effectiveMentionIndex = Math.min(mentionIndex, Math.max(0, mentionCandidates.length - 1));
  const mentionOpen = !!mentionMatch && mentionCandidates.length > 0 && !mentionDismissed && connected && !streaming;

  // Replace the partial @token with the canonical @username mention syntax
  // (the backend matches plain "@username" substrings).
  const selectMention = (username: string) => {
    setInput((prev) => prev.replace(/@\S*$/, () => `@${username} `));
    setMentionIndex(0);
    setMentionDismissed(false);
  };

  // Highlight known public-user mentions in rendered user messages
  const renderUserContent = (content: string): React.ReactNode => {
    if (publicUsers.length === 0 || !content.includes('@')) {
      return <span style={{ whiteSpace: 'pre-wrap' }}>{content}</span>;
    }
    // Longest usernames first so prefixes don't shadow longer names
    const names = [...publicUsers.map((u) => u.username)].sort((a, b) => b.length - a.length);
    const pattern = names.map((n) => `@${escapeRegExp(n)}`).join('|');
    const re = new RegExp(pattern, 'g');
    const parts: React.ReactNode[] = [];
    let lastIndex = 0;
    let m: RegExpExecArray | null;
    while ((m = re.exec(content)) !== null) {
      if (m.index > lastIndex) {
        parts.push(<span key={`t${lastIndex}`} style={{ whiteSpace: 'pre-wrap' }}>{content.slice(lastIndex, m.index)}</span>);
      }
      parts.push(
        <span
          key={`m${m.index}`}
          style={{ background: 'rgba(255,255,255,0.24)', borderRadius: 4, padding: '0 3px', fontWeight: 600 }}
        >
          {m[0]}
        </span>,
      );
      lastIndex = m.index + m[0].length;
    }
    if (lastIndex === 0) {
      return <span style={{ whiteSpace: 'pre-wrap' }}>{content}</span>;
    }
    parts.push(<span key={`t${lastIndex}`} style={{ whiteSpace: 'pre-wrap' }}>{content.slice(lastIndex)}</span>);
    return <>{parts}</>;
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', height: '100%' }}>
      <div style={{ padding: '8px 16px', borderBottom: '1px solid rgba(120,140,180,0.16)', background: 'rgba(14,20,32,0.6)', display: 'flex', alignItems: 'center', gap: 8, justifyContent: 'space-between' }}>
        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          <span style={{ fontWeight: 600, maxWidth: 200, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
            {nickname || accountName || 'Jcowork Agent'}
          </span>
          <span style={{ width: 8, height: 8, borderRadius: '50%', background: connected ? '#3fb950' : '#fb5e5e', boxShadow: connected ? '0 0 8px rgba(63,185,80,0.8)' : '0 0 8px rgba(251,94,94,0.7)' }} />
          {alarmActive && (
            <button
              onClick={stopAlarm}
              style={{
                padding: '4px 12px',
                borderRadius: 6,
                border: 'none',
                background: '#e53935',
                color: '#fff',
                cursor: 'pointer',
                fontSize: 12,
                fontWeight: 600,
                animation: 'pulse 1s infinite',
              }}
            >
              🔔 Stop Alarm
            </button>
          )}
        </div>
        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          <button
            onClick={toggleBroadcast}
            title={broadcastOn ? t('broadcastOnHint') : t('broadcastOffHint')}
            style={{
              padding: '4px 12px',
              borderRadius: 6,
              border: broadcastOn ? '1px solid rgba(34,211,238,0.5)' : '1px solid rgba(120,140,180,0.3)',
              background: broadcastOn ? 'rgba(34,211,238,0.12)' : 'transparent',
              color: broadcastOn ? '#22d3ee' : '#7d8db0',
              cursor: 'pointer',
              fontSize: 12,
              fontWeight: 600,
            }}
          >
            {broadcastOn ? '🔊' : '🔇'} {t('broadcastToggle')}
          </button>
          <button
            onClick={clearHistory}
            disabled={messages.length === 0}
            style={{
              padding: '4px 12px',
              borderRadius: 6,
              border: '1px solid rgba(120,140,180,0.3)',
              background: 'transparent',
              color: messages.length === 0 ? '#4a5872' : '#f08a8a',
              cursor: messages.length === 0 ? 'not-allowed' : 'pointer',
              fontSize: 12,
            }}
          >
            Clear
          </button>
        </div>
      </div>

      <div ref={scrollRef} style={{ flex: 1, overflowY: 'auto', padding: 16 }}>
        <div className="chat-messages-inner">
        {collapsedCount > 0 && (
          <div style={{ textAlign: 'center', marginBottom: 12 }}>
            <button
              onClick={() => setShowFullHistory(!showFullHistory)}
              style={{
                padding: '4px 14px',
                borderRadius: 12,
                border: '1px solid rgba(120,140,180,0.3)',
                background: 'rgba(19,27,44,0.5)',
                color: '#9cc0ff',
                cursor: 'pointer',
                fontSize: 12,
              }}
            >
              {showFullHistory
                ? `▾ ${t('collapseHistory')}`
                : `▸ ${t('expandEarlierPrefix')}${collapsedCount}${t('expandEarlierSuffix')}`}
            </button>
          </div>
        )}
        {messages.slice(historyStartIdx).map((msg, idx) => {
          const i = historyStartIdx + idx;
          const isUser = msg.role === 'user';
          const isSystem = msg.role === 'system';
          return (
            <div
              key={i}
              style={{
                marginBottom: 12,
                padding: isUser ? '8px 12px' : '12px 16px',
                borderRadius: 12,
                background: isUser
                  ? 'linear-gradient(135deg, #2f6fe4, #4f8cff)'
                  : isSystem
                    ? 'rgba(245,166,35,0.1)'
                    : 'rgba(19,27,44,0.85)',
                border: isUser ? 'none' : isSystem ? '1px solid rgba(245,166,35,0.35)' : '1px solid rgba(120,140,180,0.2)',
                boxShadow: isUser ? '0 2px 12px rgba(79,140,255,0.28)' : '0 2px 10px rgba(0,0,0,0.25)',
                color: isSystem ? '#f5c56a' : isUser ? '#fff' : '#dce7ff',
                marginLeft: isUser ? 'auto' : 0,
                marginRight: isUser ? 0 : 'auto',
                maxWidth: isUser ? '75%' : msg.content.includes('```a2ui') ? '88%' : '72%',
                lineHeight: 1.6,
                position: 'relative',
              }}
            >
              <div style={{ userSelect: 'text', WebkitUserSelect: 'text' }}>
                {msg.images && msg.images.length > 0 && (
                  <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6, marginBottom: msg.content ? 6 : 0 }}>
                    {msg.images.map((img, j) => (
                      <img
                        key={j}
                        src={img}
                        alt="attached"
                        style={{ maxWidth: 200, maxHeight: 160, borderRadius: 6, border: '1px solid rgba(255,255,255,0.2)' }}
                      />
                    ))}
                  </div>
                )}
                {isUser || isSystem ? (
                  <>
                    {isUser ? renderUserContent(msg.content) : <span style={{ whiteSpace: 'pre-wrap' }}>{msg.content}</span>}
                    {msg.details && (
                      <pre
                        style={{
                          marginTop: 8,
                          marginBottom: 0,
                          padding: '10px 12px',
                          borderRadius: 6,
                          background: 'rgba(10,15,26,0.85)',
                          border: '1px solid rgba(120,140,180,0.25)',
                          color: '#c6d2e8',
                          whiteSpace: 'pre-wrap',
                          wordBreak: 'break-word',
                          overflowX: 'auto',
                          fontSize: 12,
                          lineHeight: 1.5,
                        }}
                      >
                        {msg.details}
                      </pre>
                    )}
                  </>
                ) : (
                  <div className="markdown-body">
                    <AssistantBody
                      content={msg.content}
                      streaming={!!msg.streaming}
                      createdAt={msg.timestamp}
                      busy={streaming}
                      onEvent={handleUiEvent}
                      onReplay={replaySpeech}
                    />
                  </div>
                )}
              </div>
              {msg.streaming && <span className="cursor">|</span>}
              {/* Copy button — top-right of bubble, shown on hover */}
              {!msg.streaming && (
                <div
                  style={{
                    position: 'absolute',
                    top: 6,
                    right: 6,
                    opacity: 0,
                    transition: 'opacity 0.15s',
                  }}
                  className="msg-copy-btn"
                >
                  <DownloadButton text={msg.content} />
                  <CopyButton text={msg.content} />
                </div>
              )}
            </div>
          );
        })}
        <div ref={messagesEndRef} />
        </div>
      </div>

      {/* Daemon background tasks: live progress, cancel, full result */}
      <BackgroundTasks tasks={tasks} onCancel={cancelTask} />

      {/* CoT Status Bar - shows current processing step */}
      {statusMsg && (
        <div style={{
          padding: '6px 16px',
          background: '#1a2332',
          borderTop: '1px solid #2a3a4a',
          borderBottom: '1px solid #2a3a4a',
          fontSize: 12,
          color: '#8ab4f8',
          display: 'flex',
          alignItems: 'center',
          gap: 8,
        }}>
          <span style={{
            display: 'inline-block',
            width: 12,
            height: 12,
            border: '2px solid #8ab4f8',
            borderTopColor: 'transparent',
            borderRadius: '50%',
            animation: 'spin 0.8s linear infinite',
          }} />
          <style>{`@keyframes spin { to { transform: rotate(360deg); } }`}</style>
          {statusMsg}
        </div>
      )}

      <div style={{ padding: voiceOpen ? '12px 16px' : 16, borderTop: '1px solid rgba(120,140,180,0.16)', background: 'rgba(14,20,32,0.5)' }}>
        <ProjectScope engineSelector={!voiceOpen && engineSelector} engineStatus={!voiceOpen && engineStatus}
          project={project} conv={conversationId} token={token} visible={visible}
          streaming={streaming || voiceOpen} onChange={id => onProjectChange(id, input)} />
        {voiceOpen ? (
          <VoiceCall
            token={token}
            conversationId={conversationId}
            history={messages
              .filter((m) => (m.role === 'user' || m.role === 'assistant') && m.content.trim() && !m.streaming)
              .map((m) => ({ role: m.role, content: m.content }))}
            model={(() => {
              try {
                const saved = localStorage.getItem(`jcowork_model_${userId}`);
                if (saved) {
                  const parsed = JSON.parse(saved);
                  if (parsed.provider && parsed.model) return `${parsed.provider}:${parsed.model}`;
                }
              } catch {}
              return undefined;
            })()}
            onUserMessage={handleVoiceUser}
            onAssistantDelta={handleVoiceDelta}
            onAssistantEnd={handleVoiceEnd}
            onError={(m) => {
              setStatusMsg(m === 'MIC_DENIED' ? t('voiceMicDenied') : m === 'SCREEN_DENIED' ? t('voiceScreenDenied') : m);
              setTimeout(() => setStatusMsg(''), 5000);
            }}
            onClose={closeVoice}
            clientRefOut={voiceClientRef}
            onTaskEvent={applyTaskEvent}
            onUiAck={(ok, error) => {
              if (!ok) {
                setStatusMsg(error || 'UI event rejected');
                setTimeout(() => setStatusMsg(''), 3000);
              }
            }}
          />
        ) : (
        <>
        {/* Selected documents chips */}
        {selectedDocs.length > 0 && (
          <div style={{ marginBottom: 8 }}>
            <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}>
              {(showAllDocs ? selectedDocs : selectedDocs.slice(0, 5)).map((doc, i) => (
                <div
                  key={i}
                  style={{
                    display: 'flex',
                    alignItems: 'center',
                    gap: 4,
                    padding: '4px 4px 4px 8px',
                    borderRadius: 12,
                    background: 'rgba(79,140,255,0.12)',
                    border: '1px solid rgba(79,140,255,0.4)',
                    fontSize: 12,
                    color: '#9cc0ff',
                    maxWidth: 200,
                  }}
                  title={doc.name}
                >
                  <span style={{ fontSize: 11, flexShrink: 0 }}>
                    {doc.path.startsWith('http') ? '🔗' : getFileIcon(doc.name)}
                  </span>
                  <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', flex: 1, minWidth: 0 }}>
                    {doc.name}
                  </span>
                  <button
                    onClick={() => removeDoc(i)}
                    title="Remove this document from context"
                    style={{
                      display: 'flex',
                      alignItems: 'center',
                      justifyContent: 'center',
                      width: 16,
                      height: 16,
                      borderRadius: '50%',
                      border: 'none',
                      background: 'transparent',
                      color: '#8ab4f8',
                      cursor: 'pointer',
                      fontSize: 11,
                      lineHeight: 1,
                      padding: 0,
                      flexShrink: 0,
                      transition: 'background 0.15s, color 0.15s',
                    }}
                    onMouseEnter={e => { e.currentTarget.style.background = '#e53935'; e.currentTarget.style.color = '#fff'; }}
                    onMouseLeave={e => { e.currentTarget.style.background = 'transparent'; e.currentTarget.style.color = '#8ab4f8'; }}
                  >
                    ✕
                  </button>
                </div>
              ))}
              {selectedDocs.length > 5 && !showAllDocs && (
                <button
                  onClick={() => setShowAllDocs(true)}
                  style={{
                    padding: '4px 10px',
                    borderRadius: 12,
                    border: '1px solid #444',
                    background: 'transparent',
                    color: '#888',
                    cursor: 'pointer',
                    fontSize: 11,
                  }}
                >
                  +{selectedDocs.length - 5} more
                </button>
              )}
              {showAllDocs && selectedDocs.length > 5 && (
                <button
                  onClick={() => setShowAllDocs(false)}
                  style={{
                    padding: '4px 10px',
                    borderRadius: 12,
                    border: '1px solid #444',
                    background: 'transparent',
                    color: '#888',
                    cursor: 'pointer',
                    fontSize: 11,
                  }}
                >
                  Collapse
                </button>
              )}
            </div>
          </div>
        )}

        {/* Selected images chips */}
        {selectedImages.length > 0 && (
          <div style={{ marginBottom: 8, display: 'flex', flexWrap: 'wrap', gap: 6 }}>
            {selectedImages.map((img, i) => (
              <div
                key={i}
                style={{ position: 'relative', width: 56, height: 56, borderRadius: 8, overflow: 'hidden', border: '1px solid #2d5a8a', flexShrink: 0 }}
                title={img.name}
              >
                <img src={img.data} alt={img.name} style={{ width: '100%', height: '100%', objectFit: 'cover' }} />
                <button
                  onClick={() => removeImage(i)}
                  title="Remove this image"
                  style={{
                    position: 'absolute',
                    top: 2,
                    right: 2,
                    width: 16,
                    height: 16,
                    borderRadius: '50%',
                    border: 'none',
                    background: 'rgba(0,0,0,0.6)',
                    color: '#fff',
                    cursor: 'pointer',
                    fontSize: 10,
                    lineHeight: 1,
                    padding: 0,
                    display: 'flex',
                    alignItems: 'center',
                    justifyContent: 'center',
                  }}
                  onMouseEnter={e => { e.currentTarget.style.background = '#e53935'; }}
                  onMouseLeave={e => { e.currentTarget.style.background = 'rgba(0,0,0,0.6)'; }}
                >
                  ✕
                </button>
              </div>
            ))}
          </div>
        )}

        {/* Input row */}
        <div style={{ display: 'flex', gap: 8, alignItems: 'flex-end' }}>
          {/* Attach area: desktop shows 3 buttons; mobile folds them into a "+" menu */}
          <div
            ref={attachRef}
            style={{ position: 'relative', display: 'flex', gap: isNarrow ? 0 : 8, alignItems: 'flex-end', flexShrink: 0 }}
          >
          {!project && <>
          {/* Mobile "+" attach menu */}
          {isNarrow && (
            <>
              <button
                onClick={() => setAttachOpen(!attachOpen)}
                disabled={!connected || streaming}
                title={t('attachMenu')}
                className={`tech-icon-btn${attachOpen || selectedImages.length > 0 || selectedDocs.length > 0 ? ' tech-on' : ''}`}
                style={{
                  padding: '8px 12px',
                  fontSize: 14,
                  lineHeight: 1,
                  flexShrink: 0,
                }}
              >
                ＋
              </button>
              {attachOpen && (
                <div
                  style={{
                    position: 'absolute',
                    bottom: '100%',
                    left: 0,
                    marginBottom: 4,
                    background: '#131b2c',
                    border: '1px solid rgba(79,140,255,0.28)',
                    borderRadius: 10,
                    boxShadow: '0 8px 28px rgba(0,0,0,0.55), 0 0 18px rgba(79,140,255,0.1)',
                    padding: 4,
                    zIndex: 100,
                    minWidth: 140,
                  }}
                >
                  {([
                    ['📎', t('attachDocMenu'), () => openDocPicker()],
                    ['🔗', t('attachLinkMenu'), () => { setUrlInput(''); setShowUrlInput(true); }],
                    ['📷', t('takePhoto'), 'camera'],
                    ['🖼', t('photoLibrary'), 'gallery'],
                    ['🎙', voiceOpen ? t('voiceHangup') : t('voiceCall'), () => (voiceOpen ? closeVoice() : openVoice())],
                  ] as [string, string, string | (() => void)][]).map(([icon, label, action]) => (
                    <div
                      key={label}
                      onClick={() => {
                        setAttachOpen(false);
                        if (action === 'camera') cameraInputRef.current?.click();
                        else if (action === 'gallery') imageInputRef.current?.click();
                        else (action as () => void)();
                      }}
                      style={{ padding: '8px 10px', borderRadius: 4, cursor: 'pointer', fontSize: 13, color: '#ccc', display: 'flex', alignItems: 'center', gap: 8 }}
                      onMouseEnter={e => { e.currentTarget.style.background = 'rgba(79,140,255,0.12)'; }}
                      onMouseLeave={e => { e.currentTarget.style.background = 'transparent'; }}
                    >
                      <span>{icon}</span>
                      <span>{label}</span>
                    </div>
                  ))}
                </div>
              )}
            </>
          )}

          {/* Doc picker button */}
          <div style={{ position: 'relative' }} ref={docPickerRef}>
            {!isNarrow && (
            <button
              onClick={openDocPicker}
              disabled={!connected || streaming}
              title="Attach document from workspace"
              className={`tech-icon-btn${selectedDocs.length > 0 ? ' tech-on' : ''}`}
              style={{
                padding: '8px 10px',
                fontSize: 14,
                lineHeight: 1,
                flexShrink: 0,
              }}
            >
              📎
            </button>
            )}

            {/* Doc picker dropdown */}
            {showDocPicker && (
              <div
                style={{
                  position: 'absolute',
                  bottom: '100%',
                  left: 0,
                  marginBottom: 4,
                  width: 280,
                  maxHeight: 320,
                  background: '#131b2c',
                  border: '1px solid rgba(79,140,255,0.28)',
                  borderRadius: 10,
                  boxShadow: '0 8px 28px rgba(0,0,0,0.55), 0 0 18px rgba(79,140,255,0.1)',
                  display: 'flex',
                  flexDirection: 'column',
                  zIndex: 100,
                }}
              >
                <div style={{ padding: '8px 10px', borderBottom: '1px solid rgba(120,140,180,0.18)' }}>
                  <input
                    type="text"
                    placeholder="Search files..."
                    value={docPickerSearch}
                    onChange={e => setDocPickerSearch(e.target.value)}
                    className="tech-input"
                    style={{
                      width: '100%',
                      padding: '5px 8px',
                      borderRadius: 6,
                      fontSize: 12,
                      boxSizing: 'border-box',
                    }}
                    autoFocus
                  />
                </div>
                <div style={{ flex: 1, overflowY: 'auto', padding: '4px' }}>
                  {workspaceFilesLoading ? (
                    <div style={{ padding: 12, textAlign: 'center', color: '#555', fontSize: 12 }}>{t('loading')}</div>
                  ) : filteredFiles.length === 0 ? (
                    <div style={{ padding: 12, textAlign: 'center', color: '#555', fontSize: 12 }}>{t('noFiles')}</div>
                  ) : (
                    filteredFiles.map(f => (
                      <div
                        key={f}
                        onClick={() => selectDoc(f)}
                        style={{
                          padding: '5px 8px',
                          borderRadius: 4,
                          cursor: 'pointer',
                          fontSize: 12,
                          color: selectedDocs.some(d => d.path === f) ? '#4caf50' : '#ccc',
                          display: 'flex',
                          alignItems: 'center',
                          gap: 6,
                        }}
                        onMouseEnter={e => { e.currentTarget.style.background = 'rgba(79,140,255,0.12)'; }}
                        onMouseLeave={e => { e.currentTarget.style.background = 'transparent'; }}
                      >
                        <span>{f.endsWith('.pdf') ? '📕' : f.endsWith('.html') ? '🌐' : f.endsWith('.py') ? '🐍' : '📄'}</span>
                        <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', flex: 1 }}>{f}</span>
                        {selectedDocs.some(d => d.path === f) && <span style={{ color: '#4caf50', fontSize: 10 }}>✓</span>}
                      </div>
                    ))
                  )}
                </div>
              </div>
            )}
          </div>

          {/* URL reference button */}
          <div style={{ position: 'relative' }} ref={urlInputRef}>
            {!isNarrow && (
            <button
              onClick={() => { setShowUrlInput(!showUrlInput); setUrlInput(''); }}
              disabled={!connected || streaming || urlFetching}
              title={t('referenceUrl')}
              className="tech-icon-btn"
              style={{
                padding: '8px 10px',
                fontSize: 14,
                lineHeight: 1,
                flexShrink: 0,
              }}
            >
              {urlFetching ? '⏳' : '🔗'}
            </button>
            )}

            {/* URL input popover */}
            {showUrlInput && (
              <div
                style={{
                  position: 'absolute',
                  bottom: '100%',
                  left: 0,
                  marginBottom: 4,
                  width: 300,
                  background: '#131b2c',
                  border: '1px solid rgba(79,140,255,0.28)',
                  borderRadius: 10,
                  boxShadow: '0 8px 28px rgba(0,0,0,0.55), 0 0 18px rgba(79,140,255,0.1)',
                  padding: 12,
                  zIndex: 100,
                }}
              >
                <div style={{ fontSize: 12, color: '#7d8db0', marginBottom: 6 }}>{t('enterUrl')}</div>
                <div style={{ display: 'flex', gap: 6 }}>
                  <input
                    type="text"
                    placeholder="https://example.com/page"
                    value={urlInput}
                    onChange={e => setUrlInput(e.target.value)}
                    onKeyDown={e => { if (e.key === 'Enter') handleUrlSubmit(); }}
                    autoFocus
                    className="tech-input"
                    style={{
                      flex: 1,
                      padding: '6px 8px',
                      borderRadius: 6,
                      fontSize: 12,
                    }}
                  />
                  <button
                    onClick={handleUrlSubmit}
                    disabled={!urlInput.trim() || urlFetching}
                    className="tech-btn"
                    style={{
                      padding: '6px 12px',
                      borderRadius: 6,
                      fontSize: 12,
                      whiteSpace: 'nowrap',
                    }}
                  >
                    {urlFetching ? '...' : t('add')}
                  </button>
                </div>
              </div>
            )}
          </div>

          </>}
          {/* Image attach: gallery input (multi) + camera capture input (mobile menu) */}
          <input
            ref={imageInputRef}
            type="file"
            accept="image/*"
            multiple
            style={{ display: 'none' }}
            onChange={e => { handleImageFiles(e.target.files); e.target.value = ''; }}
          />
          <input
            ref={cameraInputRef}
            type="file"
            accept="image/*"
            capture="environment"
            style={{ display: 'none' }}
            onChange={e => { handleImageFiles(e.target.files); e.target.value = ''; }}
          />
          {(!isNarrow || project) && (
          <button
            onClick={() => imageInputRef.current?.click()}
            disabled={!connected || streaming}
            title={t('attachImage')}
            className={`tech-icon-btn${selectedImages.length > 0 ? ' tech-on' : ''}`}
            style={{
              padding: '8px 10px',
              fontSize: 14,
              lineHeight: 1,
              flexShrink: 0,
            }}
          >
            🖼
          </button>
          )}

          {/* Voice call toggle (desktop; mobile lives in the "+" menu) */}
          {!isNarrow && !project && (
          <button
            onClick={voiceOpen ? closeVoice : openVoice}
            disabled={!connected || (streaming && !voiceOpen)}
            title={voiceOpen ? t('voiceHangup') : t('voiceCall')}
            className="tech-icon-btn"
            style={{
              padding: '8px 10px',
              border: voiceOpen ? '1px solid #fb5e5e' : undefined,
              background: voiceOpen ? 'linear-gradient(135deg, #d84343, #fb5e5e)' : undefined,
              color: voiceOpen ? '#fff' : undefined,
              boxShadow: voiceOpen ? '0 0 14px rgba(251,94,94,0.4)' : undefined,
              fontSize: 14,
              lineHeight: 1,
              flexShrink: 0,
            }}
          >
            🎙
          </button>
          )}
          </div>

          {/* Text input + @mention autocomplete */}
          <div style={{ position: 'relative', flex: 1, display: 'flex', minWidth: 0 }}>
            {mentionOpen && (
              <div
                style={{
                  position: 'absolute',
                  bottom: '100%',
                  left: 0,
                  right: 0,
                  marginBottom: 4,
                  background: '#131b2c',
                  border: '1px solid rgba(79,140,255,0.28)',
                  borderRadius: 10,
                  boxShadow: '0 8px 28px rgba(0,0,0,0.55), 0 0 18px rgba(79,140,255,0.1)',
                  overflow: 'hidden',
                  zIndex: 100,
                }}
              >
                <div style={{
                  padding: '5px 10px', fontSize: 10, color: '#7d8db0',
                  textTransform: 'uppercase', letterSpacing: '0.5px',
                  borderBottom: '1px solid rgba(120,140,180,0.18)',
                }}>
                  {t('mentionHint')}
                </div>
                {mentionCandidates.map((u, idx) => (
                  <div
                    key={u.userId}
                    onMouseDown={(e) => { e.preventDefault(); selectMention(u.username); }}
                    onMouseEnter={() => setMentionIndex(idx)}
                    style={{
                      padding: '7px 10px', display: 'flex', alignItems: 'center', gap: 8,
                      cursor: 'pointer', fontSize: 13,
                      background: idx === effectiveMentionIndex ? 'rgba(79,140,255,0.16)' : 'transparent',
                      color: idx === effectiveMentionIndex ? '#dce7ff' : '#9cb0d4',
                    }}
                  >
                    <span style={{ fontSize: 12 }}>🌐</span>
                    <span style={{ flex: 1, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                      {u.username}
                    </span>
                  </div>
                ))}
              </div>
            )}
            <input
              type="text"
              value={input}
              onChange={(e) => { setInput(e.target.value); dictation.noteManualInput(e.target.value); setMentionDismissed(false); }}
              onKeyDown={(e) => {
                if (mentionOpen) {
                  if (e.key === 'ArrowDown') {
                    e.preventDefault();
                    setMentionIndex((prev) => Math.min(prev + 1, mentionCandidates.length - 1));
                    return;
                  }
                  if (e.key === 'ArrowUp') {
                    e.preventDefault();
                    setMentionIndex((prev) => Math.max(prev - 1, 0));
                    return;
                  }
                  if (e.key === 'Enter' || e.key === 'Tab') {
                    e.preventDefault();
                    selectMention(mentionCandidates[effectiveMentionIndex].username);
                    return;
                  }
                  if (e.key === 'Escape') {
                    e.preventDefault();
                    setMentionDismissed(true);
                    return;
                  }
                }
                if (e.key === 'Enter') sendMessage();
              }}
              placeholder={connected ? t('typeMessage') : t('loading')}
              disabled={!connected || streaming}
              className="tech-input"
              style={{
                flex: 1,
                padding: '9px 40px 9px 13px',
                fontSize: 14,
                minWidth: 0,
              }}
            />
            <MicButton
              listening={dictation.listening}
              disabled={!connected || !engineReady || streaming || !token}
              onClick={dictation.toggle}
            />
            {dictation.countdown != null && (
              <DictationChip seconds={dictation.countdown} onCancel={dictation.cancel} />
            )}
          </div>
          {streaming ? (
            <button
              onClick={stopGeneration}
              className="tech-btn-danger"
              style={{ padding: '9px 20px' }}
            >
              ⬛ {t('stop')}
            </button>
          ) : (
            <button
              onClick={sendMessage}
              disabled={!connected || !engineReady || (!input.trim() && selectedImages.length === 0)}
              className="tech-btn"
              style={{ padding: '9px 22px' }}
            >
              {t('send')} ➤
            </button>
          )}
        </div>
        </>
        )}
      </div>
    </div>
  );
}
