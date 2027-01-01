import { lazy, Suspense, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { useT } from '../i18n';
import { MarkdownPreview } from './MarkdownPreview';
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
  filePath?: string;
  publicUserId?: string;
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

export default function FeedBody({ url, original, detail = false, token, format, fallback, document: isDoc, filePath, publicUserId }: Props) {
  const t = useT();
  const root = useRef<HTMLDivElement>(null);
  const preview = useRef<HTMLDivElement>(null);
  const [data, setData] = useState<{ raw: string; more: boolean; file?: Blob }>();
  const [expanded, setExpanded] = useState(detail);
  // Undefined until measured, null when the whole document fits.
  const [height, setHeight] = useState<number | null>();
  const [failed, setFailed] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const [parsed, setParsed] = useState(false);
  const pdfAnchor = useRef<number | null>(null);
  const measurePdf = useCallback((next: number | null) => {
    pdfAnchor.current = null;
    const card = root.current?.closest('.feed-card');
    const list = card?.parentElement;
    if (card && list) {
      const bounds = card.getBoundingClientRect();
      const viewport = list.getBoundingClientRect();
      // If the reader has reached the next article, keep its top in place.
      if (bounds.top < viewport.top && bounds.bottom < viewport.bottom) {
        pdfAnchor.current = bounds.bottom;
      }
    }
    setHeight(next);
  }, []);
  useLayoutEffect(() => {
    const bottom = pdfAnchor.current;
    pdfAnchor.current = null;
    if (bottom === null || expanded) return;
    const card = root.current?.closest('.feed-card');
    if (card?.parentElement) {
      card.parentElement.scrollTop += card.getBoundingClientRect().bottom - bottom;
    }
  }, [height, expanded]);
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
    // A viewport root cannot extend past the nested list's clipping edge.
    // Use the list for both margins so a shrinking PDF can't unload and reload in a loop.
    const node = root.current!;
    const observer = new IntersectionObserver(([entry]) => {
      if (entry.isIntersecting) {
        observer.disconnect();
        void load();
      }
    }, { root: node.closest('.feed-list'), rootMargin: '400px' });
    observer.observe(node);
    return () => { observer.disconnect(); controller.abort(); };
  }, [url, original, parsed, showParsed, detail, format, token, isDoc, full, loaded, attempt]);

  // Release the PDF worker and original bytes when a collapsed card is far away.
  useEffect(() => {
    if (expanded || !data?.file) return;
    const node = root.current!;
    const observer = new IntersectionObserver(([entry]) => {
      if (!entry.isIntersecting) setData(undefined);
    }, { root: node.closest('.feed-list'), rootMargin: '1800px' });
    observer.observe(node);
    return () => observer.disconnect();
  }, [expanded, data]);

  const text = data?.raw || fallback;
  const markdown = format === 'markdown' || (parsed && format === 'pdf');
  const content = useMemo(() => {
    if (!markdown || !text) return text;
    if (format === 'markdown' && filePath) {
      return <MarkdownPreview content={text} filePath={filePath} token={token} publicUserId={publicUserId} />;
    }
    return <ResultMarkdown content={text} />;
  }, [markdown, text, format, filePath, token, publicUserId]);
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
          // Keep the same footprint while the worker starts or is evicted.
          height: !expanded && !parsed && format === 'pdf'
            ? (height === undefined ? 180 : height ?? undefined) : undefined,
        }}>
        {data?.file ? (
          <Suspense fallback={t('loading')}>
            <FeedPdf file={data.file} expanded={expanded} onHeight={expanded ? setHeight : measurePdf} onError={showParsed} />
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
      {!detail && (expanded || data?.more || typeof height === 'number') && (
        <button className="feed-toggle" aria-expanded={expanded} onClick={() => {
          if (expanded) {
            const card = root.current?.closest('.feed-card');
            const list = card?.parentElement;
            if (card && list) {
              // Keep the header and sidebar stationary when collapsing a long card.
              const offset = card.getBoundingClientRect().top - list.getBoundingClientRect().top;
              if (offset < 0) list.scrollTop += offset;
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
