// Resolve against the document directory, keeping workspace paths (which
// may already contain literal '%' or '#' characters) separate from URI text.
export function documentImageUrl(filePath: string, src: string, publicUserId?: string) {
  const parts = src.startsWith('/') ? [] : filePath.split('/').slice(0, -1);
  let path: string;
  try {
    path = decodeURIComponent(src.split(/[?#]/, 1)[0]);
  } catch {
    return;
  }
  if (!path || path.includes('\\')) return;
  for (const part of path.split('/')) {
    if (!part || part === '.') continue;
    if (part === '..') {
      if (!parts.length) return;
      parts.pop();
    } else {
      parts.push(part);
    }
  }
  const base = publicUserId === undefined
    ? '/api/workspace'
    : `/api/public-users/${encodeURIComponent(publicUserId)}/documents`;
  return `${base}/download?path=${encodeURIComponent(parts.join('/'))}`;
}
