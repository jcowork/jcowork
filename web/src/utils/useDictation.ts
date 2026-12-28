// WeChat-style dictation state machine for a composer input.
//
// Live transcripts land directly in the input ("上屏"): partials replace the
// tentative suffix, finals commit it. Once voice text is on screen a 5s
// idle timer runs — any new transcript or the user pressing send resolves
// it; typing takes over from the mic entirely. When the timer fires the
// mic is torn down and the composer's own send runs with the current text.

import { useEffect, useRef, useState } from 'react';
import { useT } from '../i18n';
import { DictationClient } from './dictationClient';

export const AUTO_SEND_MS = 5000;

export interface DictationOptions {
  token: string;
  /** Mic usable right now (connected, not streaming, no live voice call). */
  enabled: boolean;
  readInput: () => string;
  writeInput: (value: string) => void;
  /** Runs the composer's normal send with whatever is in the input. */
  autoSend: () => void;
  onError: (message: string) => void;
}

export interface DictationControl {
  listening: boolean;
  /** Whole seconds left on the auto-send timer, null when disarmed. */
  countdown: number | null;
  toggle: () => void;
  /** Keep the text, kill the auto-send timer. */
  cancel: () => void;
  /** Manual send: commit what is on screen, mic off, no trailing finals. */
  endSession: () => void;
  /** Composer onChange: typing takes over from the mic. */
  noteManualInput: (value: string) => void;
}

export function useDictation(opts: DictationOptions): DictationControl {
  const t = useT();
  const [listening, setListening] = useState(false);
  const [countdown, setCountdown] = useState<number | null>(null);

  const optsRef = useRef(opts);
  optsRef.current = opts;
  const tRef = useRef(t);
  tRef.current = t;
  const clientRef = useRef<DictationClient | null>(null);
  const listeningRef = useRef(false);
  // Committed prefix (finals + pre-existing text) and the live partial.
  const baseRef = useRef('');
  const partialRef = useRef('');
  const deadlineRef = useRef(0);
  const tickRef = useRef<number | null>(null);

  const disarm = () => {
    if (tickRef.current != null) {
      window.clearInterval(tickRef.current);
      tickRef.current = null;
    }
    deadlineRef.current = 0;
    setCountdown(null);
  };

  const teardown = () => {
    const c = clientRef.current;
    clientRef.current = null;
    c?.close();
    listeningRef.current = false;
    setListening(false);
  };

  const fire = () => {
    disarm();
    teardown();
    optsRef.current.autoSend();
  };

  const arm = () => {
    deadlineRef.current = Date.now() + AUTO_SEND_MS;
    setCountdown(Math.ceil(AUTO_SEND_MS / 1000));
    if (tickRef.current == null) {
      tickRef.current = window.setInterval(() => {
        const left = deadlineRef.current - Date.now();
        if (left <= 0) fire();
        else setCountdown(Math.ceil(left / 1000));
      }, 200);
    }
  };

  const toggle = () => {
    if (listeningRef.current) {
      // Stop the mic now; trailing finals still land and re-arm the timer.
      listeningRef.current = false;
      setListening(false);
      clientRef.current?.stop();
      return;
    }
    if (!optsRef.current.enabled || !optsRef.current.token) return;
    disarm();
    teardown();
    baseRef.current = optsRef.current.readInput();
    partialRef.current = '';
    const client = new DictationClient(optsRef.current.token, {
      onPartial: (text) => {
        if (clientRef.current !== client) return;
        partialRef.current = text;
        optsRef.current.writeInput(baseRef.current + text);
        arm();
      },
      onFinal: (text) => {
        if (clientRef.current !== client) return;
        baseRef.current += text;
        partialRef.current = '';
        optsRef.current.writeInput(baseRef.current);
        arm();
      },
      onError: (msg) => {
        if (clientRef.current !== client) return;
        teardown();
        disarm();
        const t = tRef.current;
        optsRef.current.onError(
          msg === 'MIC_DENIED' ? t('voiceMicDenied')
          : msg === 'CAPTURE_FAILED' ? t('dictationCaptureFailed')
          : msg === 'CONNECTION_FAILED' ? t('dictationConnectionFailed')
          : msg,
        );
      },
      onClose: () => {
        if (clientRef.current !== client) return;
        clientRef.current = null;
        listeningRef.current = false;
        setListening(false);
      },
    });
    clientRef.current = client;
    listeningRef.current = true;
    setListening(true);
    void client.start();
  };

  const cancel = () => disarm();

  const endSession = () => {
    teardown();
    disarm();
  };

  const noteManualInput = (value: string) => {
    // Typing takes over: commit what is on screen, drop the mic and hand
    // the send decision fully back to the user (no surprise auto-send).
    if (listeningRef.current || clientRef.current) teardown();
    baseRef.current = value;
    partialRef.current = '';
    disarm();
  };

  // Streaming / disconnect / a live voice call revokes the mic mid-session.
  useEffect(() => {
    if (opts.enabled) return;
    teardown();
    disarm();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [opts.enabled]);

  useEffect(() => () => {
    const c = clientRef.current;
    clientRef.current = null;
    c?.close();
    if (tickRef.current != null) window.clearInterval(tickRef.current);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [opts.token]);

  return { listening, countdown, toggle, cancel, endSession, noteManualInput };
}