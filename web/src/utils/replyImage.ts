import html2canvas from 'html2canvas-pro';

type Desktop = {
  __TAURI__?: { core?: { invoke: (cmd: string, bytes: Uint8Array) => Promise<string> } };
};

// Work on a detached copy of just this answer. Never scroll or resize the chat.
export async function renderReplyImage(source: HTMLElement): Promise<Blob> {
  const page = source.cloneNode(true) as HTMLElement;
  page.classList.add('reply-image-page');
  page.setAttribute('aria-hidden', 'true');
  page.inert = true;
  const images = Array.from(page.querySelectorAll('img'));
  for (const image of images) {
    image.loading = 'eager';
    if (/^https?:/.test(image.src) && new URL(image.src).origin !== location.origin) {
      image.crossOrigin = 'anonymous';
    }
  }
  document.body.appendChild(page);
  try {
    await Promise.all(images.map(async image => {
      let timer: number | undefined;
      try {
        await Promise.race([
          image.decode(),
          new Promise<never>((_, reject) => {
            timer = window.setTimeout(() => reject(new Error('Image timeout')), 15000);
          }),
        ]);
      } catch {
        // Some external sites allow display but disallow export to a canvas.
        const label = document.createElement('span');
        label.textContent = [image.alt, image.getAttribute('src')?.match(/^https?:.+/)?.[0]]
          .filter(Boolean).join(' · ') || '[图片无法加载]';
        image.replaceWith(label);
      } finally {
        clearTimeout(timer);
      }
    }));
    await document.fonts.ready;
    // Fit unusually wide tables before measuring the full (unscrolled) height.
    if (page.scrollWidth > page.clientWidth) page.style.width = page.scrollWidth + 32 + 'px';
    const width = Math.ceil(page.scrollWidth);
    const height = Math.ceil(page.scrollHeight);
    // Keep one PNG within WebKit's canvas area and dimension limits.
    const scale = Math.min(2, 16000 / Math.max(width, height), Math.sqrt(16_000_000 / (width * height)));
    const canvas = await html2canvas(page, {
      width, height, scale, logging: false, useCORS: true, backgroundColor: '#131b2c',
      ignoreElements: el => el.parentElement === document.body && el !== page,
    });
    try {
      return await new Promise<Blob>((resolve, reject) => {
        canvas.toBlob(blob => blob ? resolve(blob) : reject(new Error('PNG encoding failed')), 'image/png');
      });
    } finally {
      canvas.width = canvas.height = 0;
    }
  } finally {
    page.remove();
  }
}

export async function saveReplyImage(source: HTMLElement): Promise<string | undefined> {
  const png = await renderReplyImage(source);
  const core = (window as Window & Desktop).__TAURI__?.core;
  if (core) return core.invoke('save_reply_image', new Uint8Array(await png.arrayBuffer()));

  const link = document.createElement('a');
  const url = URL.createObjectURL(png);
  link.href = url;
  link.download = 'Jcowork-' + Date.now() + '.png';
  document.body.appendChild(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 60_000);
}
