import { useState } from 'react';
import { useT } from '../i18n';

export default function SaveReplyImage({ notify }: { notify: (message: string) => void }) {
  const [saving, setSaving] = useState(false);
  const t = useT();
  const title = t(saving ? 'savingReplyImage' : 'saveReplyImage');
  return (
    <button type="button" className="save-reply-image" aria-label={title} title={title}
      disabled={saving} onClick={async e => {
        e.stopPropagation();
        const source = e.currentTarget.closest('[data-reply]')?.querySelector<HTMLElement>('[data-reply-body]');
        if (!source || saving) return;
        setSaving(true);
        try {
          const { saveReplyImage } = await import('../utils/replyImage');
          const name = await saveReplyImage(source);
          notify(name ? t('replyImageSaved') + name : t('replyImageDownload'));
        } catch (error) {
          console.error('Reply image export failed', error);
          notify(t('replyImageError'));
        } finally {
          setSaving(false);
        }
      }}>
      {saving ? '…' : (
        <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor"
          strokeWidth="1.8" strokeLinejoin="round" aria-hidden="true">
          <rect x="3" y="3" width="18" height="18" rx="3" />
          <circle cx="9" cy="9" r="1.6" />
          <path d="m3 17 5-5 4 4 4-5 5 6" />
        </svg>
      )}
    </button>
  );
}
