import { lazy, Suspense, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { useT } from '../i18n';
import { ResultMarkdown } from './Schedule';
import FeedHtml from './FeedHtml';

// Older WebViews may not provide the browser APIs required by PDF.js.
function PdfFallback({ onError }: { onError: () => void }) {
  useEffect(onError, [onError]);
  return <></>;
}
const FeedPdf = lazy(() => import('./FeedPdf').catch(() => ({ default: PdfFallback })));

interface Props {
  original?: string;
  detail?: boolean;
  url: string;
  token: string;
  format: 'pdf' | 'html' | 'markdown' | 'text';
  fallback: string;
  document: boolean;
}

// Markdown headings, paragraphs and code blocks have different line heights.
// Measure the laid-out text instead of splitting the Markdown source mid-block.
function previewHeight(body: HTMLElement) {
  const top = body.getBoundingClientRect().top;
  const doc = body.ownerDocument;
  const range = doc.createRange();
  let lines = 0;
  let bottom = top;
  const walker = doc.createTreeWalker(body, NodeFilter.SHOW_TEXT | NodeFilter.SHOW_ELEMENT);
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    let rects: DOMRectList;
    if (node.nodeType === Node.ELEMENT_NODE) {
      const element = node as Element;
      if (!element.matches('img, br, hr')) continue;
      rects = element.getClientRects();
    } else {
      if (!node.textContent?.trim()) continue;
      range.selectNodeContents(node);
      rects = range.getClientRects();
    }
    for (const rect of rects) {
      // Inline emphasis and links produce multiple rectangles on one line.
      if (!rect.height) continue;
      if (rect.top >= bottom - 1) {
        if (++lines > 10) return Math.ceil((bottom + rect.top) / 2 - top);
      }
      bottom = Math.max(bottom, rect.bottom);
    }
  }
  return null;
}

export default function FeedBody({ url, original, detail = false, token, format, fallback, document: isDoc }: Props) {
  const t = useT();
  const root = useRef<HTMLDivElement>(null);
  const preview = useRef<HTMLDivElement>(null);
  const [data, setData] = useState<{ raw: string; more: boolean; file?: Blob }>();
  const [expanded, setExpanded] = useState(detail);
  const [height, setHeight] = useState<number | null>(null);
  const [failed, setFailed] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const [parsed, setParsed] = useState(false);
  const showParsed = useCallback(() => {
    setData(undefined);
    setHeight(null);
    setParsed(true);
  }, []);
  const full = expanded && !!data?.more;
  const loaded = !!data && !full;

  useEffect(() => {
    if (loaded) return;
    const controller = new AbortController();
    const load = async () => {
      try {
        const options = {
          signal: controller.signal,
          headers: token ? { Authorization: 'Bearer ' + token } : undefined,
        };
        if (original && !parsed) {
          const response = await fetch(original, options);
          if (!response.ok) throw new Error(String(response.status));
          const body = format === 'pdf' ? { file: await response.blob(), raw: '' } : { raw: await response.text() };
          if (!controller.signal.aborted) setData({ ...body, more: false });
          return;
        }
        const response = await fetch(isDoc && !full && !detail && format !== 'html'
          ? url + '&offset=0&limit=4096' : url, options);
        if (!response.ok) throw new Error(String(response.status));
        const result = await response.json();
        if (!controller.signal.aborted) {
          setData({ raw: (isDoc ? result.content : result.output) || '', more: !!result.has_more });
        }
      } catch {
        if (controller.signal.aborted) return;
        if (original && !parsed) showParsed();
        else setFailed(true);
      }
    };
    // Only request bodies near the viewport, even when the feed contains hundreds of entries.
    const observer = new IntersectionObserver(([entry]) => {
      if (entry.isIntersecting) {
        observer.disconnect();
        void load();
      }
    }, { rootMargin: '400px' });
    observer.observe(root.current!);
    return () => { observer.disconnect(); controller.abort(); };
  }, [url, original, parsed, showParsed, detail, format, token, isDoc, full, loaded, attempt]);

  // Release the PDF worker and original bytes when a collapsed card is far away.
  useEffect(() => {
    if (expanded || !data?.file) return;
    const observer = new IntersectionObserver(([entry]) => {
      if (!entry.isIntersecting) setData(undefined);
    }, { rootMargin: '1800px' });
    observer.observe(root.current!);
    return () => observer.disconnect();
  }, [expanded, data]);

  const text = data?.raw || fallback;
  const markdown = format === 'markdown' || (parsed && format === 'pdf');
  const content = useMemo(() => markdown && text ? <ResultMarkdown content={text} /> : text, [markdown, text]);
  useLayoutEffect(() => {
    const node = preview.current;
    if (!node || expanded || (format === 'pdf' && !parsed) || data?.file || format === 'html') return;
    const measure = () => setHeight(previewHeight(node));
    measure();
    // Observe the unclipped content so image loads and reflow also update the cutoff.
    const observer = new ResizeObserver(measure);
    observer.observe(node);
    return () => observer.disconnect();
  }, [content, expanded, data, format, parsed]);

  return (
    <div ref={root} className="feed-body">
      <div className={expanded ? undefined : 'feed-preview'}
        style={{
          maxHeight: expanded ? undefined : height ?? undefined,
          minHeight: !data && !failed && format === 'pdf' ? height ?? 180 : undefined,
        }}>
        {data?.file ? (
          <Suspense fallback={t('loading')}>
            <FeedPdf file={data.file} expanded={expanded} onHeight={setHeight} onError={showParsed} />
          </Suspense>
        ) : data && format === 'html' ? (
          <FeedHtml html={data.raw} onHeight={setHeight} measure={previewHeight} />
        ) : (
          <div ref={preview} className={markdown ? 'markdown-body' : 'feed-text'}>
            {content || (!data && !failed ? t('loading') : '')}
          </div>
        )}
      </div>
      {failed ? (
        <button className="feed-toggle" onClick={() => { setFailed(false); setAttempt(n => n + 1); }}>
          {t('aiSummaryRetry')}
        </button>
      ) : full ? <span>{t('loading')}</span> : null}
      {!detail && (expanded || data?.more || (data && height !== null)) && (
        <button className="feed-toggle" aria-expanded={expanded} onClick={() => {
          if (expanded) {
            const card = root.current?.closest('.feed-card');
            const list = card?.parentElement;
            if (card && list && card.getBoundingClientRect().top < list.getBoundingClientRect().top) {
              card.scrollIntoView({ block: 'start' });
            }
          }
          setFailed(false);
          setExpanded(!expanded);
        }}>
          {expanded ? t('collapse') : t('feedExpand')}
          <svg width="16" height="16" viewBox="0 0 16 16" fill="none" aria-hidden="true">
            <path d="M3 6l5 5 5-5" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" />
          </svg>
        </button>
      )}
    </div>
  );
}
