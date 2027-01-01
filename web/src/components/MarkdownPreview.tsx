import { useEffect, useState } from 'react';
import { documentImageUrl } from './documentImage';
import ReactMarkdown, { defaultUrlTransform } from 'react-markdown';
import { feishuTables } from './feishuTables';
import remarkMath from 'remark-math';
import rehypeKatex from 'rehype-katex';
import 'katex/dist/katex.min.css';
import './MarkdownPreview.css';
import remarkGfm from 'remark-gfm';

/** Image component that loads images via fetch with Bearer token auth.
 *  Browser <img> tags don't send Authorization headers, so we fetch
 *  the image manually and convert it to a blob URL. */
function AuthImage({ src, token, alt, ...props }: { src: string; token: string; alt?: string } & React.ImgHTMLAttributes<HTMLImageElement>) {
  const [blobUrl, setBlobUrl] = useState<string>('');
  const [error, setError] = useState(false);

  useEffect(() => {
    if (!src) return;
    let currentUrl = '';
    let cancelled = false;
    const controller = new AbortController();
    fetch(src, { signal: controller.signal, headers: token ? { Authorization: `Bearer ${token}` } : undefined })
      .then(res => {
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        return res.blob();
      })
      .then(blob => {
        if (cancelled) return;
        const url = URL.createObjectURL(blob);
        currentUrl = url;
        setBlobUrl(url);
        setError(false);
      })
      .catch(() => {
        if (!cancelled) setError(true);
      });
    return () => { cancelled = true; controller.abort(); if (currentUrl) URL.revokeObjectURL(currentUrl); };
  }, [src, token]);

  if (error) {
    return <span style={{ color: '#666', fontSize: 12 }}>[Image load failed]</span>;
  }

  return (
    <img
      src={blobUrl || undefined}
      alt={alt || 'Document image'}
      style={{
        maxWidth: '100%',
        height: 'auto',
        borderRadius: 6,
        border: '1px solid #333',
        margin: '12px 0',
      }}
      {...props}
    />
  );
}

type PreviewProps = { content: string; filePath: string; token: string; publicUserId?: string };

export function MarkdownPreview({ content, filePath, token, publicUserId }: PreviewProps) {
  const isPdf = filePath.toLowerCase().endsWith('.pdf');
  return (
    <div className="pdf-markdown-preview" style={{
      fontSize: 14,
      lineHeight: 1.7,
      color: '#c9d1d9',
    }}>
      <ReactMarkdown
        urlTransform={(url, key) => key === 'src' && /^data:image\/(?:png|jpeg|gif|webp|bmp|avif);base64,/i.test(url)
          ? url : defaultUrlTransform(url)}
        remarkPlugins={[remarkGfm, remarkMath]}
        rehypePlugins={[feishuTables, [rehypeKatex, { trust: false, maxSize: 20, maxExpand: 1000 }]]}
        components={{
          img: ({ node, src, alt, ...props }) => {
            if (!src || !node) return alt || null;
            const sized = props.title?.match(/^feishu-width-(\d+)$/);
            if (sized) {
              props.width = Number(sized[1]) || undefined;
              props.title = undefined;
            }
            if (!isPdf && /^(?:https?:\/\/|\/\/|data:)/i.test(src)) {
              return <img src={src} alt={alt || 'Document image'} loading="lazy"
                style={{ maxWidth: '100%', height: 'auto', borderRadius: 6, margin: '12px 0' }} {...props} />;
            }
            const url = isPdf
              ? `/api/workspace/doc/image?file_path=${encodeURIComponent(filePath)}&filename=${encodeURIComponent(src.split('/').pop() || '')}`
              : documentImageUrl(filePath, src, publicUserId);
            if (!url) return alt || null;
            return <AuthImage src={url} token={publicUserId === undefined ? token : ''} alt={alt} {...props} />;
          },
          table: ({ children, ...props }) => (
            <div style={{ overflow: 'auto', border: '1px solid #333', borderRadius: 6, margin: '12px 0' }}>
              <table style={{ borderCollapse: 'collapse', width: props.className === 'feishu-table' ? 'auto' : '100%', fontSize: 13 }} {...props}>
                {children}
              </table>
            </div>
          ),
          th: ({ children, ...props }) => (
            <th style={{
              padding: '6px 12px', border: '1px solid #46505c', minWidth: Number(props.node?.properties.width) || undefined, verticalAlign: 'top',
              background: '#161b22', textAlign: 'left', color: '#c9d1d9', fontWeight: 600,
            }} {...props}>
              {children}
            </th>
          ),
          td: ({ children, ...props }) => (
            <td style={{ padding: '6px 12px', border: '1px solid #46505c', minWidth: Number(props.node?.properties.width) || undefined, verticalAlign: 'top', color: '#c9d1d9' }} {...props}>
              {children}
            </td>
          ),
          h1: ({ children, ...props }) => (
            <h1 style={{ fontSize: 24, fontWeight: 700, color: '#e6edf3', borderBottom: '1px solid #333', paddingBottom: 8, marginTop: 24 }} {...props}>
              {children}
            </h1>
          ),
          h2: ({ children, ...props }) => (
            <h2 style={{ fontSize: 20, fontWeight: 600, color: '#e6edf3', borderBottom: '1px solid #333', paddingBottom: 6, marginTop: 20 }} {...props}>
              {children}
            </h2>
          ),
          h3: ({ children, ...props }) => (
            <h3 style={{ fontSize: 16, fontWeight: 600, color: '#e6edf3', marginTop: 16 }} {...props}>
              {children}
            </h3>
          ),
          code: ({ children, ...props }) => (
            <code style={{ background: '#161b22', padding: '2px 6px', borderRadius: 4, fontSize: '0.9em', color: '#f0883e' }} {...props}>
              {children}
            </code>
          ),
          pre: ({ children, ...props }) => (
            <pre style={{ background: '#161b22', padding: 12, borderRadius: 6, overflow: 'auto', fontSize: 13 }} {...props}>
              {children}
            </pre>
          ),
          blockquote: ({ children, ...props }) => (
            <blockquote style={{ borderLeft: '3px solid #1f6feb', paddingLeft: 16, margin: '12px 0', color: '#8b949e' }} {...props}>
              {children}
            </blockquote>
          ),
          a: ({ children, ...props }) => (
            <a style={{ color: '#58a6ff', textDecoration: 'none' }} {...props}>
              {children}
            </a>
          ),
        }}
      >
        {content}
      </ReactMarkdown>
    </div>
  );
}
