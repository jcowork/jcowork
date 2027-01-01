import { useState, useEffect, useRef, useCallback } from 'react';
import { useT } from '../i18n';
import FeedBody from './FeedBody';
import { MarkdownPreview } from './MarkdownPreview';
import { ResultMarkdown } from './Schedule';
import { buildDocUrl, openStandaloneDoc } from '../utils/docUrl';

/** Feed items per source page request. */
const PAGE = 20;
/** Items merged before the first paint (≈2+ phone screens). */
const INITIAL_TARGET = 30;
/** Characters fetched per page when previewing a document. */
const DOC_PAGE = 30000;

interface FeedTaskItem {
  type: 'task';
  id: string;
  job_id: string;
  job_name: string | null;
  prompt: string | null;
  excerpt: string;
  /** AI teaser summary; empty until the backend generates it. */
  summary?: string;
  status: string;
  executed_at: string;
}

interface FeedDocItem {
  type: 'document';
  file_path: string;
  dir_path: string;
  filename: string;
  content_type: string;
  size: number;
  snippet: string;
  /** AI teaser summary; empty until the backend generates it. */
  summary?: string;
  /** Owner-marked public flag (share eligibility). */
  is_public?: boolean;
  indexed_at: string;
}

interface FeedRsiItem {
  type: 'rsi';
  id: string;
  role: string;
  status: string;
  /** The run's final reply, used as the card teaser. */
  summary: string;
  period_start: string;
  period_end: string;
  created_at: string;
}

type FeedItem = FeedTaskItem | FeedDocItem | FeedRsiItem;

/** Feed category tabs; articles (documents) is the default view. */
type FeedFilter = 'all' | 'document' | 'task' | 'rsi';

interface FeedSource {
  key: string;
  userId: string;
  username: string;
  isLocal: boolean;
  endpoint: string;
  token: string;
  items: FeedItem[];
  ptr: number;
  nextOffset: number;
  exhausted: boolean;
  error: boolean;
}

interface AiFeedProps {
  /** All locally signed-in accounts (each contributes its own /api/feed). */
  accounts: { userId: string; username: string; token: string }[];
  /** Token used for public-user feed requests; null when signed out. */
  activeToken: string | null;
  /** Public accounts visible to the viewer (also fetched for guests). */
  publicUsers: { userId: string; username: string }[];
  /** Signed-out mode: when set, the header offers a sign-in entry. */
  onLogin?: () => void;
}

interface FeedEntry {
  item: FeedItem;
  source: FeedSource;
}

const itemTime = (item: FeedItem): number => {
  const t = Date.parse(itemRawTime(item));
  return Number.isNaN(t) ? 0 : t;
};

/** The update timestamp each category sorts by (newest first). */
const itemRawTime = (item: FeedItem): string =>
  item.type === 'task' ? item.executed_at : item.type === 'document' ? item.indexed_at : item.created_at;

function isMarkdown(item: FeedDocItem) {
  return /\.(md|markdown|mdown|mkd)$/i.test(item.filename) || /^(?:text\/)?(?:x-)?markdown(?:;|$)/i.test(item.content_type);
}

function originalFormat(item: FeedDocItem) {
  if (/\.pdf$/i.test(item.filename) || /^(application\/)?pdf(?:;|$)/i.test(item.content_type)) return 'pdf';
  if (/\.html?$/i.test(item.filename) || /^(text\/)?html(?:;|$)/i.test(item.content_type)) return 'html';
}

function originalUrl({ item, source }: FeedEntry) {
  if (item.type !== 'document' || !originalFormat(item)) return;
  const prefix = source.isLocal ? '/api/workspace' : `/api/public-users/${source.userId}/documents`;
  return `${prefix}/download?path=${encodeURIComponent(item.file_path)}`;
}

function bodyUrl({ item, source }: FeedEntry) {
  if (item.type === 'rsi') return `/api/rsi/reports/${item.id}`;
  const prefix = source.isLocal ? '/api' : `/api/public-users/${source.userId}`;
  if (item.type === 'task') return `${prefix}/feed/results/${item.id}`;
  const path = source.isLocal ? 'workspace/index' : 'documents';
  return `${prefix}/${path}/content?path=${encodeURIComponent(item.file_path)}`;
}

const avatarHue = (name: string): number => {
  let h = 0;
  for (let i = 0; i < name.length; i++) h = (h * 31 + name.charCodeAt(i)) % 360;
  return h;
};

const formatFeedTime = (iso: string): string => {
  const t = Date.parse(iso);
  if (Number.isNaN(t)) return iso;
  const d = new Date(t);
  const now = new Date();
  const pad = (n: number) => String(n).padStart(2, '0');
  const hm = `${pad(d.getHours())}:${pad(d.getMinutes())}`;
  if (d.toDateString() === now.toDateString()) return hm;
  const sameYear = d.getFullYear() === now.getFullYear();
  return `${sameYear ? '' : d.getFullYear() + '/'}${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${hm}`;
};

const formatSize = (bytes: number): string => {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
};

interface TaskDetailData {
  output: string;
  status: string;
  executed_at: string;
  job_name: string | null;
  prompt: string | null;
}

/**
 * The mobile "AI头条" tab: a merged, time-sorted stream of periodic-task
 * results and documents from every locally signed-in account (their own
 * data) and every public user (public data), loaded incrementally.
 *
 * Merging is an exact k-way merge: items are taken one at a time from the
 * source with the newest buffered head; when a source's buffer runs dry but
 * has more pages, the next page is fetched before the merge continues.
 */
export default function AiFeed({ accounts, activeToken, publicUsers, onLogin }: AiFeedProps) {
  const t = useT();
  const sourcesRef = useRef<FeedSource[]>([]);
  const entriesRef = useRef<FeedEntry[]>([]);
  const targetRef = useRef(0);
  const ensuringRef = useRef(false);
  const [entries, setEntries] = useState<FeedEntry[]>([]);
  const [busy, setBusy] = useState(false);
  const [sourceStats, setSourceStats] = useState<{ failed: FeedSource[]; allDone: boolean }>({
    failed: [],
    allDone: false,
  });
  const [detail, setDetail] = useState<FeedEntry | null>(null);
  const [linkCopied, setLinkCopied] = useState(false);
  // Category tab; the ref mirrors it so the merge loop counts visible items
  // without re-creating its callback on every tab switch.
  const [filter, setFilter] = useState<FeedFilter>('document');
  const filterRef = useRef<FeedFilter>('document');
  const listRef = useRef<HTMLDivElement>(null);

  // ── Task detail state ──
  const [taskDetail, setTaskDetail] = useState<TaskDetailData | null>(null);
  const [taskDetailLoading, setTaskDetailLoading] = useState(false);
  const [taskDetailError, setTaskDetailError] = useState('');

  // ── Document detail state ──
  const [docContent, setDocContent] = useState('');
  const [docNextOffset, setDocNextOffset] = useState<number | null>(null);
  const [docLoading, setDocLoading] = useState(false);
  const [docError, setDocError] = useState('');

  // ── Document AI summary state ──
  const [docSummary, setDocSummary] = useState('');
  const [docSummaryLoading, setDocSummaryLoading] = useState(false);
  const [docSummaryError, setDocSummaryError] = useState('');
  /** Identifies the latest summary request so stale responses are dropped. */
  const summaryReqRef = useRef(0);

  const fetchPage = useCallback(async (source: FeedSource): Promise<void> => {
    try {
      const res = await fetch(`${source.endpoint}?offset=${source.nextOffset}&limit=${PAGE}`, {
        headers: source.token ? { Authorization: `Bearer ${source.token}` } : undefined,
      });
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      const data = await res.json();
      const items: FeedItem[] = Array.isArray(data.items) ? data.items : [];
      source.items = source.items.concat(items);
      source.nextOffset = Number(data.next_offset) || source.nextOffset + items.length;
      source.exhausted = !data.has_more;
      source.error = false;
    } catch {
      source.error = true;
      source.exhausted = true; // stop auto-retrying a failing source
    }
  }, []);

  /** Grow the merged stream until at least `n` items exist (or all sources
   *  are exhausted). Concurrent calls coalesce through `targetRef`. */
  const ensureCount = useCallback(
    async (n: number): Promise<void> => {
      if (targetRef.current >= n) return;
      targetRef.current = Math.max(targetRef.current, n);
      if (ensuringRef.current) return;
      ensuringRef.current = true;
      setBusy(true);
      try {
        while (true) {
          if (visibleCount(entriesRef.current) >= targetRef.current) break;
          const needFetch = sourcesRef.current.filter(
            (s) => s.ptr >= s.items.length && !s.exhausted && !s.error,
          );
          if (needFetch.length > 0) {
            await Promise.all(needFetch.map((s) => fetchPage(s)));
            continue;
          }
          const avail = sourcesRef.current.filter((s) => s.ptr < s.items.length);
          if (avail.length === 0) break; // every source is done or failed
          let best = avail[0];
          let bestT = itemTime(best.items[best.ptr]);
          for (const s of avail) {
            const t2 = itemTime(s.items[s.ptr]);
            if (t2 > bestT) {
              best = s;
              bestT = t2;
            }
          }
          entriesRef.current = [...entriesRef.current, { item: best.items[best.ptr], source: best }];
          best.ptr++;
        }
      } finally {
        ensuringRef.current = false;
        setBusy(false);
        setEntries(entriesRef.current);
        setSourceStats({
          failed: sourcesRef.current.filter((s) => s.error),
          allDone:
            sourcesRef.current.length > 0 &&
            sourcesRef.current.every((s) => s.exhausted || s.error),
        });
        if (visibleCount(entriesRef.current) < targetRef.current) {
          void ensureCount(targetRef.current);
        }
      }
    },
    [fetchPage],
  );

  /** Rebuild the source set (accounts / public users changed) and reload. */
  const reload = useCallback(() => {
    const localIds = new Set(accounts.map((a) => a.userId));
    const sources: FeedSource[] = accounts.map((a) => ({
      key: `acct:${a.userId}`,
      userId: a.userId,
      username: a.username,
      isLocal: true,
      endpoint: '/api/feed',
      token: a.token,
      items: [],
      ptr: 0,
      nextOffset: 0,
      exhausted: false,
      error: false,
    }));
    for (const u of publicUsers) {
      // A user that is also signed in locally is already covered by their
      // own /api/feed (which includes private documents) — skip the public copy.
      if (localIds.has(u.userId)) continue;
      sources.push({
        key: `pub:${u.userId}`,
        userId: u.userId,
        username: u.username,
        isLocal: false,
        endpoint: `/api/public-users/${u.userId}/feed`,
        token: activeToken ?? '',
        items: [],
        ptr: 0,
        nextOffset: 0,
        exhausted: false,
        error: false,
      });
    }
    sourcesRef.current = sources;
    entriesRef.current = [];
    targetRef.current = 0;
    setEntries([]);
    setSourceStats({ failed: [], allDone: false });
    void ensureCount(INITIAL_TARGET);
  }, [accounts, publicUsers, activeToken, ensureCount]);

  useEffect(() => {
    const id = window.setTimeout(reload, 0);
    return () => window.clearTimeout(id);
  }, [reload]);

  /** Items of the active category, in merged (update-time) order. */
  const visibleEntries = entries.filter((e) => filter === 'all' || e.item.type === filter);
  const visibleCount = (list: FeedEntry[]): number =>
    list.reduce((n, e) => n + (filterRef.current === 'all' || e.item.type === filterRef.current ? 1 : 0), 0);

  const switchFilter = (f: FeedFilter) => {
    if (f === filterRef.current) return;
    setFilter(f);
    filterRef.current = f;
    // The merged stream may already hold enough items for another category;
    // re-arm the target so this category fills the screen too.
    targetRef.current = 0;
    // Each category starts from its newest item, not a carried-over scroll spot.
    if (listRef.current) listRef.current.scrollTop = 0;
    void ensureCount(INITIAL_TARGET);
  };

  const failedSources = sourceStats.failed;
  const allDone = sourceStats.allDone;
  const initialLoading = busy && visibleEntries.length === 0;

  // ── Detail: AI core-content summary (generated once per document) ──
  const loadDocSummary = async (entry: FeedEntry) => {
    if (entry.item.type !== 'document') return;
    const reqId = ++summaryReqRef.current;
    setDocSummaryLoading(true);
    setDocSummaryError('');
    const url = entry.source.isLocal
      ? `/api/feed/documents/summary?path=${encodeURIComponent(entry.item.file_path)}`
      : `/api/public-users/${entry.source.userId}/documents/summary?path=${encodeURIComponent(entry.item.file_path)}`;
    try {
      const res = await fetch(url, {
        headers: entry.source.token ? { Authorization: `Bearer ${entry.source.token}` } : undefined,
      });
      if (!res.ok) {
        throw new Error(res.status === 422 ? t('aiSummaryNoText') : t('aiSummaryFailed'));
      }
      const data = await res.json().catch(() => ({}));
      if (summaryReqRef.current === reqId) setDocSummary(data.summary || '');
    } catch (e) {
      if (summaryReqRef.current === reqId) setDocSummaryError(String((e as Error).message || e));
    } finally {
      if (summaryReqRef.current === reqId) setDocSummaryLoading(false);
    }
  };

  // ── Detail: task result (full output) ──
  const openDetail = (entry: FeedEntry) => {
    setDetail(entry);
    setTaskDetail(null);
    setTaskDetailError('');
    setDocContent('');
    setDocNextOffset(null);
    setDocError('');
    setDocSummary('');
    setDocSummaryError('');
    setDocSummaryLoading(false);
    summaryReqRef.current++; // drop any response still in flight
    if (entry.item.type !== 'document') {
      setTaskDetailLoading(true);
      // Local accounts read their own result; public sources use the
      // signed-out endpoint (which re-checks that the owner is public).
      // RSI reports only ever come from local sources (own feed).
      fetch(bodyUrl(entry), {
        headers: entry.source.token ? { Authorization: `Bearer ${entry.source.token}` } : undefined,
      })
        .then(async (res) => {
          const data = await res.json().catch(() => ({}));
          if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
          setTaskDetail({
            output: data.output || '',
            status: data.status || '',
            executed_at: data.executed_at || '',
            job_name: data.job_name ?? null,
            prompt: data.prompt ?? null,
          });
        })
        .catch((e) => setTaskDetailError(String(e.message || e)))
        .finally(() => setTaskDetailLoading(false));
    } else {
      void loadDocSummary(entry);
      if (!originalFormat(entry.item)) void loadDocPage(entry, 0);
    }
  };

  // ── Detail: document content (paged) ──
  const loadDocPage = async (entry: FeedEntry, offset: number) => {
    if (entry.item.type !== 'document') return;
    setDocLoading(true);
    setDocError('');
    const url = `${bodyUrl(entry)}&offset=${offset}&limit=${DOC_PAGE}`;
    try {
      const res = await fetch(url, {
        headers: entry.source.token ? { Authorization: `Bearer ${entry.source.token}` } : undefined,
      });
      const data = await res.json().catch(() => ({}));
      if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
      setDocContent((prev) => (offset === 0 ? data.content || '' : prev + (data.content || '')));
      setDocNextOffset(data.has_more ? data.next_offset : null);
    } catch (e) {
      setDocError(String((e as Error).message || e));
    } finally {
      setDocLoading(false);
    }
  };

  const detailIsMd = (): boolean => {
    if (!detail || detail.item.type !== 'document') return false;
    return isMarkdown(detail.item);
  };
  const detailFormat = detail?.item.type === 'document' ? originalFormat(detail.item) : undefined;

  // ── Standalone / share link for a document detail ──
  const docStandaloneUrl = (): string => {
    if (!detail || detail.item.type !== 'document') return '';
    const item = detail.item;
    // Feed entries from public accounts are always public documents; local
    // documents only when their owner flagged them so. Private ones still
    // open standalone, but the viewer needs a signed-in account.
    const pub = detail.source.isLocal ? item.is_public === true : true;
    return buildDocUrl(detail.source.userId, detail.source.username, item.file_path, pub);
  };

  const openStandalone = () => {
    const url = docStandaloneUrl();
    if (url) openStandaloneDoc(url);
  };

  const shareDoc = async () => {
    const url = docStandaloneUrl();
    if (!url) return;
    if (navigator.share) {
      try {
        await navigator.share({ title: detail?.item.type === 'document' ? detail.item.filename : '', url });
        return;
      } catch (e) {
        if ((e as Error).name === 'AbortError') return;
        // Other failures fall through to the clipboard copy.
      }
    }
    try {
      await navigator.clipboard.writeText(url);
      setLinkCopied(true);
      window.setTimeout(() => setLinkCopied(false), 1500);
    } catch {
      // Clipboard unavailable — the standalone URL is still copyable by hand.
    }
  };

  const renderCard = (entry: FeedEntry, idx: number) => {
    const { item, source } = entry;
    const isTask = item.type === 'task';
    const isRsi = item.type === 'rsi';
    const time = itemRawTime(item);
    const title = isTask
      ? item.job_name || item.prompt || t('feedTask')
      : isRsi
        ? `${t('feedRsi')} · ${item.role === 'admin' ? 'Admin' : 'User'}`
        : item.filename;
    const format = item.type === 'document'
      ? originalFormat(item) ?? (isMarkdown(item) ? 'markdown' : 'text') : 'markdown';
    return (
      <div
        key={`${source.key}:${item.type}:${item.type === 'document' ? item.file_path : item.id}:${time}:${idx}`}
        className="feed-card"
        style={{
          padding: '10px 14px',
          borderBottom: '1px solid rgba(120,140,180,0.12)',
          background: 'rgba(13,20,36,0.55)',
        }}
      >
        <div style={{ display: 'flex', alignItems: 'center', gap: 6, marginBottom: 6 }}>
          <span
            style={{
              width: 20, height: 20, borderRadius: '50%', flexShrink: 0,
              display: 'inline-flex', alignItems: 'center', justifyContent: 'center',
              background: `hsl(${avatarHue(source.username)}, 60%, 40%)`,
              color: '#eaf2ff', fontSize: 11, fontWeight: 700,
            }}
          >
            {source.username.charAt(0).toUpperCase()}
          </span>
          <span
            style={{ flex: 1, minWidth: 0, fontSize: 12, color: '#7d8db0', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}
          >
            {source.username}
          </span>
          {!source.isLocal && (
            <span style={{ fontSize: 9, color: '#58a6ff', background: 'rgba(31,111,235,0.13)', border: '1px solid rgba(31,111,235,0.4)', borderRadius: 8, padding: '0 6px', flexShrink: 0 }}>
              {t('publicBadge')}
            </span>
          )}
          <span style={{ fontSize: 11, color: '#5b6b8c', flexShrink: 0 }}>{formatFeedTime(time)}</span>
        </div>
        <div style={{ display: 'flex', gap: 8 }}>
          <span style={{ fontSize: 16, flexShrink: 0, lineHeight: '20px' }}>{isTask ? '📋' : isRsi ? '🧬' : '📄'}</span>
          <div style={{ flex: 1, minWidth: 0 }}>
            <button className="feed-title" onClick={() => openDetail(entry)}>{title}</button>
            <FeedBody original={originalUrl(entry)} url={bodyUrl(entry)} token={source.token} format={format}
              document={item.type === 'document'}
              filePath={item.type === 'document' ? item.file_path : undefined}
              publicUserId={source.isLocal ? undefined : source.userId}
              fallback={(isTask ? item.excerpt : item.type === 'document' ? item.snippet : '') || item.summary || ''} />
            <div style={{ display: 'flex', gap: 8, alignItems: 'center', marginTop: 4, fontSize: 11, color: '#6b7a99' }}>
              <span style={{ padding: '0 6px', borderRadius: 4, background: 'rgba(79,140,255,0.12)', color: '#8ab4f8', fontWeight: 600 }}>
                {isTask ? t('feedTask') : isRsi ? t('feedRsi') : t('feedDocument')}
              </span>
              {isTask ? (
                item.status !== 'success' && <span style={{ color: '#e57373' }}>{t('failed')}</span>
              ) : item.type === 'document' ? (
                <span>{formatSize(item.size)}</span>
              ) : null}
            </div>
          </div>
        </div>
      </div>
    );
  };

  // AI core-content summary shown above a document's content. The backend
  // generates it on first open and caches it per document.
  const docSummaryPanel = detail?.item.type === 'document' && (
    <div
      style={{
        marginBottom: 12, padding: '10px 12px', flexShrink: 0,
        background: 'rgba(31,111,235,0.10)', border: '1px solid rgba(31,111,235,0.35)', borderRadius: 8,
        maxHeight: detailFormat ? 220 : undefined, overflowY: 'auto',
      }}
    >
      <div style={{ display: 'flex', alignItems: 'center', gap: 6, marginBottom: 6 }}>
        <span style={{ fontSize: 12, fontWeight: 700, color: '#8ab4f8' }}>✨ {t('aiSummary')}</span>
        <div style={{ flex: 1 }} />
        {docSummaryError && !docSummaryLoading && (
          <button
            onClick={() => detail && void loadDocSummary(detail)}
            style={{
              padding: '1px 8px', borderRadius: 4, border: '1px solid rgba(31,111,235,0.4)',
              background: 'transparent', color: '#8ab4f8', cursor: 'pointer', fontSize: 11,
            }}
          >
            {t('aiSummaryRetry')}
          </button>
        )}
      </div>
      {docSummaryError ? (
        <div style={{ fontSize: 12, color: '#e57373', lineHeight: 1.5 }}>{docSummaryError}</div>
      ) : docSummary ? (
        <ResultMarkdown content={docSummary} />
      ) : (
        <div style={{ fontSize: 12, color: '#7d8da3' }}>{t('aiSummaryLoading')}</div>
      )}
    </div>
  );

  const detailHeader = detail && (
    <div style={{
      padding: '10px 14px', borderBottom: '1px solid rgba(120,140,180,0.2)', flexShrink: 0,
      display: 'flex', alignItems: 'center', gap: 10, background: 'rgba(13,20,36,0.9)',
    }}>
      <button
        onClick={() => setDetail(null)}
        aria-label={t('close')}
        style={{ background: 'none', border: 'none', color: '#9fb9e8', fontSize: 20, cursor: 'pointer', padding: '0 4px', flexShrink: 0 }}
      >
        ✕
      </button>
      <div style={{ flex: 1, minWidth: 0 }}>
        <div className="clamp-1" style={{ fontSize: 14, fontWeight: 600, color: '#dce7ff' }}>
          {detail.item.type === 'task'
            ? detail.item.job_name || detail.item.prompt || t('feedTask')
            : detail.item.type === 'rsi'
              ? t('feedRsi')
              : detail.item.filename}
        </div>
        <div style={{ fontSize: 11, color: '#7d8db0', display: 'flex', gap: 6, alignItems: 'center' }}>
          <span>{detail.source.username}</span>
          <span>·</span>
          <span>{formatFeedTime(itemRawTime(detail.item))}</span>
          {detail.item.type === 'task' && detail.item.status !== 'success' && (
            <span style={{ color: '#e57373' }}>{t('failed')}</span>
          )}
        </div>
      </div>
      {detail.item.type === 'document' && (
        <div style={{ display: 'flex', gap: 6, flexShrink: 0 }}>
          <button
            onClick={openStandalone}
            style={{
              padding: '4px 10px', borderRadius: 6, border: '1px solid rgba(120,140,180,0.3)',
              background: 'rgba(13,20,36,0.6)', color: '#9fb9e8', cursor: 'pointer',
              fontSize: 12, whiteSpace: 'nowrap',
            }}
          >
            {t('openStandalone')}
          </button>
          <button
            onClick={() => void shareDoc()}
            style={{
              padding: '4px 10px', borderRadius: 6, border: '1px solid rgba(120,140,180,0.3)',
              background: 'rgba(13,20,36,0.6)', color: linkCopied ? '#3fb950' : '#9fb9e8',
              cursor: 'pointer', fontSize: 12, whiteSpace: 'nowrap',
            }}
          >
            {linkCopied ? t('linkCopied') : t('shareDoc')}
          </button>
        </div>
      )}
    </div>
  );

  return (
    <div className="feed-root" style={{ display: 'flex', flexDirection: 'column', height: '100%', flex: 1, width: '100%', background: 'rgba(6,10,19,0.66)', minWidth: 0 }}>
      {/* Header */}
      <div style={{
        padding: '10px 14px', flexShrink: 0,
        display: 'flex', alignItems: 'center', gap: 8,
      }}>
        <span style={{ fontSize: 17, fontWeight: 700, color: '#dce7ff', letterSpacing: '0.3px' }}>📰 {t('tabFeed')}</span>
        <div style={{ flex: 1 }} />
        <button
          onClick={reload}
          style={{
            padding: '4px 12px', borderRadius: 8, border: '1px solid rgba(120,140,180,0.3)',
            background: 'rgba(13,20,36,0.6)', color: '#9fb9e8', cursor: 'pointer', fontSize: 12,
          }}
        >
          {busy ? t('feedLoadingMore') : t('refresh')}
        </button>
        {onLogin && (
          <button
            onClick={onLogin}
            style={{
              padding: '4px 12px', borderRadius: 8, border: 'none',
              background: 'linear-gradient(135deg, #2f6fe4, #4f8cff 60%, #22b8d8)', color: '#fff', cursor: 'pointer', fontSize: 12, fontWeight: 600,
            }}
          >
            {t('login')}
          </button>
        )}
      </div>

      {/* Category tabs: articles by default, everything update-time ordered */}
      <div style={{
        padding: '0 14px 8px', borderBottom: '1px solid rgba(120,140,180,0.16)', flexShrink: 0,
        display: 'flex', alignItems: 'center', gap: 6, overflowX: 'auto',
      }}>
        {([
          ['all', t('feedFilterAll')],
          ['document', t('feedFilterArticles')],
          ['task', t('feedFilterTasks')],
          ['rsi', t('feedRsi')],
        ] as [FeedFilter, string][]).map(([key, label]) => (
          <button
            key={key}
            onClick={() => switchFilter(key)}
            style={{
              padding: '3px 12px', borderRadius: 999, fontSize: 12, cursor: 'pointer',
              whiteSpace: 'nowrap', flexShrink: 0,
              border: `1px solid ${filter === key ? '#4f8cff' : 'rgba(120,140,180,0.25)'}`,
              background: filter === key ? 'rgba(79,140,255,0.14)' : 'rgba(13,20,36,0.5)',
              color: filter === key ? '#8ab4f8' : '#7d8db0',
              fontWeight: filter === key ? 600 : 400,
              boxShadow: filter === key ? '0 0 10px rgba(79,140,255,0.25)' : 'none',
            }}
          >
            {label}
          </button>
        ))}
      </div>

      {/* Signed-out banner: the feed only carries public accounts' content */}
      {onLogin && (
        <div style={{ padding: '6px 14px', background: 'rgba(31,111,235,0.10)', borderBottom: '1px solid rgba(31,111,235,0.3)', fontSize: 12, color: '#8ab4f8' }}>
          {t('feedGuestHint')}
        </div>
      )}

      {/* Source failures */}
      {failedSources.length > 0 && (
        <div style={{ padding: '6px 14px', background: 'rgba(251,94,94,0.10)', borderBottom: '1px solid rgba(251,94,94,0.3)', fontSize: 12, color: '#f5a5a5' }}>
          {t('feedSourceError')} ({failedSources.map((s) => s.username).join(', ')})
        </div>
      )}

      {/* Card list — scroll container drives incremental loading */}
      <div
        ref={listRef}
        className="feed-list"
        style={{ flex: 1, overflowY: 'auto', overscrollBehaviorY: 'contain', WebkitOverflowScrolling: 'touch' }}
        onScroll={(e) => {
          const el = e.currentTarget;
          if (el.scrollTop + el.clientHeight >= el.scrollHeight - 300) {
            void ensureCount(visibleCount(entriesRef.current) + PAGE);
          }
        }}
      >
        {initialLoading ? (
          <div style={{ color: '#7d8db0', padding: 40, textAlign: 'center', fontSize: 13 }}>{t('loading')}</div>
        ) : visibleEntries.length === 0 ? (
          <div style={{ padding: '60px 24px', textAlign: 'center' }}>
            <div style={{ fontSize: 44, marginBottom: 12, filter: 'drop-shadow(0 0 14px rgba(79,140,255,0.45))' }}>📰</div>
            <div style={{ color: '#7d8db0', fontSize: 14 }}>{t('feedEmpty')}</div>
            <div style={{ color: '#5b6b8c', fontSize: 12, marginTop: 8, lineHeight: 1.6 }}>{t('feedEmptyHint')}</div>
          </div>
        ) : (
          <>
            {visibleEntries.map(renderCard)}
            {busy && (
              <div style={{ color: '#7d8db0', padding: 14, textAlign: 'center', fontSize: 12 }}>{t('feedLoadingMore')}</div>
            )}
            {allDone && !busy && (
              <div style={{ color: '#5b6b8c', padding: 16, textAlign: 'center', fontSize: 12 }}>{t('feedNoMore')}</div>
            )}
          </>
        )}
      </div>

      {/* Detail overlay */}
      {detail && (
        <div style={{ position: 'fixed', inset: 0, zIndex: 1000, background: '#060a13', display: 'flex', flexDirection: 'column' }}>
          {detailHeader}
          <div
            style={{
              flex: 1, minHeight: 0,
              overflowY: 'auto',
              WebkitOverflowScrolling: 'touch',
              display: 'flex', flexDirection: 'column',
            }}
            onScroll={(e) => {
              if (detail.item.type !== 'document' || detailFormat) return;
              const el = e.currentTarget;
              if (docNextOffset !== null && el.scrollTop + el.clientHeight >= el.scrollHeight - 200) {
                loadDocPage(detail, docNextOffset);
              }
            }}
          >
            {detail.item.type !== 'document' ? (
              taskDetailLoading ? (
                <div style={{ color: '#7d8db0', padding: 40, textAlign: 'center', fontSize: 13 }}>{t('loading')}</div>
              ) : taskDetailError ? (
                <div style={{ color: '#e57373', padding: 40, textAlign: 'center', fontSize: 13 }}>{taskDetailError}</div>
              ) : (
                <div style={{ padding: '16px 16px 32px' }}>
                  {taskDetail?.prompt && (
                    <div className="clamp-3" style={{ fontSize: 12, color: '#7d8db0', lineHeight: 1.6, marginBottom: 14, borderLeft: '3px solid #4f8cff', paddingLeft: 10 }}>
                      {taskDetail.prompt}
                    </div>
                  )}
                  <ResultMarkdown content={taskDetail?.output || ''} />
                </div>
              )
            ) : (
              <div style={{ padding: '16px 16px 32px' }}>
                {docSummaryPanel}
                {detailFormat ? (
                  <FeedBody detail original={originalUrl(detail)} url={bodyUrl(detail)} token={detail.source.token}
                    format={detailFormat} document fallback={detail.item.snippet} />
                ) : docLoading && docContent === '' ? (
                  <div style={{ color: '#7d8db0', padding: 40, textAlign: 'center', fontSize: 13 }}>{t('loading')}</div>
                ) : docError ? (
                  <div style={{ color: '#e57373', padding: 40, textAlign: 'center', fontSize: 13 }}>{docError}</div>
                ) : detailIsMd() ? (
                  <MarkdownPreview content={docContent} filePath={detail.item.file_path} token={detail.source.token}
                    publicUserId={detail.source.isLocal ? undefined : detail.source.userId} />
                ) : (
                  <pre style={{ margin: 0, fontSize: 13, lineHeight: 1.6, color: '#c9d1d9', whiteSpace: 'pre-wrap', wordBreak: 'break-word', fontFamily: "'SF Mono', 'Fira Code', 'Consolas', monospace" }}>
                    {docContent}
                  </pre>
                )}
                {!detailFormat && docNextOffset !== null && (
                  <div style={{ textAlign: 'center', padding: '12px 0', flexShrink: 0 }}>
                    <button
                      onClick={() => detail && loadDocPage(detail, docNextOffset)}
                      disabled={docLoading}
                      style={{
                        padding: '6px 16px', borderRadius: 6, border: '1px solid rgba(120,140,180,0.3)',
                        background: 'rgba(13,20,36,0.6)', color: docLoading ? '#5b6b8c' : '#9fb9e8',
                        cursor: docLoading ? 'not-allowed' : 'pointer', fontSize: 12,
                      }}
                    >
                      {docLoading ? t('loading') : t('loadMore')}
                    </button>
                  </div>
                )}
              </div>
            )}
          </div>
        </div>
      )}
    </div>
  );
}
