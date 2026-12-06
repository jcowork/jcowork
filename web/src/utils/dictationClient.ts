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
  private token: string;
  private cb: DictationCallbacks;

  constructor(token: string, cb: DictationCallbacks) {
    this.token = token;
    this.cb = cb;
  }

  /** Open the socket and start mic capture. Call from a user gesture. */
  async start(): Promise<void> {
    // Mic permission first so a denial fails fast before any WS traffic.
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

    const query = `token=${encodeURIComponent(this.token)}`;
    const wsUrl = WS_BASE
      ? `${WS_BASE}/api/voice/dictation?${query}`
      : `${window.location.protocol === 'https:' ? 'wss:' : 'ws:'}//${window.location.host}/api/voice/dictation?${query}`;
    const ws = new WebSocket(wsUrl);
    this.ws = ws;

    ws.onopen = () => {
      ws.send(JSON.stringify({ type: 'start' }));
    };
    ws.onmessage = (event) => {
      if (typeof event.data !== 'string') return;
      let data: { type?: string; text?: string; backend?: string; message?: string };
      try {
        data = JSON.parse(event.data);
      } catch {
        return;
      }
      switch (data.type) {
        case 'ready':
          this.ready = true;
          this.cb.onReady?.(data.backend ?? '');
          this.startCapture().catch(() => {
            this.cb.onError?.('MIC_DENIED');
            this.close();
          });
          break;
        case 'partial':
          this.cb.onPartial?.(data.text ?? '');
          break;
        case 'final':
          this.cb.onFinal?.(data.text ?? '');
          break;
        case 'error':
          this.cb.onError?.(data.message ?? 'Unknown error');
          break;
        default:
          break;
      }
    };
    ws.onclose = () => {
      this.ready = false;
      this.stopCapture();
      this.cb.onClose?.();
    };
  }

  /** Stop the mic and ask the server to endpoint + flush trailing finals.
   *  The socket stays open for the grace window so the last utterance
   *  still lands in the composer; onClose fires when the server closes. */
  stop(): void {
    this.stopCapture();
    if (this.ws?.readyState === WebSocket.OPEN) {
      this.ws.send(JSON.stringify({ type: 'stop' }));
    }
  }

  /** Full teardown — trailing transcripts are discarded. */
  close(): void {
    this.closed = true;
    this.ready = false;
    this.stopCapture();
    this.ws?.close();
    this.ws = null;
  }

  private stopCapture(): void {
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
      if (!this.ready) return;
      if (this.ws?.readyState === WebSocket.OPEN) {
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