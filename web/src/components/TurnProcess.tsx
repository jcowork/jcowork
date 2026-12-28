import { useEffect, useState } from 'react';
import { useT } from '../i18n';
import type { TurnEvent } from '../utils/chatTurn';
import './TurnProcess.css';

export default function TurnProcess({ events, draft, running }: {
  events: TurnEvent[];
  draft: string;
  running: boolean;
}) {
  const t = useT();
  const [open, setOpen] = useState(false);
  const [position, setPosition] = useState(() => running ? 0 : events.length);
  const count = events.length + Number(!!draft);
  // Give bursts of tool events time on screen, including after completion.
  const pending = position < (running ? count - 1 : count);
  useEffect(() => {
    if (open || !pending) return;
    const timer = window.setTimeout(() => setPosition(i => i + 1), 1400);
    return () => window.clearTimeout(timer);
  }, [open, position, pending]);

  function title(event: TurnEvent) {
    switch (event.type) {
      case 'start': return t('cotCall') + event.name;
      case 'end': return t('cotResult') + event.name;
      case 'image': return t('imageHtmlConverted');
      case 'text': return t('cotProgress');
      case 'status': return event.content.trim().split('\n', 1)[0];
    }
  }
  const current = Math.min(position, count - 1);
  const label = !running && position >= count ? t('cotDone')
    : events[current] ? title(events[current]) : t('cotWorking');

  return (
    <div className="turn-process">
      <button type="button" aria-expanded={open} onClick={() => setOpen(v => !v)}>
        <span className={running ? 'turn-dot active' : 'turn-dot'} />
        <strong>CoT</strong>
        <span className="turn-title"><span key={position}>{label}</span></span>
        {count > 0 && <span className="turn-count">{current + 1}/{count}</span>}
        <svg width="14" height="14" viewBox="0 0 16 16" aria-hidden="true">
          <path d="M3 6l5 5 5-5" stroke="currentColor" strokeWidth="1.6" fill="none" />
        </svg>
      </button>
      {open && <ol>
        {!count && <li>{label}</li>}
        {events.map((event, i) => (
          <li key={i}>
            <strong>{title(event)}</strong>
            {event.content && (event.type !== 'status' || title(event) !== event.content) &&
              <pre>{event.content}</pre>}
          </li>
        ))}
        {draft && <li><strong>{t('cotWorking')}</strong><pre>{draft}</pre></li>}
      </ol>}
    </div>
  );
}
