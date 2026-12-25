import type { Root, ElementContent, Properties } from 'hast';

const tags = new Set(['table', 'tbody', 'tr', 'th', 'td', 'br', 'img', 'strong', 'em', 'u', 'del', 'code', 'a']);
const asset = /^media\/[A-Za-z0-9_-]+\.(png|jpg|gif|webp|bmp)$/;

// Never mount untrusted HTML. Rebuild only the table elements and properties
// emitted by the Feishu importer, passing images through the usual AuthImage.
function read(node: Node, depth = 0): ElementContent[] {
  if (node.nodeType === Node.TEXT_NODE) return [{ type: 'text', value: node.textContent ?? '' }];
  if (!(node instanceof Element) || depth > 64) return [];
  const tagName = node.localName;
  if (tagName === 'span' && node.className === 'math-inline') {
    return [{ type: 'element', tagName, properties: { className: ['math-inline'] },
      children: [{ type: 'text', value: node.textContent ?? '' }] }];
  }
  if (!tags.has(tagName)) return [];
  const properties: Properties = {};
  if (tagName === 'img') {
    const src = node.getAttribute('src') ?? '';
    if (!asset.test(src)) return [];
    properties.src = src;
    properties.alt = node.getAttribute('alt') ?? '';
  }
  if (tagName === 'a') {
    const href = node.getAttribute('href') ?? '';
    if (/^https?:\/\//i.test(href)) properties.href = href;
  }
  if (['th', 'td', 'img'].includes(tagName)) {
    for (const key of ['rowSpan', 'colSpan', 'width']) {
      const n = Number(node.getAttribute(key));
      if (Number.isInteger(n) && n > 0 && n <= 10000) properties[key] = n;
    }
  }
  if (tagName === 'table') properties.className = ['feishu-table'];
  const children = Array.from(node.childNodes)
    .filter(child => !['table', 'tbody', 'tr'].includes(tagName) || child.nodeType === Node.ELEMENT_NODE)
    .flatMap(child => read(child, depth + 1));
  return [{ type: 'element', tagName, properties, children }];
}

export function feishuTables() {
  return (root: Root) => {
    root.children = root.children.map(child => {
      if (child.type !== 'raw' || !child.value.startsWith('<table data-feishu="1">')) return child;
      const template = document.createElement('template');
      template.innerHTML = child.value;
      const table = template.content.firstElementChild;
      return table?.localName === 'table' ? read(table)[0] ?? child : child;
    });
  };
}
