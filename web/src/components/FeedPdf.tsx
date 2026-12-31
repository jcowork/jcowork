import { useEffect, useRef, useState } from 'react';
import { getDocument, GlobalWorkerOptions, type PDFDocumentProxy, type RenderTask } from 'pdfjs-dist';
import workerUrl from 'pdfjs-dist/build/pdf.worker.min.mjs?url';
import { useT } from '../i18n';

GlobalWorkerOptions.workerSrc = workerUrl;

interface Props {
  file: Blob;
  expanded: boolean;
  onHeight: (height: number | null) => void;
  onError: () => void;
}

function Page({ pdf, number, onHeight, onError }: Pick<Props, 'onError'> & {
  pdf: PDFDocumentProxy; number: number; onHeight?: Props['onHeight'];
}) {
  const ref = useRef<HTMLCanvasElement>(null);
  useEffect(() => {
    const canvas = ref.current!;
    let active = false;
    let task: RenderTask | undefined;
    let version = 0;
    const draw = async () => {
      const id = ++version;
      task?.cancel();
      const width = canvas.clientWidth;
      if (!active || !width) return;
      try {
        const page = await pdf.getPage(number);
        if (id !== version) return;
        const base = page.getViewport({ scale: 1 });
        const scale = width / base.width;
        // Limit backing-store memory even for posters and high-DPI screens.
        const pixels = Math.min(scale * window.devicePixelRatio, Math.sqrt(4000000 / (base.width * base.height)));
        const viewport = page.getViewport({ scale: pixels });
        canvas.width = Math.ceil(viewport.width);
        canvas.height = Math.ceil(viewport.height);
        canvas.style.aspectRatio = base.width + ' / ' + base.height;
        task = page.render({ canvas, viewport });
        if (onHeight) {
          void page.getTextContent().then(({ items }) => {
            if (id !== version) return;
            const rows = items.flatMap(item => {
              if (!('str' in item) || !item.str.trim()) return [];
              const [, y] = base.convertToViewportPoint(item.transform[4], item.transform[5]);
              return [y];
            }).sort((a, b) => a - b).filter((y, i, all) => !i || y - all[i - 1] > 3);
            // An image-only scan has no text baselines. Show the top of the page.
            const cutoff = rows.length > 10 ? rows[9] + (rows[10] - rows[9]) * 0.25
              : rows.length ? base.height : Math.min(base.height, 240 / scale);
            onHeight(cutoff < base.height || pdf.numPages > 1 ? Math.ceil(cutoff * scale) : null);
          }).catch(() => { if (id === version) onHeight(240); });
        }
        await task.promise;
      } catch {
        if (id === version) onError();
      }
    };
    let width = 0;
    const resize = new ResizeObserver(() => {
      if (width !== canvas.clientWidth) {
        width = canvas.clientWidth;
        void draw();
      }
    });
    const visible = new IntersectionObserver(([entry]) => {
      active = entry.isIntersecting;
      void draw();
      if (!active) canvas.width = canvas.height = 1;
    }, { rootMargin: '600px' });
    resize.observe(canvas);
    visible.observe(canvas);
    return () => { version++; task?.cancel(); resize.disconnect(); visible.disconnect(); };
  }, [pdf, number, onHeight, onError]);
  return <canvas ref={ref} aria-label={`PDF · ${number}`} className="feed-pdf-page" />;
}

export default function FeedPdf({ file, expanded, onHeight, onError }: Props) {
  const t = useT();
  const [pdf, setPdf] = useState<PDFDocumentProxy>();
  useEffect(() => {
    const url = URL.createObjectURL(file);
    const assets = new URL(import.meta.env.DEV ? '/node_modules/pdfjs-dist/' : '/pdfjs/', location.origin).href;
    const loading = getDocument({
      url, cMapUrl: assets + 'cmaps/', cMapPacked: true,
      standardFontDataUrl: assets + 'standard_fonts/', wasmUrl: assets + 'wasm/',
    });
    let cancelled = false;
    loading.promise.then(doc => { if (!cancelled) setPdf(doc); })
      .catch(() => { if (!cancelled) onError(); });
    return () => { cancelled = true; void loading.destroy(); URL.revokeObjectURL(url); };
  }, [file, onError]);
  if (!pdf) return <span>{t('loading')}</span>;
  return Array.from({ length: expanded ? pdf.numPages : 1 }, (_, i) =>
    <Page key={i} pdf={pdf} number={i + 1} onHeight={i === 0 ? onHeight : undefined} onError={onError} />);
}
