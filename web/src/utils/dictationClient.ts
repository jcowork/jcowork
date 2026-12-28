// Dictation-only voice channel to the gateway's /api/voice/dictation WS.
//
// Unlike the full-duplex call (voiceClient.ts) this channel never starts an
// agent turn and never plays TTS: mic PCM (16 kHz s16le, ~40 ms binary
// frames via the shared capture worklet) goes up, `partial` / `final`
// transcripts come back, and the composer owns the text plus the send
// decision (manual send or the idle auto-send timer in useDictation).

import { WS_BASE } from '../config';
import { WORKLET_CODE } from './voiceClient';

export interface DictationCallbacks {
  /** ASR session connected; `backend` is cloud|local. */
  onReady?: (backend: string) => void;
  /** Live transcript of the utterance in progress (replaces previous). */
  onPartial?: (text: string) => void;
  /** One finished utterance — append to the committed composer text. */
  onFinal?: (text: string) => void;
  /** 'MIC_DENIED' or a server message; the session is over afterwards. */
  onError?: (message: string) => void;
  /** Socket closed (server grace window elapsed, stop, or failure). */
  onClose?: () => void;
}

export class DictationClient {
  private ws: WebSocket | null = null;
  private micStream: MediaStream | null = null;
  private captureCtx: AudioContext | null = null;
  private workletNode: AudioWorkletNode | null = null;
  private workletUrl: string | null = null;
  private closed = false;
  private ready = false;
  private stopping = false;
  private pending: ArrayBuffer[] = [];
  private timeout?: number;
  private captureTimeout?: number;
  private token: string;
  private cb: DictationCallbacks;

  constructor(token: string, cb: DictationCallbacks) {
    this.token = token;
    this.cb = cb;
  }

  /** Open the socket and start mic capture. Call from a user gesture. */
  async start(): Promise<void> {
    // WebKit may suspend contexts created after a network round trip.
    // Resume inside the click, and capture while the recognizer connects.
    try {
      const ctx = new AudioContext();
      this.captureCtx = ctx;
      if (ctx.state === 'suspended') void ctx.resume().catch(() => this.fail('CAPTURE_FAILED'));
    } catch {
      this.fail('CAPTURE_FAILED');
      return;
    }
    if (this.closed) return;
    try {
      this.micStream = await navigator.mediaDevices.getUserMedia({
        audio: { echoCancellation: true, noiseSuppression: true, autoGainControl: true },
      });
    } catch {
      this.fail('MIC_DENIED');
      return;
    }
    if (this.closed) {
      this.stopCapture();
      return;
    }

    this.captureTimeout = window.setTimeout(() => this.fail('CAPTURE_FAILED'), 5000);
    this.timeout = window.setTimeout(() => this.fail('CONNECTION_FAILED'), 25000);
    try {
      this.connect();
    } catch {
      this.fail('CONNECTION_FAILED');
      return;
    }
    try {
      await this.startCapture();
    } catch {
      if (!this.stopping) this.fail('CAPTURE_FAILED');
    }
  }

  private fail(message: string): void {
    if (this.closed) return;
    this.close();
    this.cb.onError?.(message);
  }

  private connect(): void {
    const query = `token=${encodeURIComponent(this.token)}`;
    const wsUrl = WS_BASE
      ? `${WS_BASE}/api/voice/dictation?${query}`
      : `${window.location.protocol === 'https:' ? 'wss:' : 'ws:'}//${window.location.host}/api/voice/dictation?${query}`;
    const ws = new WebSocket(wsUrl);
    this.ws = ws;

    ws.onopen = () => {
      if (!this.closed) ws.send(JSON.stringify({ type: 'start' }));
    };
    ws.onmessage = (event) => {
      if (this.closed || typeof event.data !== 'string') return;
      let data: { type?: string; text?: string; backend?: string; message?: string };
      try {
        data = JSON.parse(event.data);
      } catch {
        return;
      }
      switch (data.type) {
        case 'ready':
          if (this.ready) return;
          window.clearTimeout(this.timeout);
          this.ready = true;
          // Keep each message under 200 ms and the burst under 256 messages.
          for (let i = 0; i < this.pending.length; i += 4) {
            const frames = this.pending.slice(i, i + 4);
            const batch = new Uint8Array(frames.length * 1280);
            frames.forEach((f, j) => batch.set(new Uint8Array(f), j * 1280));
            ws.send(batch);
          }
          this.pending = [];
          if (this.stopping) ws.send(JSON.stringify({ type: 'stop' }));
          else this.cb.onReady?.(data.backend ?? '');
          break;
        case 'partial':
          this.cb.onPartial?.(data.text ?? '');
          break;
        case 'final':
          this.cb.onFinal?.(data.text ?? '');
          break;
        case 'error':
          this.fail(data.message || 'CONNECTION_FAILED');
          break;
        default:
          break;
      }
    };
    ws.onerror = () => this.fail('CONNECTION_FAILED');
    ws.onclose = () => {
      if (this.closed) return;
      if (!this.stopping) return this.fail('CONNECTION_FAILED');
      this.close();
      this.cb.onClose?.();
    };
  }

  /** Stop the mic and ask the server to endpoint + flush trailing finals.
   *  The socket stays open for the grace window so the last utterance
   *  still lands in the composer; onClose fires when the server closes. */
  stop(): void {
    if (this.stopping || this.closed) return;
    this.stopping = true;
    this.stopCapture();
    if (!this.ready && !this.pending.length) {
      this.close();
      this.cb.onClose?.();
      return;
    }
    if (this.ready && this.ws?.readyState === WebSocket.OPEN) {
      this.ws.send(JSON.stringify({ type: 'stop' }));
    }
  }

  /** Full teardown — trailing transcripts are discarded. */
  close(): void {
    this.closed = true;
    window.clearTimeout(this.timeout);
    this.pending = [];
    this.ready = false;
    this.stopCapture();
    this.ws?.close();
    this.ws = null;
  }

  private stopCapture(): void {
    window.clearTimeout(this.captureTimeout);
    this.micStream?.getTracks().forEach((t) => t.stop());
    this.micStream = null;
    this.workletNode?.disconnect();
    this.workletNode = null;
    if (this.workletUrl) {
      URL.revokeObjectURL(this.workletUrl);
      this.workletUrl = null;
    }
    const ctx = this.captureCtx;
    this.captureCtx = null;
    if (ctx && ctx.state !== 'closed') void ctx.close();
  }

  private async startCapture(): Promise<void> {
    const ctx = this.captureCtx;
    if (!this.micStream || !ctx) return;
    const url = URL.createObjectURL(new Blob([WORKLET_CODE], { type: 'application/javascript' }));
    this.workletUrl = url;
    await ctx.audioWorklet.addModule(url);
    if (this.closed || this.stopping) return;
    const source = ctx.createMediaStreamSource(this.micStream);
    const node = new AudioWorkletNode(ctx, 'pcm-capture');
    this.workletNode = node;
    node.onprocessorerror = () => this.fail('CAPTURE_FAILED');
    node.port.onmessage = (e: MessageEvent<ArrayBuffer>) => {
      if (this.closed || this.stopping) return;
      if (this.captureTimeout != null) {
        window.clearTimeout(this.captureTimeout);
        this.captureTimeout = undefined;
      }
      if (!this.ready) {
        // Batch the backlog so it fits the gateway's bounded ASR queue.
        if (this.pending.length >= 625) return this.fail('CONNECTION_FAILED');
        this.pending.push(e.data);
      } else if (this.ws?.readyState === WebSocket.OPEN) {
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
}