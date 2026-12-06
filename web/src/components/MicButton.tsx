// WeChat-style dictation controls living inside the composer field:
// a circular mic at the right edge of the input (idle = outlined glyph,
// listening = green live badge with an animated waveform), plus the
// auto-send countdown chip that floats above the field while the 5s
// idle timer runs. Both borrow the app's tech palette, not WeChat's.

import { useT } from '../i18n';
import { AUTO_SEND_MS } from '../utils/useDictation';

export function MicButton({
  listening, disabled, onClick,
}: {
  listening: boolean;
  disabled?: boolean;
  onClick: () => void;
}) {
  const t = useT();
  const label = listening ? t('dictationStop') : t('dictation');
  return (
    <button
      type="button"
      className={`mic-btn${listening ? ' mic-live' : ''}`}
      disabled={disabled}
      onClick={onClick}
      title={label}
      aria-label={label}
      aria-pressed={listening}
    >
      {listening ? (
        <span className="mic-wave" aria-hidden>
          <i /><i /><i /><i />
        </span>
      ) : (
        <svg
          width="14" height="14" viewBox="0 0 24 24" fill="none"
          stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round"
          aria-hidden
        >
          <rect x="9" y="2" width="6" height="12" rx="3" />
          <path d="M5 10v1a7 7 0 0 0 14 0v-1" />
          <path d="M12 18v4" />
        </svg>
      )}
    </button>
  );
}

export function DictationChip({ seconds, onCancel }: { seconds: number; onCancel: () => void }) {
  const t = useT();
  const pct = Math.max(0, Math.min(1, seconds / (AUTO_SEND_MS / 1000))) * 100;
  return (
    <div className="dictation-chip" role="status">
      <span className="dc-dot" aria-hidden />
      <span className="dc-label">{seconds}{t('dictationAutoSend')}</span>
      <span className="dc-track" aria-hidden>
        <span className="dc-fill" style={{ width: `${pct}%` }} />
      </span>
      <button type="button" onClick={onCancel} title={t('dictationCancelAuto')} aria-label={t('dictationCancelAuto')}>
        ✕
      </button>
    </div>
  );
}