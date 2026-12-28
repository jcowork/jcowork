// Floating quick-entry panel (Tauri "quick" window, route #/quick).
//
// Two shapes share one component:
//   • collapsed — a draggable glowing orb that stays on top of every app;
//   • expanded  — a compact assistant panel with a live agent chat.
//
// In Tauri the OS window is frameless/transparent/always-on-top and is resized
// by the `set_quick_expanded` command; in a plain browser the same widget
// floats fixed at the bottom-right corner (drag moves it inside the page).
// Login state is shared with the main window through same-origin localStorage.

import { useState, useEffect, useRef, useCallback, useMemo } from 'react';
import ReactMarkdown from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { useT } from '../i18n';
import { WS_BASE } from '../config';
import { loadAccounts, getActiveAccount, type AuthState } from '../accountStore';
import {
  type Message,
  loadConversations,
  updateConvMessages,
  touchConversation,
} from '../chatStore';
import { parseSegments } from '../utils/genUi';
import { useChatEngine } from './ChatEngine';
import ProjectScope from './ProjectScope';
import { MicButton, DictationChip } from './MicButton';
import { useDictation } from '../utils/useDictation';

const tauri = () => (window as any).__TAURI__;
const invoke = (cmd: string, args?: Record<string, unknown>) =>
  tauri()?.core?.invoke?.(cmd, args)?.catch?.((e: unknown) => console.error(cmd, e));

const EXPANDED_KEY = 'jcowork_quick_expanded';
const projectKey = (userId: string) => `jcowork_quick_project_${userId}`;

function pickAccount(): AuthState | null {
  const accounts = loadAccounts();
  if (accounts.length === 0) return null;
  const active = getActiveAccount();
  return accounts.find((a) => a.userId === active) ?? accounts[0];
}

function loadMessages(userId: string, convId: string): Message[] {
  const conv = loadConversations(userId).find((c) => c.id === convId);
  return (conv?.messages ?? []).filter((m) => !m.streaming && m.role !== 'system');
}

// Assistant body: markdown renders inline; interactive a2ui cards degrade to
// a "open in main window" link (the full card runtime lives in Chat).
function QuickBody({ content, streaming, onOpenMain }: { content: string; streaming: boolean; onOpenMain: () => void }) {
  const t = useT();
  const segments = useMemo(() => parseSegments(content, streaming), [content, streaming]);
  return (
    <>
      {segments.map((seg, i) => {
        if (seg.type === 'markdown') {
          return <div className="markdown-body" key={i}><ReactMarkdown remarkPlugins={[remarkGfm]}>{seg.text}</ReactMarkdown></div>;
        }
        if (seg.type === 'ui_pending') {
          return <div key={i} className="gui-shimmer" style={{ height: 44, margin: '4px 0' }} />;
        }
        const title = seg.type === 'ui' ? seg.desc.title : seg.title;
        return (
          <button key={i} className="qp-card-link" onClick={onOpenMain} title={t('quickCardInMain')}>
            ◈ {title || t('quickCardInMain')} ↗
          </button>
        );
      })}
    </>
  );
}

export default function QuickPanel() {
  const [account, setAccount] = useState<AuthState | null>(() => pickAccount());

  // Follow login/account changes made in the main window (same origin).
  useEffect(() => {
    const onStorage = (e: StorageEvent) => {
      if (e.key === 'jcowork_accounts' || e.key === 'jcowork_active_account' || e.key === null) {
        setAccount(pickAccount());
      }
    };
    window.addEventListener('storage', onStorage);
    return () => window.removeEventListener('storage', onStorage);
  }, []);

  return <QuickAccount key={account?.userId} account={account} />;
}

function QuickAccount({ account }: { account: AuthState | null }) {
  const userId = account?.userId ?? '';
  const [project, setProject] = useState(() => userId ? localStorage.getItem(projectKey(userId)) || '' : '');
  const [expanded, setExpanded] = useState(() => localStorage.getItem(EXPANDED_KEY) === '1');
  const isTauri = !!tauri();
  // Keep the original ordinary chat, and one independent thread per project.
  const convId = (project ? `p_${project}_` : '') + `quick_${userId}`;
  const draft = useRef('');
  // Browser-fallback drag offset (Tauri drags the OS window instead).
  const [offset, setOffset] = useState({ x: 0, y: 0 });

  // Sync the OS window size with the persisted shape on first mount.
  useEffect(() => {
    if (isTauri) invoke('set_quick_expanded', { expanded: localStorage.getItem(EXPANDED_KEY) === '1' });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Tauri quick window: strip the global page background so only the widget
  // silhouette (orb circle / rounded panel) is visible on the desktop.
  useEffect(() => {
    if (!isTauri) return;
    document.documentElement.classList.add('qp-window');
    document.body.classList.add('qp-window');
    return () => {
      document.documentElement.classList.remove('qp-window');
      document.body.classList.remove('qp-window');
    };
  }, [isTauri]);

  return <QuickSession key={convId} account={account} convId={convId} project={project}
    expanded={expanded} setExpanded={setExpanded} offset={offset} setOffset={setOffset}
    initialInput={draft.current} onProjectChange={(id, input) => {
      draft.current = input;
      localStorage.setItem(projectKey(userId), id);
      setProject(id);
    }} />;
}

type Offset = { x: number; y: number };
type SessionProps = {
  account: AuthState | null;
  project: string;
  convId: string;
  expanded: boolean;
  setExpanded: (value: boolean) => void;
  offset: Offset;
  setOffset: (update: (prev: Offset) => Offset) => void;
  initialInput: string;
  onProjectChange: (id: string, input: string) => void;
};

// Remount the socket, dictation and history together, so late events from an
// old project cannot be stored under the newly selected conversation.
function QuickSession({ account, project, convId, expanded, setExpanded, offset, setOffset,
  initialInput, onProjectChange }: SessionProps) {
  const t = useT();
  const isTauri = !!tauri();
  const userId = account?.userId ?? '';
  const token = account?.token ?? '';
  const [messages, setMessages] = useState<Message[]>(() => userId ? loadMessages(userId, convId) : []);
  const [input, setInput] = useState(initialInput);
  const [connected, setConnected] = useState(false);
  const [streaming, setStreaming] = useState(false);
  const { engine, ready: engineReady, selector: engineSelector, engineStatus } = useChatEngine(userId, token, convId, expanded, streaming);
  const [statusMsg, setStatusMsg] = useState('');
  const [quitArmed, setQuitArmed] = useState(false);
  const wsRef = useRef<WebSocket | null>(null);
  const retryRef = useRef<number | undefined>(undefined);
  const endRef = useRef<HTMLDivElement>(null);
  const taRef = useRef<HTMLTextAreaElement>(null);
  const streamingRef = useRef(streaming);
  streamingRef.current = streaming;

  const connect = useCallback(() => {
    if (!userId || !token) return;
    const base = WS_BASE || `${window.location.protocol === 'https:' ? 'wss:' : 'ws:'}//${window.location.host}`;
    const scope = project ? '&project=' + encodeURIComponent(project) : '';
    const ws = new WebSocket(`${base}/api/ws?token=${encodeURIComponent(token)}&conv=${encodeURIComponent(convId)}${scope}`);
    ws.onopen = () => {
      if (wsRef.current !== ws) { ws.close(); return; }
      setConnected(true);
      const hist = loadMessages(userId, convId)
        .filter((m) => (m.role === 'user' || m.role === 'assistant') && m.content.trim())
        .map((m) => ({ role: m.role, content: m.content, kind: m.kind }));
      if (hist.length > 0) ws.send(JSON.stringify({ type: 'load_history', history: hist }));
    };
    ws.onclose = () => {
      if (wsRef.current !== ws) return;
      setConnected(false);
      setStreaming(false);
      retryRef.current = window.setTimeout(connect, 3000);
    };
    ws.onmessage = (event) => {
      if (wsRef.current !== ws) return;
      let data: any;
      try { data = JSON.parse(event.data); } catch { return; }
      if (data.type === 'text_delta') {
        setMessages((prev) => {
          const last = prev[prev.length - 1];
          if (last?.role === 'assistant' && last.streaming) {
            return [...prev.slice(0, -1), { ...last, content: last.content + data.content }];
          }
          return [...prev, { role: 'assistant', content: data.content, timestamp: Date.now(), streaming: true } as Message];
        });
      } else if (data.type === 'done') {
        setStreaming(false);
        setStatusMsg('');
        setMessages((prev) => {
          const last = prev[prev.length - 1];
          if (last?.role === 'assistant') return [...prev.slice(0, -1), { ...last, streaming: false }];
          return prev;
        });
      } else if (data.type === 'task_resume') {
        setStreaming(true);
        setMessages((prev) => {
          const lastUser = prev.map((m) => m.role).lastIndexOf('user');
          return lastUser < 0 ? prev : prev.slice(0, lastUser + 1);
        });
      } else if (data.type === 'stopped') {
        setStreaming(false);
        setMessages((prev) => {
          const last = prev[prev.length - 1];
          if (last?.role === 'assistant' && last.streaming) return [...prev.slice(0, -1), { ...last, streaming: false }];
          return prev;
        });
      } else if (data.type === 'status') {
        setStatusMsg(data.message || '');
      } else if (data.type === 'error') {
        setStreaming(false);
        setStatusMsg(data.message || 'Error');
        setTimeout(() => setStatusMsg(''), 5000);
      } else if (data.type === 'reminder') {
        setMessages((prev) => [...prev, { role: 'system', content: `🔔 ${data.message}`, timestamp: Date.now() }]);
      }
    };
    wsRef.current = ws;
  }, [userId, token, convId, project]);

  useEffect(() => {
    setConnected(false);
    connect();
    return () => {
      window.clearTimeout(retryRef.current);
      wsRef.current?.close();
      wsRef.current = null;
    };
  }, [connect]);

  // Persist finalized turns into the shared conversation store (the quick
  // chat then also shows up in the main window's history list).
  useEffect(() => {
    if (!userId || streaming) return;
    updateConvMessages(userId, convId, messages.filter((m) => !m.streaming && m.role !== 'system'));
  }, [messages, streaming, userId, convId]);

  // Stick to the latest content.
  useEffect(() => {
    endRef.current?.scrollIntoView({ block: 'end' });
  }, [messages, statusMsg, expanded]);

  const setShape = (next: boolean) => {
    setExpanded(next);
    setQuitArmed(false);
    localStorage.setItem(EXPANDED_KEY, next ? '1' : '0');
    if (isTauri) invoke('set_quick_expanded', { expanded: next });
  };

  const openMain = () => {
    if (isTauri) invoke('show_main_window');
    else window.location.hash = '';
  };

  // Same WeChat-style dictation as the main chat composer: live transcript
  // in the textarea, 5s idle auto-send unless the user sends or types.
  const inputLiveRef = useRef(input);
  inputLiveRef.current = input;
  const sendRef = useRef<(text: string) => void>(() => {});
  const dictation = useDictation({
    token,
    enabled: connected && engineReady && !streaming && !!userId && expanded,
    readInput: () => inputLiveRef.current,
    writeInput: (v) => {
      setInput(v);
      if (taRef.current) {
        taRef.current.style.height = 'auto';
        taRef.current.style.height = Math.min(taRef.current.scrollHeight, 96) + 'px';
      }
    },
    autoSend: () => sendRef.current(inputLiveRef.current),
    onError: (m) => setStatusMsg(m),
  });

  const send = (text: string) => {
    const content = text.trim();
    if (!content || !engineReady || !connected || streamingRef.current || !userId) return;
    dictation.endSession();
    const msg: Message = { role: 'user', content, timestamp: Date.now() };
    setMessages((prev) => [...prev, msg]);
    setStreaming(true);
    updateConvMessages(userId, convId, [...messages.filter(m => !m.streaming && m.role !== 'system'), msg]);
    touchConversation(userId, convId);
    let model: string | undefined;
    try {
      const saved = localStorage.getItem(`jcowork_model_${userId}`);
      if (saved) {
        const parsed = JSON.parse(saved);
        if (parsed.provider && parsed.model) model = `${parsed.provider}:${parsed.model}`;
      }
    } catch {}
    wsRef.current?.send(JSON.stringify({ content, model, engine }));
    setInput('');
    if (taRef.current) taRef.current.style.height = 'auto';
  };

  sendRef.current = send;

  const stop = () => wsRef.current?.send(JSON.stringify({ type: 'stop' }));

  // Pointer drag with a click threshold: below 6px of movement the gesture is
  // a click (expand the orb); past it, Tauri hands the gesture to the OS window
  // drag loop, while the browser fallback translates the fixed widget.
  const beginDrag = (e: React.PointerEvent, onClick?: () => void) => {
    if (e.button !== 0) return;
    if ((e.target as HTMLElement).closest('button, textarea, input, a')) return;
    const startX = e.clientX;
    const startY = e.clientY;
    let lastX = startX;
    let lastY = startY;
    let moved = false;
    let handedOff = false;
    const cleanup = () => {
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
    };
    const move = (ev: PointerEvent) => {
      if (!moved && Math.hypot(ev.clientX - startX, ev.clientY - startY) > 6) moved = true;
      if (moved) {
        if (isTauri) {
          if (!handedOff) {
            handedOff = true;
            cleanup();
            try { tauri().window.getCurrentWindow().startDragging(); } catch (err) { console.error(err); }
          }
          return;
        }
        const dx = ev.clientX - lastX;
        const dy = ev.clientY - lastY;
        setOffset((o) => ({ x: o.x + dx, y: o.y + dy }));
      }
      lastX = ev.clientX;
      lastY = ev.clientY;
    };
    const up = () => {
      cleanup();
      if (!moved && onClick) onClick();
    };
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
  };

  const quickChips = project ? ['列出项目知识库中的文档', '总结项目资料的重点'] : [t('quickChipTodo'), t('quickChipFeed'), t('quickChipSchedule')];

  const statusDot = (
    <span
      title={connected ? t('quickOnline') : t('quickOffline')}
      style={{
        width: 8, height: 8, borderRadius: '50%', flexShrink: 0,
        background: connected ? '#3fb950' : '#fb5e5e',
        boxShadow: connected ? '0 0 8px rgba(63,185,80,0.8)' : '0 0 8px rgba(251,94,94,0.7)',
      }}
    />
  );

  // ── Collapsed orb ──
  if (!expanded) {
    const orb = (
      <div
        className="qp-orb-wrap"
        onPointerDown={(e) => beginDrag(e, () => setShape(true))}
        title={t('quickExpand')}
        role="button"
        aria-label={t('quickExpand')}
      >
        <div className="qp-orb">
          <img src="/logo.png" alt="Jcowork" draggable={false} />
        </div>
        {streaming && <div className="qp-orb-ring" />}
        {!streaming && connected && messages.length > 0 && <span className="qp-orb-badge" />}
      </div>
    );
    return isTauri
      ? (
        <div
          className="qp-root"
          onPointerDown={(e) => { if (e.target === e.currentTarget) beginDrag(e, () => setShape(true)); }}
        >
          {orb}
        </div>
      )
      : <div className="qp-float" style={{ transform: `translate(${offset.x}px, ${offset.y}px)` }}>{orb}</div>;
  }

  // ── Expanded panel ──
  const panel = (
    <div className="qp-panel">
      <div className="qp-header" onPointerDown={(e) => beginDrag(e)}>
        <img src="/logo.png" alt="" style={{ width: 20, height: 20 }} draggable={false} />
        <span style={{ fontWeight: 700, fontSize: 13.5, letterSpacing: '0.3px' }}>Jcowork</span>
        {statusDot}
        <div className="qp-header-btns">
          <button className="tech-icon-btn" onClick={openMain} title={t('quickOpenMain')} aria-label={t('quickOpenMain')}>↗</button>
          <button className="tech-icon-btn" onClick={() => setShape(false)} title={t('quickCollapse')} aria-label={t('quickCollapse')}>—</button>
          <button
            className="tech-icon-btn"
            onClick={() => {
              if (!isTauri) { setShape(false); return; }
              if (quitArmed) invoke('quit_app');
              else {
                setQuitArmed(true);
                setTimeout(() => setQuitArmed(false), 3000);
              }
            }}
            title={quitArmed ? t('quickQuitConfirm') : t('quickQuit')}
            aria-label={t('quickQuit')}
            style={quitArmed ? { borderColor: '#fb5e5e', color: '#fb5e5e', background: 'rgba(251,94,94,0.12)', width: 'auto', padding: '0 8px', fontSize: 11 } : undefined}
          >
            {quitArmed ? t('quickQuitConfirm') : '⏻'}
          </button>
        </div>
      </div>

      {!account ? (
        <div style={{ flex: 1, display: 'flex', flexDirection: 'column', alignItems: 'center', justifyContent: 'center', gap: 14, padding: 24, textAlign: 'center' }}>
          <span style={{ fontSize: 30 }}>🛰️</span>
          <span style={{ color: '#7d8db0', fontSize: 13, lineHeight: 1.7 }}>{t('quickLoginHint')}</span>
          <button className="tech-btn" style={{ padding: '8px 18px', fontSize: 13 }} onClick={openMain}>{t('quickOpenMain')}</button>
        </div>
      ) : (
        <>
          <div className="qp-msgs">
            {messages.length === 0 && !streaming && (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 8, marginTop: 6 }}>
                <div style={{ fontSize: 13, color: '#dce7ff', fontWeight: 600 }}>
                  {t('quickGreeting')}{account.username ? `，${account.username}` : ''}
                </div>
                <div style={{ fontSize: 12, color: '#7d8db0', marginBottom: 4 }}>{t('quickHintEmpty')}</div>
                {quickChips.map((chip) => (
                  <button key={chip} className="qp-chip" onClick={() => send(chip)} disabled={!connected || !engineReady}>✦ {chip}</button>
                ))}
              </div>
            )}
            {messages.map((msg, i) => (
              msg.role === 'user' ? (
                <div key={i} className="qp-bubble qp-bubble-user">{msg.content}</div>
              ) : msg.role === 'system' ? (
                <div key={i} className="qp-bubble qp-bubble-system">{msg.content}</div>
              ) : (
                <div key={i} className="qp-bubble qp-bubble-assistant">
                  <QuickBody content={msg.content} streaming={!!msg.streaming} onOpenMain={openMain} />
                  {msg.streaming && <span className="cursor">|</span>}
                </div>
              )
            ))}
            <div ref={endRef} />
          </div>

          {(statusMsg || streaming) && (
            <div className="qp-status">
              <span className="qp-stream-dot" />
              <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: streaming ? 'nowrap' : 'normal', overflowWrap: 'anywhere' }}>{statusMsg || t('quickThinking')}</span>
            </div>
          )}

          <div className="qp-scope">
            <ProjectScope engineSelector={engineSelector} engineStatus={engineStatus}
              project={project} token={token} conv={convId} visible={expanded}
              streaming={streaming || dictation.listening} onChange={id => {
                dictation.endSession();
                onProjectChange(id, input);
              }} />
          </div>
          <div className="qp-composer">
            <div style={{ position: 'relative', flex: 1, minWidth: 0, display: 'flex' }}>
              <textarea
                ref={taRef}
                className="tech-input"
                rows={1}
                value={input}
                placeholder={connected ? t('typeMessage') : t('quickOffline')}
                disabled={!connected}
                style={{ paddingRight: 40 }}
                onChange={(e) => {
                  setInput(e.target.value);
                  dictation.noteManualInput(e.target.value);
                  e.target.style.height = 'auto';
                  e.target.style.height = Math.min(e.target.scrollHeight, 96) + 'px';
                }}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && !e.shiftKey) {
                    e.preventDefault();
                    send(input);
                  }
                }}
              />
              <MicButton
                listening={dictation.listening}
                disabled={!connected || !engineReady || streaming}
                onClick={() => { setStatusMsg(''); dictation.toggle(); }}
              />
              {dictation.countdown != null && (
                <DictationChip seconds={dictation.countdown} onCancel={dictation.cancel} />
              )}
            </div>
            {streaming ? (
              <button className="tech-btn-danger" onClick={stop}>⬛ {t('stop')}</button>
            ) : (
              <button className="tech-btn" onClick={() => send(input)} disabled={!connected || !engineReady || !input.trim()}>{t('send')}</button>
            )}
          </div>
        </>
      )}
    </div>
  );

  return isTauri
    ? <div className="qp-root">{panel}</div>
    : <div className="qp-float" style={{ transform: `translate(${offset.x}px, ${offset.y}px)` }}>{panel}</div>;
}