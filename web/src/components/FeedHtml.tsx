import { useEffect, useRef } from 'react';

// Keep document CSS separate from the app. Scripts and forms are disabled;
// same-origin access lets the host measure lines without injecting code.
export default function FeedHtml({ html, onHeight, measure }: {
  html: string;
  onHeight: (height: number | null) => void;
  measure: (body: HTMLElement) => number | null;
}) {
  const ref = useRef<HTMLIFrameElement>(null);
  useEffect(() => {
    const frame = ref.current!;
    let observer: ResizeObserver | undefined;
    const loaded = () => {
      observer?.disconnect();
      const doc = frame.contentDocument;
      if (!doc?.body) return;
      let previousWidth = 0;
      let adjustments = 0;
      const resize = () => {
        if (previousWidth !== frame.clientWidth) {
          previousWidth = frame.clientWidth;
          adjustments = 0;
        }
        const height = Math.max(1, doc.body.offsetHeight + doc.body.offsetTop * 2, doc.body.scrollHeight);
        // Avoid feedback when the document itself sizes its body using vh.
        if (height !== frame.clientHeight && adjustments++ < 4) frame.style.height = height + 'px';
        const cutoff = measure(doc.body);
        onHeight(cutoff === null ? null : cutoff + doc.body.getBoundingClientRect().top);
      };
      doc.addEventListener('load', () => { adjustments = 0; resize(); }, true);
      observer = new ResizeObserver(resize);
      observer.observe(doc.body);
      resize();
    };
    frame.addEventListener('load', loaded);
    frame.srcdoc = '<!doctype html><meta http-equiv="Content-Security-Policy" content="default-src \'none\'; style-src \'unsafe-inline\' https:; img-src data: https:; font-src data: https:; base-uri \'none\'">' + html;
    return () => { observer?.disconnect(); frame.removeEventListener('load', loaded); };
  }, [html, measure, onHeight]);
  return <iframe ref={ref} className="feed-html" sandbox="allow-same-origin" referrerPolicy="no-referrer" title="HTML" />;
}
