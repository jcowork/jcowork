// Full-duplex voice call channel to the gateway's /api/voice WebSocket.
//
// Capture: getUserMedia + AudioWorklet downsamples mic audio to 16 kHz
// s16le mono and sends ~40 ms binary frames (640 samples).
// Playback: a dedicated 24 kHz AudioContext queues the base64 PCM chunks
// from `tts_audio` events back-to-back; `tts_cancel` flushes the queue.
//
// The server drives the state machine (voice_ready / user_speaking /
// asr_final / tts_audio / done); this class translates those events into
// VoiceState transitions and forwards transcripts/reply text to the UI.

import { WS_BASE } from '../config';
import type { UiEvent } from './genUi';

export type VoiceState = 'connecting' | 'listening' | 'thinking' | 'speaking';

export interface VoiceHistoryMessage {
  role: string;
  content: string;
}

export interface VoiceClientOptions {
  token: string;
  conversationId: string;
  history: VoiceHistoryMessage[];
  model?: string;
}

export interface VoiceServerEvent {
  type?: string;
  text?: string;
  content?: string;
  message?: string;
  data?: string;
  ok?: boolean;
  error?: string;
  [key: string]: unknown;
}

export interface VoiceCallbacks {
  /** Server-side call state for the call panel (speaking/listening/...). */
  onState?: (state: VoiceState) => void;
  /** Screen-share state changed (started via getDisplayMedia, or ended). */
  onScreenShare?: (active: boolean, stream: MediaStream | null) => void;
  /** Desktop-capture fallback: latest frame as a JPEG data URL (or null). */
  onScreenPreview?: (dataUrl: string | null) => void;
  /** Live (partial) speech-to-text while the user is speaking. */
  onAsrPartial?: (text: string) => void;
  onAsrFinal?: (text: string) => void;
  onTextDelta?: (content: string) => void;
  /** Reply turn finished (done) or interrupted (stopped/barge-in). */
  onTurnEnd?: () => void;
  /** Generative-UI event acknowledgement from the voice channel. */
  onUiAck?: (ok: boolean, error?: string) => void;
  /** Daemon background task events forwarded on the call channel. */
  onTaskEvent?: (data: VoiceServerEvent) => void;
  onError?: (message: string) => void;
  /** Socket closed for any reason — the call is over. */
  onClose?: () => void;
}

// Inline worklet: downsample the mic stream to 16 kHz Int16 and post
// 640-sample (~40 ms) frames. Keeps a fractional read position across
// process() calls so non-integer ratios (44.1 kHz) don't drift.
// Shared with the dictation channel (utils/dictationClient.ts).
export const WORKLET_CODE = `
class PcmCapture extends AudioWorkletProcessor {
  constructor() {
    super();
    this.ratio = sampleRate / 16000;
    this.pending = new Float32Array(0);
    this.pos = 0;
    this.out = [];
  }
  process(inputs) {
    const ch = inputs[0] && inputs[0][0];
    if (!ch) return true;
    const buf = new Float32Array(this.pending.length + ch.length);
    buf.set(this.pending);
    buf.set(ch, this.pending.length);
    let pos = this.pos;
    while (pos + this.ratio <= buf.length) {
      const start = Math.floor(pos);
      const end = Math.floor(pos + this.ratio);
      let sum = 0;
      for (let i = start; i < end; i++) sum += buf[i];
      this.out.push(sum / (end - start));
      pos += this.ratio;
    }
    const dropped = Math.floor(pos);
    this.pending = buf.slice(dropped);
    this.pos = pos - dropped;
    while (this.out.length >= 640) {
      const frame = this.out.splice(0, 640);
      const pcm = new Int16Array(640);
      for (let i = 0; i < 640; i++) {
        const v = Math.max(-1, Math.min(1, frame[i]));
        pcm[i] = v < 0 ? v * 0x8000 : v * 0x7fff;
      }
      this.port.postMessage(pcm.buffer, [pcm.buffer]);
    }
    return true;
  }
}
registerProcessor('pcm-capture', PcmCapture);
`;

export class VoiceClient {
  private opts: VoiceClientOptions;
  private cb: VoiceCallbacks;
  private ws: WebSocket | null = null;
  private ready = false;
  private ttsMuted = false;
  private closed = false;

  // Capture graph
  private micStream: MediaStream | null = null;
  private captureCtx: AudioContext | null = null;
  private workletNode: AudioWorkletNode | null = null;
  private workletUrl: string | null = null;
  private micMuted = false;
  private audioSent = false;

  // Screen sharing (camera button): display capture sampled at ~1 fps as
  // JPEG frames and forwarded to the realtime model's image buffer.
  private screenStream: MediaStream | null = null;
  private screenVideo: HTMLVideoElement | null = null;
  private screenCanvas: HTMLCanvasElement | null = null;
  private screenTimer: number | null = null;
  private screenSharing = false;
  // Tauri/WKWebView has no getDisplayMedia: fall back to the desktop
  // command that screenshots the display via the OS (returns base64 JPEG).
  private nativeScreenInvoke: ((cmd: string) => Promise<unknown>) | null = null;
  private nativeScreenBusy = false;

  // Playback graph (24 kHz PCM from the TTS stream)
  private playCtx: AudioContext | null = null;
  private nextPlayTime = 0;
  private activeSources = new Set<AudioBufferSourceNode>();
  private turnDone = false;
  // An agent turn is in flight on this channel (utterance or UI action).
  private turnRunning = false;

  constructor(opts: VoiceClientOptions, cb: VoiceCallbacks) {
    this.opts = opts;
    this.cb = cb;
  }

  /** Open the socket and start mic capture. Call from a user gesture. */
  async start(): Promise<void> {
    this.cb.onState?.('connecting');
    this.audioSent = false;
    this.micMuted = false;

    // Mic permission first so a denial fails fast before any WS traffic.
    // On denial the overlay stays open showing the error banner — closing it
    // here would make the failure look like an unresponsive button.
    try {
      this.micStream = await navigator.mediaDevices.getUserMedia({
        audio: { echoCancellation: true, noiseSuppression: true, autoGainControl: true },
      });
    } catch {
      this.cb.onError?.('MIC_DENIED');
      return;
    }
    if (this.closed) {
      this.micStream.getTracks().forEach((t) => t.stop());
      return;
    }

    let wsUrl: string;
    const query = `token=${encodeURIComponent(this.opts.token)}&conv=${encodeURIComponent(this.opts.conversationId)}`;
    if (WS_BASE) {
      wsUrl = `${WS_BASE}/api/voice?${query}`;
    } else {
      const protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
      wsUrl = `${protocol}//${window.location.host}/api/voice?${query}`;
    }
    const ws = new WebSocket(wsUrl);
    this.ws = ws;

    ws.onopen = () => {
      ws.send(JSON.stringify({
        type: 'start',
        history: this.opts.history,
        model: this.opts.model,
      }));
      this.startCapture().catch(() => {
        this.cb.onError?.('MIC_DENIED');
        this.hangup();
      });
    };
    ws.onmessage = (event) => {
      if (typeof event.data !== 'string') return;
      let data: VoiceServerEvent;
      try {
        data = JSON.parse(event.data);
      } catch {
        return;
      }
      this.handleEvent(data);
    };
    ws.onclose = () => {
      if (this.closed) return;
      this.closed = true;
      this.teardownMedia();
      this.cb.onClose?.();
    };
    ws.onerror = () => {
      // onclose follows and reports the teardown.
    };
  }

  /** Gate speaker playback only — the mic stays live so barge-in works. */
  setTtsMuted(muted: boolean) {
    this.ttsMuted = muted;
    if (muted) {
      this.stopSources();
      this.maybeIdle();
    }
  }

  /** Mute/unmute the microphone without dropping the duplex session. */
  setMicMuted(muted: boolean) {
    this.micMuted = muted;
    this.micStream?.getAudioTracks().forEach((t) => { t.enabled = !muted; });
  }

  isScreenSharing(): boolean {
    return this.screenSharing;
  }

  /** Share the screen: getDisplayMedia → JPEG frames at ~1 fps sent over
   *  the call WS as `screen_frame` (realtime `input_image_buffer.append`).
   *  In the Tauri webview (no getDisplayMedia) uses the native capture command. */
  async startScreenShare(): Promise<void> {
    if (this.closed || this.screenSharing) return;
    const md = navigator.mediaDevices;
    if (md?.getDisplayMedia) {
      try {
        const stream = await md.getDisplayMedia({
          video: { frameRate: { ideal: 5, max: 10 } },
          audio: false,
        });
        if (this.closed) {
          stream.getTracks().forEach((t) => t.stop());
          return;
        }
        this.beginBrowserScreenShare(stream);
        return;
      } catch {
        // WKWebView may expose the method but reject; try the native path
        // before reporting failure.
      }
    }
    const tauri = (window as unknown as {
      __TAURI__?: { core?: { invoke?: (cmd: string) => Promise<unknown> } };
    }).__TAURI__;
    const invoke = tauri?.core?.invoke;
    if (invoke) {
      this.startNativeScreenShare(invoke);
      return;
    }
    this.cb.onError?.('SCREEN_DENIED');
  }

  private beginBrowserScreenShare(stream: MediaStream) {
    const track = stream.getVideoTracks()[0];
    if (!track) {
      stream.getTracks().forEach((t) => t.stop());
      this.cb.onError?.('SCREEN_DENIED');
      return;
    }
    this.screenStream = stream;
    this.screenSharing = true;
    const video = document.createElement('video');
    video.muted = true;
    video.playsInline = true;
    video.srcObject = stream;
    this.screenVideo = video;
    void video.play().catch(() => {});
    track.addEventListener('ended', () => {
      if (this.screenSharing) this.stopScreenShare();
    });
    if (this.ws?.readyState === WebSocket.OPEN) {
      this.ws.send(JSON.stringify({ type: 'screen_share', active: true }));
    }
    this.cb.onScreenShare?.(true, stream);
    // Grab the first frame immediately, then once per second (API guidance).
    this.captureScreenFrame();
    this.screenTimer = window.setInterval(() => this.captureScreenFrame(), 1000);
  }

  private startNativeScreenShare(invoke: (cmd: string) => Promise<unknown>) {
    this.nativeScreenInvoke = invoke;
    this.nativeScreenBusy = false;
    this.screenSharing = true;
    if (this.ws?.readyState === WebSocket.OPEN) {
      this.ws.send(JSON.stringify({ type: 'screen_share', active: true }));
    }
    this.cb.onScreenShare?.(true, null);
    void this.captureNativeScreenFrame();
    this.screenTimer = window.setInterval(() => { void this.captureNativeScreenFrame(); }, 1000);
  }

  private async captureNativeScreenFrame() {
    const invoke = this.nativeScreenInvoke;
    // The realtime API requires at least one mic audio frame before images.
    if (!this.screenSharing || !invoke || this.nativeScreenBusy || !this.audioSent || this.closed) return;
    this.nativeScreenBusy = true;
    try {
      const data = await invoke('capture_screen_frame');
      if (typeof data !== 'string' || !data || this.closed || !this.screenSharing) return;
      if (this.ws?.readyState === WebSocket.OPEN) {
        this.ws.send(JSON.stringify({ type: 'screen_frame', data }));
      }
      this.cb.onScreenPreview?.(`data:image/jpeg;base64,${data}`);
    } catch (e) {
      const msg = typeof e === 'string' ? e : '';
      if (msg === 'SCREEN_PERMISSION' || msg === 'SCREEN_DENIED') {
        this.stopScreenShare();
        this.cb.onError?.('SCREEN_DENIED');
      }
      // Other transient capture errors: keep the share alive and retry next tick.
    } finally {
      this.nativeScreenBusy = false;
    }
  }

  stopScreenShare() {
    if (!this.screenSharing && !this.screenStream) return;
    this.screenSharing = false;
    if (this.screenTimer != null) {
      window.clearInterval(this.screenTimer);
      this.screenTimer = null;
    }
    if (this.ws?.readyState === WebSocket.OPEN) {
      this.ws.send(JSON.stringify({ type: 'screen_share', active: false }));
    }
    this.nativeScreenInvoke = null;
    this.nativeScreenBusy = false;
    this.screenStream?.getTracks().forEach((t) => t.stop());
    this.screenStream = null;
    if (this.screenVideo) {
      this.screenVideo.srcObject = null;
      this.screenVideo = null;
    }
    this.screenCanvas = null;
    this.cb.onScreenPreview?.(null);
    this.cb.onScreenShare?.(false, null);
  }

  private captureScreenFrame() {
    const video = this.screenVideo;
    // The realtime API requires at least one mic audio frame before images.
    if (!this.screenSharing || !video || !this.audioSent || this.closed) return;
    const vw = video.videoWidth;
    const vh = video.videoHeight;
    if (!vw || !vh) return;
    if (!this.screenCanvas) this.screenCanvas = document.createElement('canvas');
    const canvas = this.screenCanvas;
    const scale = Math.min(1, 1280 / vw, 720 / vh);
    const w = Math.max(2, Math.round(vw * scale));
    const h = Math.max(2, Math.round(vh * scale));
    if (canvas.width !== w || canvas.height !== h) {
      canvas.width = w;
      canvas.height = h;
    }
    const ctx = canvas.getContext('2d');
    if (!ctx) return;
    ctx.drawImage(video, 0, 0, w, h);
    // Keep raw JPEG under ~190 KB so base64 stays below the 256 KB limit.
    const attempt = (quality: number) => {
      canvas.toBlob((blob) => {
        if (!blob || this.closed || !this.screenSharing) return;
        if (blob.size > 190 * 1024 && quality > 0.35) {
          attempt(quality - 0.12);
          return;
        }
        if (blob.size > 190 * 1024) return;
        const reader = new FileReader();
        reader.onload = () => {
          const result = typeof reader.result === 'string' ? reader.result : '';
          const comma = result.indexOf(',');
          if (comma < 0 || this.closed || !this.screenSharing) return;
          if (this.ws?.readyState === WebSocket.OPEN) {
            this.ws.send(JSON.stringify({ type: 'screen_frame', data: result.slice(comma + 1) }));
          }
        };
        reader.readAsDataURL(blob);
      }, 'image/jpeg', quality);
    };
    attempt(0.72);
  }

  /** Whether an agent turn is in flight on the call (blocks new UI actions). */
  isTurnRunning(): boolean {
    return this.turnRunning;
  }

  /** Generative-UI interaction during the call: value/context update the
   *  shared conversation state; action runs a spoken turn on this channel. */
  sendUiEvent(evt: UiEvent, model?: string): boolean {
    if (this.closed || this.ws?.readyState !== WebSocket.OPEN) return false;
    this.ws.send(JSON.stringify({ type: 'ui_event', event: evt, model }));
    return true;
  }

  /** End the call: tell the server, then release mic + playback.
   *  Does NOT fire onClose — the initiator already knows; onClose is reserved
   *  for unexpected/server-side disconnects. */
  hangup() {
    if (this.closed) return;
    this.closed = true;
    try {
      if (this.ws?.readyState === WebSocket.OPEN) {
        this.ws.send(JSON.stringify({ type: 'stop' }));
      }
      this.ws?.close();
    } catch {}
    this.ws = null;
    this.teardownMedia();
  }

  // ── Server events ──

  private handleEvent(data: VoiceServerEvent) {
    switch (data.type) {
      case 'voice_ready':
        this.ready = true;
        this.cb.onState?.('listening');
        break;
      case 'user_speaking':
        // Barge-in: the previous reply (if any) is cut short.
        this.turnRunning = false;
        this.flushPlayback();
        this.cb.onTurnEnd?.();
        this.cb.onState?.('listening');
        break;
      case 'asr_partial':
        this.cb.onAsrPartial?.(data.text ?? '');
        break;
      case 'asr_final':
        this.turnDone = false;
        this.turnRunning = true;
        this.cb.onAsrFinal?.(data.text ?? '');
        this.cb.onState?.('thinking');
        break;
      case 'ui_turn':
        // A generative-UI action started a turn on the call: surface the
        // canonical action message as the user bubble, same as an utterance.
        this.turnDone = false;
        this.turnRunning = true;
        this.cb.onAsrFinal?.(data.text ?? '');
        this.cb.onState?.('thinking');
        break;
      case 'ui_event_ack':
        this.cb.onUiAck?.(data.ok !== false, data.error);
        break;
      case 'asr_ignored':
        // Semantic gate dropped the utterance (mic noise / meaningless):
        // clear the partial bubble and keep listening; no agent turn starts.
        this.cb.onAsrPartial?.('');
        this.cb.onState?.('listening');
        break;
      case 'text_delta':
        this.cb.onTextDelta?.(data.content ?? '');
        break;
      case 'tts_audio':
        if (data.data && !this.ttsMuted) {
          this.playPcm(data.data);
          this.cb.onState?.('speaking');
        }
        break;
      case 'tts_cancel':
        this.flushPlayback();
        break;
      case 'done':
        this.turnDone = true;
        this.turnRunning = false;
        this.cb.onTurnEnd?.();
        this.maybeIdle();
        break;
      case 'stopped':
        this.turnDone = true;
        this.turnRunning = false;
        this.flushPlayback();
        this.cb.onTurnEnd?.();
        this.cb.onState?.('listening');
        break;
      case 'error':
        this.cb.onError?.(data.message ?? 'Unknown error');
        break;
      case 'task_update':
      case 'task_result':
      case 'task_list':
      case 'task_cancel_ack':
        // Daemon background task events (task panel + persisted notices).
        this.cb.onTaskEvent?.(data);
        break;
      default:
        // status / tool_call_* etc. — not surfaced in the call UI.
        break;
    }
  }

  // ── Capture ──

  private async startCapture() {
    if (!this.micStream) return;
    const ctx = new AudioContext();
    this.captureCtx = ctx;
    if (ctx.state === 'suspended') await ctx.resume();
    const url = URL.createObjectURL(new Blob([WORKLET_CODE], { type: 'application/javascript' }));
    this.workletUrl = url;
    await ctx.audioWorklet.addModule(url);
    if (this.closed) return;
    const source = ctx.createMediaStreamSource(this.micStream);
    const node = new AudioWorkletNode(ctx, 'pcm-capture');
    this.workletNode = node;
    node.port.onmessage = (e: MessageEvent<ArrayBuffer>) => {
      if (!this.ready || this.micMuted) return;
      if (this.ws?.readyState === WebSocket.OPEN) {
        this.audioSent = true;
        this.ws.send(e.data);
      }
    };
    // Worklets only run when pulled by the destination; a zero-gain node
    // keeps the graph live without echoing the mic to the speakers.
    const sink = ctx.createGain();
    sink.gain.value = 0;
    source.connect(node);
    node.connect(sink);
    sink.connect(ctx.destination);
  }

  // ── Playback ──

  private playPcm(base64: string) {
    if (this.ttsMuted) return;
    let bytes: Uint8Array;
    try {
      const bin = atob(base64);
      bytes = new Uint8Array(bin.length);
      for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    } catch {
      return;
    }
    if (bytes.length < 2) return;
    if (!this.playCtx || this.playCtx.state === 'closed') {
      this.playCtx = new AudioContext({ sampleRate: 24000 });
      this.nextPlayTime = 0;
    }
    const ctx = this.playCtx;
    if (ctx.state === 'suspended') ctx.resume();
    const samples = new Int16Array(bytes.buffer, bytes.byteOffset, Math.floor(bytes.length / 2));
    const buffer = ctx.createBuffer(1, samples.length, 24000);
    const channel = buffer.getChannelData(0);
    for (let i = 0; i < samples.length; i++) channel[i] = samples[i] / 0x8000;
    const source = ctx.createBufferSource();
    source.buffer = buffer;
    source.connect(ctx.destination);
    const startAt = Math.max(ctx.currentTime + 0.02, this.nextPlayTime);
    source.start(startAt);
    this.nextPlayTime = startAt + buffer.duration;
    this.activeSources.add(source);
    source.onended = () => {
      this.activeSources.delete(source);
      this.maybeIdle();
    };
  }

  /** Reply text is done and the audio queue drained → back to listening. */
  private maybeIdle() {
    if (this.closed) return;
    if (this.turnDone && this.activeSources.size === 0) {
      this.cb.onState?.('listening');
    }
  }

  private flushPlayback() {
    this.stopSources();
    this.turnDone = false;
  }

  private stopSources() {
    this.activeSources.forEach((s) => {
      try { s.onended = null; s.stop(); } catch {}
    });
    this.activeSources.clear();
    this.nextPlayTime = 0;
  }

  private teardownMedia() {
    this.stopScreenShare();
    this.flushPlayback();
    this.ready = false;
    this.audioSent = false;
    if (this.workletNode) {
      this.workletNode.port.onmessage = null;
      this.workletNode.disconnect();
      this.workletNode = null;
    }
    if (this.workletUrl) {
      URL.revokeObjectURL(this.workletUrl);
      this.workletUrl = null;
    }
    this.micStream?.getTracks().forEach((t) => t.stop());
    this.micStream = null;
    this.captureCtx?.close().catch(() => {});
    this.captureCtx = null;
    this.playCtx?.close().catch(() => {});
    this.playCtx = null;
  }
}