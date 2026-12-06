// 播报 — spoken broadcast of generative-UI summaries.
//
// Uses the platform speech synthesis (zero-config, works in browser and the
// desktop WebView). The agent supplies a concise colloquial `speech` script
// per interface (≤120 chars by skill contract); the host reads it aloud when
// the interface lands, with a global mute toggle and per-card replay.
// Degrades gracefully: no synthesis support → caller shows a hint instead.

const PREF_KEY = (userId: string) => `jcowork_broadcast_${userId}`;

export function broadcastSupported(): boolean {
  return typeof window !== 'undefined' && 'speechSynthesis' in window && 'SpeechSynthesisUtterance' in window;
}

export function loadBroadcastPref(userId: string): boolean {
  try {
    const v = localStorage.getItem(PREF_KEY(userId));
    return v === null ? true : v === '1'; // on by default
  } catch {
    return true;
  }
}

export function saveBroadcastPref(userId: string, on: boolean) {
  try { localStorage.setItem(PREF_KEY(userId), on ? '1' : '0'); } catch {}
}

let cachedVoices: SpeechSynthesisVoice[] = [];
if (broadcastSupported()) {
  const refresh = () => { cachedVoices = window.speechSynthesis.getVoices(); };
  refresh();
  // Voice lists load asynchronously on some platforms.
  window.speechSynthesis.addEventListener?.('voiceschanged', refresh);
}

/// Prefer a Chinese voice; among those prefer the common female personas so
/// the broadcast persona stays consistent across machines.
function pickVoice(): SpeechSynthesisVoice | null {
  const voices = cachedVoices.length ? cachedVoices : (broadcastSupported() ? window.speechSynthesis.getVoices() : []);
  if (!voices.length) return null;
  const zh = voices.filter((v) => /^zh([-_]|$)/i.test(v.lang) || /Chinese|中文|普通话/i.test(v.name));
  const pool = zh.length ? zh : voices;
  const preferred = ['Tingting', 'Meijia', 'Sinji', 'Xiaoxiao', 'Google 普通话', 'Ting-Ting'];
  for (const name of preferred) {
    const hit = pool.find((v) => v.name.includes(name));
    if (hit) return hit;
  }
  return pool[0];
}

export class Broadcaster {
  private current: SpeechSynthesisUtterance | null = null;
  private onStateChange?: (speaking: boolean) => void;

  constructor(onStateChange?: (speaking: boolean) => void) {
    this.onStateChange = onStateChange;
  }

  get speaking(): boolean {
    return broadcastSupported() && window.speechSynthesis.speaking;
  }

  /// Speak a script, replacing anything in flight. Returns false when the
  /// platform cannot synthesize (caller degrades to a visible hint).
  speak(text: string): boolean {
    const clean = text.replace(/[*_`#>\[\]]/g, '').replace(/\s+/g, ' ').trim();
    if (!clean || !broadcastSupported()) return false;
    this.cancel();
    try {
      const u = new SpeechSynthesisUtterance(clean);
      const voice = pickVoice();
      if (voice) u.voice = voice;
      u.lang = voice?.lang || 'zh-CN';
      u.rate = 1.04;
      u.pitch = 1.0;
      u.onend = () => { if (this.current === u) { this.current = null; this.onStateChange?.(false); } };
      u.onerror = () => { if (this.current === u) { this.current = null; this.onStateChange?.(false); } };
      this.current = u;
      this.onStateChange?.(true);
      window.speechSynthesis.speak(u);
      return true;
    } catch {
      this.current = null;
      this.onStateChange?.(false);
      return false;
    }
  }

  cancel() {
    if (!broadcastSupported()) return;
    try { window.speechSynthesis.cancel(); } catch {}
    this.current = null;
    this.onStateChange?.(false);
  }
}