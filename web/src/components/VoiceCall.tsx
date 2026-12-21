// Full-duplex voice call panel (mounted inside Chat's composer area).
//
// When a call opens, the whole chat composer is replaced by this call bar:
// a status line and three round buttons — microphone (mute/unmute), camera
// (share the screen as a live JPEG stream to the realtime model) and hang-up.
// Finalized transcripts and streamed replies still render in the normal chat
// message list via onUserMessage / onAssistantDelta / onAssistantEnd, so
// voice turns persist exactly like typed ones. The mic stays live for the
// whole call (full duplex); TTS mute only gates speaker playback.

import { useEffect, useRef, useState, type CSSProperties, type MutableRefObject } from 'react';
import { useT } from '../i18n';
import { VoiceClient, type VoiceState, type VoiceHistoryMessage } from '../utils/voiceClient';

// App keeps every account's Chat mounted (hidden ones keep streaming), so a
// call left open on a hidden account would keep the mic and speaker live:
// the room hears two answers and both sessions barge-in on each other.
// One live call per browser: claiming hangs up every other mounted
// VoiceCall in this tab, and other tabs of this origin via BroadcastChannel.
const voiceBus = typeof BroadcastChannel !== 'undefined' ? new BroadcastChannel('jcowork-voice-call') : null;
interface VoicePeer { id: number; yield: () => void }
const voicePeers = new Set<VoicePeer>();
let voicePeerSeq = 1;

interface VoiceCallProps {
  token: string;
  conversationId: string;
  /** Persisted chat history sent to the voice gateway on start. */
  history: VoiceHistoryMessage[];
  model?: string;
  onUserMessage: (text: string) => void;
  onAssistantDelta: (content: string) => void;
  /** Finalize the streaming assistant message (turn done or interrupted). */
  onAssistantEnd: () => void;
  /** Surface call errors as a chat toast ('MIC_DENIED' or server message). */
  onError: (message: string) => void;
  /** Call ended (hang-up or disconnect) — Chat resyncs server history. */
  onClose: () => void;
  /** Exposes the live client so Chat can route generative-UI events
   *  through the call channel while it is open. */
  clientRefOut?: MutableRefObject<VoiceClient | null>;
  /** Generative-UI ack failures surface as a chat toast. */
  onUiAck?: (ok: boolean, error?: string) => void;
  /** Background task events arriving on the call channel. */
  onTaskEvent?: (data: Record<string, unknown>) => void;
}

function MicIcon({ muted }: { muted: boolean }) {
  return (
    <svg width="26" height="26" viewBox="0 0 24 24" fill="none" aria-hidden="true">
      <rect x="9" y="2.5" width="6" height="11" rx="3" fill="currentColor" />
      <path d="M5.5 11a6.5 6.5 0 0 0 13 0" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" />
      <path d="M12 17.5V21" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" />
      {muted && (
        <path d="M4 4l16 16" stroke="#e5484d" strokeWidth="2.2" strokeLinecap="round" />
      )}
    </svg>
  );
}

function CameraIcon() {
  return (
    <svg width="27" height="27" viewBox="0 0 24 24" fill="none" aria-hidden="true">
      <rect x="2.5" y="6" width="13" height="12" rx="2.4" fill="currentColor" />
      <path d="M16.5 10.2l4.2-2.2v8l-4.2-2.2z" fill="currentColor" />
    </svg>
  );
}

function HangupIcon() {
  return (
    <svg width="30" height="30" viewBox="0 0 24 24" fill="none" aria-hidden="true">
      <path
        d="M3.6 14.2c5.1-4.2 11.7-4.2 16.8 0 .5.4.6 1.2.2 1.7l-1.8 2.1c-.4.5-1.2.6-1.7.2l-1.8-1.2c-.3-.2-.5-.5-.6-.9l-.2-1c-2.1-.5-4.2-.5-6.2 0l-.2 1c-.1.4-.3.7-.6.9l-1.8 1.2c-.5.4-1.3.3-1.7-.2l-1.8-2.1c-.4-.5-.3-1.3.4-1.7z"
        fill="#f0443e"
      />
    </svg>
  );
}

type BtnKind = 'idle' | 'active' | 'warn';

const screenPreviewStyle: CSSProperties = {
  width: 168,
  maxHeight: 96,
  borderRadius: 12,
  border: '1px solid rgba(150,180,225,0.7)',
  boxShadow: '0 4px 12px rgba(30,60,110,0.16)',
  background: '#0b1220',
  objectFit: 'contain',
};

function callBtnStyle(kind: BtnKind): CSSProperties {
  const base: CSSProperties = {
    width: 64,
    height: 64,
    borderRadius: '50%',
    padding: 0,
    cursor: 'pointer',
    display: 'inline-flex',
    alignItems: 'center',
    justifyContent: 'center',
  };
  if (kind === 'active') {
    return {
      ...base,
      border: 'none',
      background: 'linear-gradient(135deg, #2f6fe4, #4f8cff)',
      color: '#fff',
      boxShadow: '0 6px 18px rgba(47,111,228,0.38)',
    };
  }
  if (kind === 'warn') {
    return {
      ...base,
      border: '1px solid rgba(235,120,120,0.8)',
      background: '#fff1f1',
      color: '#e5484d',
      boxShadow: '0 4px 14px rgba(229,72,77,0.18)',
    };
  }
  return {
    ...base,
    border: '1px solid rgba(190,205,230,0.65)',
    background: '#fff',
    color: '#1f2329',
    boxShadow: '0 4px 14px rgba(80,110,160,0.18)',
  };
}

export default function VoiceCall({
  token, conversationId, history, model,
  onUserMessage, onAssistantDelta, onAssistantEnd, onError, onClose,
  clientRefOut, onUiAck, onTaskEvent,
}: VoiceCallProps) {
  const t = useT();
  const [state, setState] = useState<VoiceState>('connecting');
  const [ttsMuted, setTtsMuted] = useState(false);
  const [micMuted, setMicMuted] = useState(false);
  const [sharing, setSharing] = useState(false);
  const [screenStream, setScreenStream] = useState<MediaStream | null>(null);
  const [previewUrl, setPreviewUrl] = useState<string | null>(null);
  const [partial, setPartial] = useState('');
  const clientRef = useRef<VoiceClient | null>(null);
  const previewRef = useRef<HTMLVideoElement | null>(null);
  // Callbacks may arrive from a stale client (StrictMode remount) — ignore.
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  const onErrorRef = useRef(onError);
  onErrorRef.current = onError;
  const onUiAckRef = useRef(onUiAck);
  onUiAckRef.current = onUiAck;
  const onTaskEventRef = useRef(onTaskEvent);
  onTaskEventRef.current = onTaskEvent;

  useEffect(() => {
    let client: VoiceClient;
    const current = () => clientRef.current === client;
    client = new VoiceClient(
      { token, conversationId, history, model },
      {
        onState: (s) => { if (current()) setState(s); },
        onAsrPartial: (text) => { if (current()) setPartial(text); },
        onAsrFinal: (text) => {
          if (!current()) return;
          setPartial('');
          onUserMessage(text);
        },
        onTextDelta: (content) => { if (current()) onAssistantDelta(content); },
        onTurnEnd: () => { if (current()) onAssistantEnd(); },
        onUiAck: (ok, error) => { if (current()) onUiAckRef.current?.(ok, error); },
        onTaskEvent: (data) => { if (current()) onTaskEventRef.current?.(data); },
        onScreenShare: (active, stream) => {
          if (!current()) return;
          setSharing(active);
          setScreenStream(stream);
          if (!active) setPreviewUrl(null);
        },
        onScreenPreview: (url) => { if (current()) setPreviewUrl(url); },
        onError: (message) => {
          if (!current()) return;
          onErrorRef.current(message);
          // Without a microphone there is no call — end it after the toast.
          if (message === 'MIC_DENIED') onCloseRef.current();
        },
        onClose: () => { if (current()) onCloseRef.current(); },
      },
    );
    clientRef.current = client;
    if (clientRefOut) clientRefOut.current = client;
    // Register before claiming so a concurrent claim can yield us, then
    // take over: every other live call in this browser ends right now.
    const peer: VoicePeer = {
      id: voicePeerSeq++,
      yield: () => {
        client.hangup();
        if (clientRef.current === client) onCloseRef.current();
      },
    };
    voicePeers.add(peer);
    const onBus = (ev: MessageEvent) => {
      if (ev.data?.claim !== peer.id) peer.yield();
    };
    voiceBus?.addEventListener('message', onBus);
    for (const p of voicePeers) if (p !== peer) p.yield();
    voiceBus?.postMessage({ claim: peer.id });
    client.start();
    return () => {
      voicePeers.delete(peer);
      voiceBus?.removeEventListener('message', onBus);
      if (clientRefOut?.current === client) clientRefOut.current = null;
      if (clientRef.current === client) clientRef.current = null;
      client.hangup();
    };
    // History/model are a snapshot taken when the call opens; the call must
    // not restart on every Chat re-render.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [token, conversationId]);

  // Attach the live share stream to the preview thumbnail.
  useEffect(() => {
    if (previewRef.current) previewRef.current.srcObject = screenStream;
  }, [screenStream]);

  const toggleTts = () => {
    const next = !ttsMuted;
    setTtsMuted(next);
    clientRef.current?.setTtsMuted(next);
  };

  const toggleMic = () => {
    const next = !micMuted;
    setMicMuted(next);
    clientRef.current?.setMicMuted(next);
  };

  const toggleScreen = () => {
    if (sharing) {
      clientRef.current?.stopScreenShare();
    } else {
      void clientRef.current?.startScreenShare();
    }
  };

  const hangup = () => {
    clientRef.current?.hangup();
    onClose();
  };

  let statusText: string;
  if (state === 'connecting') statusText = t('voiceConnecting');
  else if (micMuted) statusText = t('voiceMicMuted');
  else if (state === 'thinking') statusText = `${t('voiceThinking')}…`;
  else if (state === 'speaking') statusText = t('voiceSpeaking');
  else if (sharing) statusText = `${t('voiceSharingScreen')} · ${t('voiceReadyToSpeak')}`;
  else statusText = t('voiceReadyToSpeak');

  return (
    <div
      style={{
        borderRadius: 22,
        padding: '14px 16px 18px',
        background: 'linear-gradient(135deg, #eaf3ff 0%, #f7faff 48%, #e7f1ff 100%)',
        border: '1px solid rgba(168, 196, 232, 0.85)',
        boxShadow: '0 10px 28px rgba(20, 45, 90, 0.18), inset 0 1px 0 rgba(255,255,255,0.85)',
        display: 'flex',
        flexDirection: 'column',
        alignItems: 'center',
        gap: 12,
        position: 'relative',
      }}
    >
      <style>{`@keyframes voiceShareBlink { 0%,100% { opacity: 1; } 50% { opacity: 0.35; } }`}</style>

      {/* Status line + secondary TTS mute toggle */}
      <div
        style={{
          width: '100%',
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'center',
          position: 'relative',
          minHeight: 28,
        }}
      >
        <span
          style={{
            fontSize: 15,
            fontWeight: 500,
            color: '#4b5563',
            letterSpacing: 0.2,
            display: 'inline-flex',
            alignItems: 'center',
            gap: 6,
            textAlign: 'center',
          }}
        >
          {sharing && (
            <span
              title={t('voiceSharingScreen')}
              style={{
                width: 8,
                height: 8,
                borderRadius: '50%',
                background: '#2f6fe4',
                display: 'inline-block',
                animation: 'voiceShareBlink 1.4s ease-in-out infinite',
              }}
            />
          )}
          {statusText}
        </span>
        <button
          onClick={toggleTts}
          title={ttsMuted ? t('voiceTtsUnmute') : t('voiceTtsMute')}
          aria-label={ttsMuted ? t('voiceTtsUnmute') : t('voiceTtsMute')}
          style={{
            position: 'absolute',
            right: 0,
            top: '50%',
            transform: 'translateY(-50%)',
            width: 30,
            height: 30,
            borderRadius: '50%',
            border: '1px solid rgba(180,198,224,0.7)',
            background: ttsMuted ? '#ffe9e9' : 'rgba(255,255,255,0.75)',
            color: '#4b5563',
            cursor: 'pointer',
            fontSize: 14,
            display: 'inline-flex',
            alignItems: 'center',
            justifyContent: 'center',
            padding: 0,
          }}
        >
          {ttsMuted ? '🔇' : '🔊'}
        </button>
      </div>

      {/* Shared-screen preview */}
      {screenStream ? (
        <video
          ref={previewRef}
          autoPlay
          muted
          playsInline
          style={screenPreviewStyle}
        />
      ) : sharing && previewUrl ? (
        <img
          src={previewUrl}
          alt={t('voiceSharingScreen')}
          style={screenPreviewStyle}
        />
      ) : null}

      {/* Three round call controls: mic / screen share / hang up */}
      <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'center', gap: 26, marginTop: 2 }}>
        <button
          className="voice-call-btn"
          onClick={toggleMic}
          title={micMuted ? t('voiceMicUnmute') : t('voiceMicMute')}
          aria-label={micMuted ? t('voiceMicUnmute') : t('voiceMicMute')}
          aria-pressed={micMuted}
          style={callBtnStyle(micMuted ? 'warn' : 'idle')}
        >
          <MicIcon muted={micMuted} />
        </button>
        <button
          className="voice-call-btn"
          onClick={toggleScreen}
          disabled={state === 'connecting'}
          title={sharing ? t('voiceStopShare') : t('voiceShareScreen')}
          aria-label={sharing ? t('voiceStopShare') : t('voiceShareScreen')}
          aria-pressed={sharing}
          style={callBtnStyle(sharing ? 'active' : 'idle')}
        >
          <CameraIcon />
        </button>
        <button
          className="voice-call-btn"
          onClick={hangup}
          title={t('voiceHangup')}
          aria-label={t('voiceHangup')}
          style={callBtnStyle('idle')}
        >
          <HangupIcon />
        </button>
      </div>

      {/* Live speech-to-text while the user is speaking */}
      {partial && (
        <div
          style={{
            maxWidth: 560,
            maxHeight: 84,
            overflowY: 'auto',
            padding: '7px 12px',
            borderRadius: 12,
            background: 'rgba(255,255,255,0.85)',
            border: '1px solid rgba(150,180,225,0.6)',
            color: '#35465e',
            fontSize: 13,
            lineHeight: 1.5,
            textAlign: 'center',
            whiteSpace: 'pre-wrap',
            wordBreak: 'break-word',
          }}
        >
          {partial}
        </div>
      )}
    </div>
  );
}
