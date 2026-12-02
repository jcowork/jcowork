/* flow-canvas-editor v1 — 自包含可编辑流程图画板。
 * 用法：在 HTML 中放置 <script type="application/json" data-flow-canvas data-title="标题">{"nodes":[...],"edges":[...]}<\/script>
 * 然后原样内联本脚本（每份文档一次）。脚本会在数据块后自动挂载画板。
 * 能力：拖拽节点 / 双击改文字 / 增删节点与连线 / 缩放平移 / 撤销重做 /
 *       自动保存(localStorage) / 保存HTML / 导出导入JSON / 导出PNG。
 */
(function () {
  'use strict';
  if (window.FlowCanvas) return;
  var NS = 'http://www.w3.org/2000/svg';
  var SHAPES = {
    rounded: { fill: '#eef4ff', stroke: '#3b82f6', text: '#1e3a8a', w: 160, h: 56 },
    rect:    { fill: '#ffffff', stroke: '#475569', text: '#0f172a', w: 160, h: 56 },
    diamond: { fill: '#fff7e6', stroke: '#d97706', text: '#92400e', w: 180, h: 84 },
    ellipse: { fill: '#ecfdf5', stroke: '#059669', text: '#065f46', w: 140, h: 56 },
    para:    { fill: '#f5f3ff', stroke: '#7c3aed', text: '#5b21b6', w: 170, h: 56 }
  };
  var SHAPE_NAMES = { rounded: '过程', rect: '矩形', diamond: '判断', ellipse: '开始/结束', para: '输入/输出' };
  var FONT = "-apple-system,'PingFang SC','Microsoft YaHei',sans-serif";
  var registry = [];
  var uidCounter = 0;
  var measureCtx = document.createElement('canvas').getContext('2d');
  measureCtx.font = '500 13px ' + FONT;

  function uid(p) { return p + Date.now().toString(36) + (uidCounter++).toString(36); }
  function clamp(v, a, b) { return Math.max(a, Math.min(b, v)); }
  function clone(o) { return JSON.parse(JSON.stringify(o)); }
  function safeJson(o) { return JSON.stringify(o, null, 1).replace(/</g, '\\u003c'); }
  function sel(n) { return SHAPES[n.shape] || SHAPES.rounded; }
  function svgEl(tag, attrs) {
    var e = document.createElementNS(NS, tag);
    for (var k in attrs) e.setAttribute(k, attrs[k]);
    return e;
  }
  function download(blob, name) {
    var a = document.createElement('a');
    a.href = URL.createObjectURL(blob);
    a.download = name;
    document.body.appendChild(a);
    a.click();
    setTimeout(function () { URL.revokeObjectURL(a.href); a.remove(); }, 800);
  }
  function docName() {
    var t = (document.title || 'flowchart').replace(/[\\/:*?"<>|\s]+/g, '-').slice(0, 60);
    return t || 'flowchart';
  }
  function wrapText(text, maxW) {
    var out = [];
    String(text == null ? '' : text).split('\n').forEach(function (para) {
      var line = '';
      for (var i = 0; i < para.length; i++) {
        var ch = para[i];
        if (line && measureCtx.measureText(line + ch).width > maxW) { out.push(line); line = ch; }
        else line += ch;
      }
      out.push(line);
    });
    return out.length ? out : [''];
  }

  // ── 样式（只注入一次，全部以 .fc- 前缀作用域隔离）──────────────────────
  var CSS = [
    '.fc-root{margin:18px 0;border:1px solid #22304d;border-radius:12px;overflow:hidden;background:#0d1526;box-shadow:0 6px 24px rgba(8,15,35,.18);font-family:' + FONT + '}',
    '.fc-bar{display:flex;flex-wrap:wrap;align-items:center;gap:6px;padding:8px 10px;background:linear-gradient(180deg,#111c33,#0c1424);border-bottom:1px solid #22304d}',
    '.fc-title{color:#7dd3fc;font-weight:700;font-size:13px;margin-right:6px;max-width:220px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}',
    '.fc-btn{display:inline-flex;align-items:center;gap:5px;border:1px solid #2a3a5e;background:#182642;color:#cfe0ff;font-size:12px;line-height:1;padding:6px 9px;border-radius:8px;cursor:pointer;font-family:inherit;transition:background .15s,border-color .15s}',
    '.fc-btn:hover{background:#22345a;border-color:#3b5385}',
    '.fc-btn:disabled{opacity:.38;cursor:default}',
    '.fc-btn:disabled:hover{background:#182642;border-color:#2a3a5e}',
    '.fc-btn.fc-on{background:#1d4ed8;border-color:#3b82f6;color:#fff}',
    '.fc-btn.fc-danger:hover{background:#7f1d1d;border-color:#b91c1c;color:#fecaca}',
    '.fc-btn.fc-primary{background:linear-gradient(90deg,#2563eb,#0891b2);border-color:#38bdf8;color:#fff;font-weight:600}',
    '.fc-btn.fc-primary:hover{filter:brightness(1.12)}',
    '.fc-btn svg{width:14px;height:14px;flex:none}',
    '.fc-sep{width:1px;height:18px;background:#2a3a5e;margin:0 3px;flex:none}',
    '.fc-shape{background:#182642;color:#cfe0ff;border:1px solid #2a3a5e;border-radius:8px;font-size:12px;padding:5px 4px;font-family:inherit;cursor:pointer}',
    '.fc-zoom{min-width:46px;justify-content:center;font-variant-numeric:tabular-nums}',
    '.fc-status{margin-left:auto;color:#64748b;font-size:11px;display:flex;align-items:center;gap:6px;white-space:nowrap}',
    '.fc-status button{background:none;border:none;color:#7dd3fc;font-size:11px;cursor:pointer;padding:0;text-decoration:underline;font-family:inherit}',
    '.fc-canvas{position:relative;background:#f8fafd}',
    '.fc-canvas svg{display:block;width:100%;outline:none;background-image:radial-gradient(#d7e0ee 1px,transparent 1px);cursor:default;touch-action:none}',
    '.fc-canvas svg.fc-connect{cursor:crosshair}',
    '.fc-edit{position:absolute;z-index:30;border:2px solid #2563eb;border-radius:8px;background:#fff;color:#0f172a;font:500 13px ' + FONT + ';padding:6px 8px;resize:none;box-shadow:0 4px 16px rgba(37,99,235,.25);text-align:center}',
    '.fc-hint{position:absolute;left:10px;bottom:10px;z-index:20;background:rgba(13,21,38,.82);color:#9fb3d9;font-size:11px;padding:5px 10px;border-radius:999px;display:flex;gap:8px;align-items:center;pointer-events:auto}',
    '.fc-hint b{color:#7dd3fc;font-weight:600;cursor:pointer}',
    '.fc-toast{position:absolute;left:50%;bottom:14px;transform:translateX(-50%);z-index:40;background:#0d1526;color:#e2ecff;border:1px solid #38bdf8;font-size:12px;padding:7px 14px;border-radius:999px;box-shadow:0 6px 18px rgba(8,15,35,.35);white-space:nowrap}',
    '.fc-empty{fill:#94a3b8;font-size:14px}',
    '@media (max-width:640px){.fc-title{max-width:120px}.fc-status{display:none}}'
  ].join('\n');

  var ICONS = {
    plus: 'M8 2v12M2 8h12',
    link: 'M6 10l4-4M5 7L3.5 8.5a3 3 0 004.2 4.2L9 11M11 9l1.5-1.5a3 3 0 00-4.2-4.2L7 5',
    trash: 'M3 4h10M6.5 4V2.5h3V4M4.5 4l.7 9h5.6l.7-9M6.5 7v4M9.5 7v4',
    undo: 'M6 3L2.5 6.5 6 10M3 6.5h6a4 4 0 010 8H7',
    redo: 'M10 3l3.5 3.5L10 10M13 6.5H7a4 4 0 000 8h2',
    grid: 'M2 5.5h12M2 10.5h12M5.5 2v12M10.5 2v12',
    zin: 'M7 3v8M3 7h8M11 11l3 3',
    zout: 'M3 7h8M11 11l3 3',
    fit: 'M2 6V2h4M10 2h4v4M14 10v4h-4M6 14H2v-4',
    save: 'M3 2h8l3 3v9H2V2h1zM5 2v4h5V2M4 9h8v5H4z',
    png: 'M2 3h12v10H2zM2 10l4-3 3 2 3-4 2 3',
    json: 'M5 2C3.5 2 4 5 2.5 5.5 4 6 3.5 9 5 9M11 2c1.5 0 1 3 2.5 3.5C12 6 12.5 9 11 9',
    imp: 'M8 2v8M5 7l3 3 3-3M2 12h12'
  };
  function icon(name) {
    return '<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="' + ICONS[name] + '"/></svg>';
  }

  // ── 几何：节点锚点与连线路由 ──────────────────────────────────────────
  function center(n) { return [n.x + n.w / 2, n.y + n.h / 2]; }
  function anchor(n, side) {
    var c = center(n);
    if (side === 'l') return [n.x, c[1]];
    if (side === 'r') return [n.x + n.w, c[1]];
    if (side === 't') return [c[0], n.y];
    return [c[0], n.y + n.h];
  }
  var DIR = { l: [-1, 0], r: [1, 0], t: [0, -1], b: [0, 1] };
  function route(a, b) {
    var ca = center(a), cb = center(b);
    var dx = cb[0] - ca[0], dy = cb[1] - ca[1];
    var s1, s2;
    if (Math.abs(dx) >= Math.abs(dy)) { s1 = dx > 0 ? 'r' : 'l'; s2 = dx > 0 ? 'l' : 'r'; }
    else { s1 = dy > 0 ? 'b' : 't'; s2 = dy > 0 ? 't' : 'b'; }
    var p1 = anchor(a, s1), p2 = anchor(b, s2);
    var off = clamp(Math.hypot(p2[0] - p1[0], p2[1] - p1[1]) / 2.5, 32, 110);
    var c1 = [p1[0] + DIR[s1][0] * off, p1[1] + DIR[s1][1] * off];
    var c2 = [p2[0] + DIR[s2][0] * off, p2[1] + DIR[s2][1] * off];
    var mid = [
      (p1[0] + 3 * c1[0] + 3 * c2[0] + p2[0]) / 8,
      (p1[1] + 3 * c1[1] + 3 * c2[1] + p2[1]) / 8
    ];
    return { d: 'M' + p1[0] + ' ' + p1[1] + ' C' + c1[0] + ' ' + c1[1] + ' ' + c2[0] + ' ' + c2[1] + ' ' + p2[0] + ' ' + p2[1], mid: mid };
  }
  function nodeAt(data, wx, wy, exclude) {
    for (var i = data.nodes.length - 1; i >= 0; i--) {
      var n = data.nodes[i];
      if (n.id !== exclude && wx >= n.x && wx <= n.x + n.w && wy >= n.y && wy <= n.y + n.h) return n;
    }
    return null;
  }
  function byId(data, id) {
    for (var i = 0; i < data.nodes.length; i++) if (data.nodes[i].id === id) return data.nodes[i];
    return null;
  }
  function bbox(data) {
    if (!data.nodes.length) return null;
    var x1 = 1e9, y1 = 1e9, x2 = -1e9, y2 = -1e9;
    data.nodes.forEach(function (n) {
      x1 = Math.min(x1, n.x); y1 = Math.min(y1, n.y);
      x2 = Math.max(x2, n.x + n.w); y2 = Math.max(y2, n.y + n.h);
    });
    return { x: x1, y: y1, w: x2 - x1, h: y2 - y1 };
  }

  // ── 保存整份文档：数据块回写 + 清空运行时 UI ─────────────────────────
  function buildSavedHtml() {
    registry.forEach(function (inst) {
      inst.data.rev = (inst.data.rev || 0) + 1;
      inst.data.savedAt = Date.now();
      inst.scriptEl.textContent = safeJson(inst.data);
      inst.persist();
    });
    var root = document.documentElement.cloneNode(true);
    var i;
    var roots = root.querySelectorAll('.fc-root');
    for (i = 0; i < roots.length; i++) roots[i].innerHTML = '';
    var junk = root.querySelectorAll('script[data-fc-host],.fc-toast');
    for (i = 0; i < junk.length; i++) junk[i].parentNode.removeChild(junk[i]);
    return '<!DOCTYPE html>\n' + root.outerHTML;
  }

  // ── 实例 ─────────────────────────────────────────────────────────────
  function createInstance(scriptEl, index) {
    var data;
    try { data = JSON.parse(scriptEl.textContent); } catch (e) { data = {}; }
    if (!Array.isArray(data.nodes)) data.nodes = [];
    if (!Array.isArray(data.edges)) data.edges = [];
    data.nodes.forEach(function (n) {
      if (!n.id) n.id = uid('n');
      if (!n.shape || !SHAPES[n.shape]) n.shape = 'rounded';
      var d = SHAPES[n.shape];
      n.w = n.w || d.w; n.h = n.h || d.h;
      n.x = +n.x || 0; n.y = +n.y || 0;
      if (n.label == null) n.label = '';
    });
    data.edges.forEach(function (e) { if (!e.id) e.id = uid('e'); });
    var pristine = clone(data);
    var title = scriptEl.getAttribute('data-title') || data.title || '流程图';
    var storeKey = 'fc:' + (location.pathname || 'doc') + ':' + (scriptEl.getAttribute('data-id') || data.id || title || index);
    var restored = false;
    try {
      var raw = localStorage.getItem(storeKey);
      if (raw) {
        var saved = JSON.parse(raw);
        if (saved && saved.data && (saved.savedAt || 0) > (data.savedAt || 0)
            && JSON.stringify(saved.data) !== JSON.stringify(data)) { data = saved.data; restored = true; }
      }
    } catch (e) { /* 隐私模式等场景下忽略 */ }

    var view = { x: 40, y: 40, k: 1 };
    var selection = null;           // {type:'node'|'edge', id}
    var hoverId = null;
    var connectMode = false, connectFrom = null;
    var snapOn = true;
    var undoStack = [], redoStack = [];
    var drag = null;                // move / pan / link / resize
    var raf = 0, saveTimer = 0;

    // DOM 骨架
    var root = scriptEl.nextElementSibling;
    if (!root || !root.classList || !root.classList.contains('fc-root')) {
      root = document.createElement('div');
      root.className = 'fc-root';
      scriptEl.parentNode.insertBefore(root, scriptEl.nextSibling);
    }
    root.innerHTML = '';
    var bar = document.createElement('div');
    bar.className = 'fc-bar';
    var shapeOpts = Object.keys(SHAPES).map(function (k) {
      return '<option value="' + k + '">' + SHAPE_NAMES[k] + '</option>';
    }).join('');
    bar.innerHTML =
      '<span class="fc-title"></span>' +
      '<select class="fc-shape" title="新节点形状">' + shapeOpts + '</select>' +
      '<button class="fc-btn" data-act="add" title="添加节点（也可双击空白处）">' + icon('plus') + '节点</button>' +
      '<button class="fc-btn" data-act="connect" title="连线模式：依次点击两个节点">' + icon('link') + '连线</button>' +
      '<button class="fc-btn fc-danger" data-act="del" title="删除所选 (Delete)">' + icon('trash') + '</button>' +
      '<span class="fc-sep"></span>' +
      '<button class="fc-btn" data-act="undo" title="撤销 (Ctrl+Z)">' + icon('undo') + '</button>' +
      '<button class="fc-btn" data-act="redo" title="重做 (Ctrl+Y)">' + icon('redo') + '</button>' +
      '<button class="fc-btn fc-on" data-act="grid" title="网格吸附">' + icon('grid') + '</button>' +
      '<span class="fc-sep"></span>' +
      '<button class="fc-btn" data-act="zout" title="缩小">' + icon('zout') + '</button>' +
      '<button class="fc-btn fc-zoom" data-act="zreset" title="重置为 100%">100%</button>' +
      '<button class="fc-btn" data-act="zin" title="放大">' + icon('zin') + '</button>' +
      '<button class="fc-btn" data-act="fit" title="适应画布">' + icon('fit') + '</button>' +
      '<span class="fc-sep"></span>' +
      '<button class="fc-btn fc-primary" data-act="save" title="保存修改后的完整 HTML">' + icon('save') + '保存</button>' +
      '<button class="fc-btn" data-act="png" title="导出 PNG 图片">' + icon('png') + 'PNG</button>' +
      '<button class="fc-btn" data-act="json" title="导出图数据 JSON">' + icon('json') + 'JSON</button>' +
      '<button class="fc-btn" data-act="import" title="导入图数据 JSON">' + icon('imp') + '导入</button>' +
      '<span class="fc-status"></span>';
    bar.querySelector('.fc-title').textContent = title;
    var canvasDiv = document.createElement('div');
    canvasDiv.className = 'fc-canvas';
    var svg = svgEl('svg', { height: +scriptEl.getAttribute('data-height') || data.height || 520, tabindex: 0 });
    var defs = svgEl('defs', {});
    defs.innerHTML =
      '<marker id="fc-arrow" markerWidth="11" markerHeight="11" refX="9" refY="5" orient="auto" markerUnits="userSpaceOnUse"><path d="M1 1 L9 5 L1 9 Z" fill="#64748b"/></marker>' +
      '<marker id="fc-arrow-sel" markerWidth="11" markerHeight="11" refX="9" refY="5" orient="auto" markerUnits="userSpaceOnUse"><path d="M1 1 L9 5 L1 9 Z" fill="#2563eb"/></marker>' +
      '<filter id="fc-shadow" x="-20%" y="-20%" width="140%" height="160%"><feDropShadow dx="0" dy="1.2" stdDeviation="1.6" flood-color="#0f172a" flood-opacity="0.16"/></filter>';
    var gWorld = svgEl('g', {});
    svg.appendChild(defs);
    svg.appendChild(gWorld);
    canvasDiv.appendChild(svg);
    var hint = document.createElement('div');
    hint.className = 'fc-hint';
    hint.innerHTML = '<span>双击改文字 · 拖动移动 · 拖圆点连线 · Delete 删除 · Ctrl+Z 撤销</span><b title="关闭提示">✕</b>';
    hint.querySelector('b').addEventListener('click', function () { hint.remove(); });
    canvasDiv.appendChild(hint);
    var fileInput = document.createElement('input');
    fileInput.type = 'file';
    fileInput.accept = '.json,application/json';
    fileInput.style.display = 'none';
    root.appendChild(bar);
    root.appendChild(canvasDiv);
    root.appendChild(fileInput);

    var statusEl = bar.querySelector('.fc-status');
    var zoomBtn = bar.querySelector('[data-act="zreset"]');
    var editor = null; // 打开的文字编辑框

    function snap(v) { return snapOn ? Math.round(v / 10) * 10 : Math.round(v); }
    function rect() { return svg.getBoundingClientRect(); }
    function world(e) {
      var r = rect();
      return [(e.clientX - r.left - view.x) / view.k, (e.clientY - r.top - view.y) / view.k];
    }
    function applyView() {
      gWorld.setAttribute('transform', 'translate(' + view.x + ' ' + view.y + ') scale(' + view.k + ')');
      svg.style.backgroundSize = (20 * view.k) + 'px ' + (20 * view.k) + 'px';
      svg.style.backgroundPosition = view.x + 'px ' + view.y + 'px';
      zoomBtn.textContent = Math.round(view.k * 100) + '%';
    }
    function scheduleRender() {
      if (raf) return;
      raf = requestAnimationFrame(function () { raf = 0; render(); });
    }
    function pushUndo() {
      undoStack.push(JSON.stringify(data));
      if (undoStack.length > 60) undoStack.shift();
      redoStack.length = 0;
    }
    function persist() {
      try { localStorage.setItem(storeKey, JSON.stringify({ savedAt: Date.now(), data: data })); } catch (e) { }
      var t = new Date();
      statusEl.textContent = '已自动保存 ' + ('0' + t.getHours()).slice(-2) + ':' + ('0' + t.getMinutes()).slice(-2);
    }
    function autosave() {
      clearTimeout(saveTimer);
      saveTimer = setTimeout(persist, 500);
    }
    function toast(msg, ms) {
      var old = canvasDiv.querySelector('.fc-toast');
      if (old) old.remove();
      var t = document.createElement('div');
      t.className = 'fc-toast';
      t.textContent = msg;
      canvasDiv.appendChild(t);
      setTimeout(function () { t.remove(); }, ms || 2200);
    }
    function mutated() { render(); autosave(); }

    // ── 渲染 ──
    function shapeNode(n, attrs) {
      var s = n.shape;
      if (s === 'diamond') return svgEl('polygon', Object.assign({ points: (n.w / 2) + ',0 ' + n.w + ',' + (n.h / 2) + ' ' + (n.w / 2) + ',' + n.h + ' 0,' + (n.h / 2) }, attrs));
      if (s === 'ellipse') return svgEl('ellipse', Object.assign({ cx: n.w / 2, cy: n.h / 2, rx: n.w / 2, ry: n.h / 2 }, attrs));
      if (s === 'para') { var k = Math.min(16, n.w * 0.12); return svgEl('polygon', Object.assign({ points: k + ',0 ' + n.w + ',0 ' + (n.w - k) + ',' + n.h + ' 0,' + n.h }, attrs)); }
      return svgEl('rect', Object.assign({ width: n.w, height: n.h, rx: s === 'rounded' ? 10 : 2 }, attrs));
    }
    function render() {
      applyView();
      while (gWorld.firstChild) gWorld.removeChild(gWorld.firstChild);
      var edgeLayer = svgEl('g', {});
      var nodeLayer = svgEl('g', {});
      var uiLayer = svgEl('g', { 'data-ui': '1' });
      gWorld.appendChild(edgeLayer);
      gWorld.appendChild(nodeLayer);
      gWorld.appendChild(uiLayer);

      data.edges.forEach(function (e) {
        var a = byId(data, e.from), b = byId(data, e.to);
        if (!a || !b) return;
        var r = route(a, b);
        var isSel = selection && selection.type === 'edge' && selection.id === e.id;
        var color = isSel ? '#2563eb' : '#64748b';
        var g = svgEl('g', { 'data-eid': e.id });
        g.appendChild(svgEl('path', { d: r.d, fill: 'none', stroke: 'transparent', 'stroke-width': 16, 'pointer-events': 'stroke' }));
        var p = svgEl('path', {
          d: r.d, fill: 'none', stroke: color, 'stroke-width': isSel ? 2.4 : 1.7,
          'marker-end': 'url(#' + (isSel ? 'fc-arrow-sel' : 'fc-arrow') + ')', 'pointer-events': 'none'
        });
        if (e.dashed) p.setAttribute('stroke-dasharray', '6 4');
        g.appendChild(p);
        if (e.label) {
          var w = measureCtx.measureText(e.label).width + 12;
          g.appendChild(svgEl('rect', { x: r.mid[0] - w / 2, y: r.mid[1] - 10, width: w, height: 20, rx: 9, fill: '#f8fafd', stroke: isSel ? '#2563eb' : '#cbd5e1', 'stroke-width': 1 }));
          var t = svgEl('text', { x: r.mid[0], y: r.mid[1], 'text-anchor': 'middle', 'dominant-baseline': 'middle', 'font-size': 12, 'font-family': FONT, fill: isSel ? '#1d4ed8' : '#475569' });
          t.textContent = e.label;
          g.appendChild(t);
        }
        edgeLayer.appendChild(g);
      });

      data.nodes.forEach(function (n) {
        var st = sel(n);
        var isSel = selection && selection.type === 'node' && selection.id === n.id;
        var g = svgEl('g', { 'data-nid': n.id, transform: 'translate(' + n.x + ' ' + n.y + ')', cursor: 'move' });
        g.appendChild(shapeNode(n, {
          fill: n.fill || st.fill, stroke: n.stroke || st.stroke, 'stroke-width': 1.6, filter: 'url(#fc-shadow)'
        }));
        var maxW = n.shape === 'diamond' ? n.w * 0.58 : n.w - 18;
        var lines = wrapText(n.label, maxW);
        var lh = 17;
        lines.forEach(function (ln, i) {
          var t = svgEl('text', {
            x: n.w / 2, y: n.h / 2 + (i - (lines.length - 1) / 2) * lh,
            'text-anchor': 'middle', 'dominant-baseline': 'middle',
            'font-size': 13, 'font-weight': 500, 'font-family': FONT,
            fill: n.text || st.text, 'pointer-events': 'none'
          });
          t.textContent = ln;
          g.appendChild(t);
        });
        if (isSel || connectFrom === n.id) {
          g.appendChild(shapeNode(n, { fill: 'none', stroke: '#2563eb', 'stroke-width': 2.4, 'data-ui': '1', 'pointer-events': 'none' }));
        }
        if (isSel) {
          g.appendChild(svgEl('rect', { x: n.w - 5, y: n.h - 5, width: 10, height: 10, rx: 2, fill: '#fff', stroke: '#2563eb', 'stroke-width': 1.6, cursor: 'nwse-resize', 'data-resize': n.id, 'data-ui': '1' }));
        }
        nodeLayer.appendChild(g);
        if (isSel || hoverId === n.id || connectMode) {
          ['l', 'r', 't', 'b'].forEach(function (side) {
            var a = anchor(n, side);
            uiLayer.appendChild(svgEl('circle', { cx: a[0], cy: a[1], r: 5.5, fill: '#fff', stroke: '#2563eb', 'stroke-width': 2, cursor: 'crosshair', 'data-port': side, 'data-nid': n.id }));
          });
        }
      });

      if (drag && drag.type === 'link') {
        var from = byId(data, drag.from);
        if (from) {
          var p1 = anchor(from, drag.side);
          uiLayer.appendChild(svgEl('line', { x1: p1[0], y1: p1[1], x2: drag.wx, y2: drag.wy, stroke: '#2563eb', 'stroke-width': 2, 'stroke-dasharray': '6 4', 'pointer-events': 'none' }));
        }
      }
      if (!data.nodes.length) {
        var r0 = rect();
        var t0 = svgEl('text', { x: (r0.width / 2 - view.x) / view.k, y: (r0.height / 2 - view.y) / view.k, 'text-anchor': 'middle', 'class': 'fc-empty', 'font-family': FONT });
        t0.textContent = '空白画布：点击「＋节点」或双击空白处开始绘制';
        uiLayer.appendChild(t0);
      }
      updateBar();
    }
    function updateBar() {
      bar.querySelector('[data-act="undo"]').disabled = !undoStack.length;
      bar.querySelector('[data-act="redo"]').disabled = !redoStack.length;
      bar.querySelector('[data-act="del"]').disabled = !selection;
      bar.querySelector('[data-act="connect"]').classList.toggle('fc-on', connectMode);
      bar.querySelector('[data-act="grid"]').classList.toggle('fc-on', snapOn);
      svg.classList.toggle('fc-connect', connectMode);
    }
    function fit() {
      var bb = bbox(data);
      var r = rect();
      if (!bb) { view = { x: 40, y: 40, k: 1 }; applyView(); return; }
      var k = clamp(Math.min((r.width - 90) / bb.w, (r.height - 90) / bb.h), 0.25, 1.4);
      view.k = k;
      view.x = (r.width - bb.w * k) / 2 - bb.x * k;
      view.y = (r.height - bb.h * k) / 2 - bb.y * k;
      applyView();
    }
    function zoomAt(f, mx, my) {
      var k2 = clamp(view.k * f, 0.25, 2.5);
      f = k2 / view.k;
      view.x = mx - (mx - view.x) * f;
      view.y = my - (my - view.y) * f;
      view.k = k2;
      applyView();
    }

    // ── 文字编辑 ──
    function closeEditor(commit) {
      if (!editor) return;
      var ed = editor; editor = null;
      var val = ed.input.value.replace(/\s+$/, '');
      if (commit && val !== ed.old) {
        pushUndo();
        ed.apply(val);
        mutated();
      }
      ed.input.remove();
      svg.focus();
    }
    function openEditor(sx, sy, sw, sh, old, apply) {
      closeEditor(true);
      var ta = document.createElement('textarea');
      ta.className = 'fc-edit';
      ta.value = old;
      ta.style.left = sx + 'px';
      ta.style.top = sy + 'px';
      ta.style.width = Math.max(120, sw) + 'px';
      ta.style.height = Math.max(38, sh) + 'px';
      canvasDiv.appendChild(ta);
      editor = { input: ta, old: old, apply: apply };
      ta.focus();
      ta.select();
      ta.addEventListener('keydown', function (ev) {
        ev.stopPropagation();
        if (ev.key === 'Enter' && !ev.shiftKey) { ev.preventDefault(); closeEditor(true); }
        if (ev.key === 'Escape') { ev.preventDefault(); closeEditor(false); }
      });
      ta.addEventListener('blur', function () { closeEditor(true); });
    }
    function editNode(n) {
      var sx = n.x * view.k + view.x, sy = n.y * view.k + view.y;
      openEditor(sx, sy, n.w * view.k, n.h * view.k, n.label, function (v) { n.label = v; });
    }
    function editEdge(e) {
      var a = byId(data, e.from), b = byId(data, e.to);
      if (!a || !b) return;
      var m = route(a, b).mid;
      openEditor(m[0] * view.k + view.x - 70, m[1] * view.k + view.y - 19, 140, 38, e.label || '', function (v) { e.label = v; });
    }

    // ── 结构操作 ──
    function addNode(wx, wy) {
      var shape = bar.querySelector('.fc-shape').value;
      var d = SHAPES[shape];
      pushUndo();
      var n = { id: uid('n'), label: '', shape: shape, x: snap(wx - d.w / 2), y: snap(wy - d.h / 2), w: d.w, h: d.h };
      data.nodes.push(n);
      selection = { type: 'node', id: n.id };
      mutated();
      editNode(n);
    }
    function addEdge(fromId, toId) {
      if (fromId === toId) return;
      for (var i = 0; i < data.edges.length; i++) {
        if (data.edges[i].from === fromId && data.edges[i].to === toId) { toast('这两个节点已有连线'); return; }
      }
      pushUndo();
      var e = { id: uid('e'), from: fromId, to: toId, label: '' };
      data.edges.push(e);
      selection = { type: 'edge', id: e.id };
      mutated();
    }
    function deleteSelection() {
      if (!selection) return;
      pushUndo();
      if (selection.type === 'node') {
        var id = selection.id;
        data.nodes = data.nodes.filter(function (n) { return n.id !== id; });
        data.edges = data.edges.filter(function (e) { return e.from !== id && e.to !== id; });
      } else {
        data.edges = data.edges.filter(function (e) { return e.id !== selection.id; });
      }
      selection = null;
      mutated();
    }
    function undo() {
      if (!undoStack.length) return;
      redoStack.push(JSON.stringify(data));
      data = JSON.parse(undoStack.pop());
      selection = null; connectFrom = null;
      mutated();
    }
    function redo() {
      if (!redoStack.length) return;
      undoStack.push(JSON.stringify(data));
      data = JSON.parse(redoStack.pop());
      selection = null; connectFrom = null;
      mutated();
    }

    // ── 指针交互 ──
    function onDown(e) {
      if (e.button !== 0 && e.pointerType === 'mouse') return;
      closeEditor(true);
      svg.focus();
      var w = world(e);
      var t = e.target;
      var port = t.closest ? t.closest('[data-port]') : null;
      var resize = t.closest ? t.closest('[data-resize]') : null;
      var nodeG = t.closest ? t.closest('[data-nid]') : null;
      var edgeG = t.closest ? t.closest('[data-eid]') : null;
      svg.setPointerCapture(e.pointerId);
      if (port) {
        drag = { type: 'link', from: port.getAttribute('data-nid'), side: port.getAttribute('data-port'), wx: w[0], wy: w[1] };
        scheduleRender();
        return;
      }
      if (resize) {
        var rn = byId(data, resize.getAttribute('data-resize'));
        if (rn) drag = { type: 'resize', id: rn.id, w0: rn.w, h0: rn.h, x0: w[0], y0: w[1], moved: false };
        return;
      }
      if (nodeG) {
        var n = byId(data, nodeG.getAttribute('data-nid'));
        if (!n) return;
        if (connectMode && connectFrom && connectFrom !== n.id) {
          addEdge(connectFrom, n.id);
          connectFrom = null;
          return;
        }
        selection = { type: 'node', id: n.id };
        if (connectMode) { connectFrom = n.id; toast('点击目标节点完成连线（Esc 取消）'); render(); return; }
        drag = { type: 'move', id: n.id, dx: w[0] - n.x, dy: w[1] - n.y, moved: false };
        render();
        return;
      }
      if (edgeG) {
        selection = { type: 'edge', id: edgeG.getAttribute('data-eid') };
        connectFrom = null;
        render();
        return;
      }
      selection = null;
      connectFrom = null;
      drag = { type: 'pan', sx: e.clientX, sy: e.clientY, vx: view.x, vy: view.y };
      render();
    }
    function onMove(e) {
      var w = world(e);
      if (!drag) {
        var g = e.target.closest ? e.target.closest('[data-nid]') : null;
        var id = g ? g.getAttribute('data-nid') : null;
        if (id !== hoverId) { hoverId = id; scheduleRender(); }
        return;
      }
      if (drag.type === 'move') {
        var n = byId(data, drag.id);
        if (!n) return;
        if (!drag.moved) { drag.moved = true; pushUndo(); }
        n.x = snap(w[0] - drag.dx);
        n.y = snap(w[1] - drag.dy);
        scheduleRender();
      } else if (drag.type === 'resize') {
        var rn = byId(data, drag.id);
        if (!rn) return;
        if (!drag.moved) { drag.moved = true; pushUndo(); }
        rn.w = clamp(snap(drag.w0 + w[0] - drag.x0), 80, 640);
        rn.h = clamp(snap(drag.h0 + w[1] - drag.y0), 40, 400);
        scheduleRender();
      } else if (drag.type === 'pan') {
        view.x = drag.vx + (e.clientX - drag.sx);
        view.y = drag.vy + (e.clientY - drag.sy);
        applyView();
      } else if (drag.type === 'link') {
        drag.wx = w[0]; drag.wy = w[1];
        var target = nodeAt(data, w[0], w[1], drag.from);
        hoverId = target ? target.id : null;
        scheduleRender();
      }
    }
    function onUp(e) {
      if (!drag) return;
      var d = drag; drag = null;
      if (d.type === 'link') {
        var w = world(e);
        var target = nodeAt(data, w[0], w[1], d.from);
        if (target) addEdge(d.from, target.id);
        render();
      } else if ((d.type === 'move' || d.type === 'resize') && d.moved) {
        autosave();
      }
    }
    function onDbl(e) {
      var t = e.target;
      var nodeG = t.closest ? t.closest('[data-nid]') : null;
      var edgeG = t.closest ? t.closest('[data-eid]') : null;
      if (nodeG) {
        var n = byId(data, nodeG.getAttribute('data-nid'));
        if (n) editNode(n);
      } else if (edgeG) {
        var ed = null;
        data.edges.forEach(function (x) { if (x.id === edgeG.getAttribute('data-eid')) ed = x; });
        if (ed) editEdge(ed);
      } else {
        var w = world(e);
        addNode(w[0], w[1]);
      }
    }
    function onWheel(e) {
      e.preventDefault();
      var r = rect();
      zoomAt(e.deltaY < 0 ? 1.12 : 1 / 1.12, e.clientX - r.left, e.clientY - r.top);
    }
    function onKey(e) {
      if (editor) return;
      var meta = e.ctrlKey || e.metaKey;
      if (meta && e.key.toLowerCase() === 'z') { e.preventDefault(); e.shiftKey ? redo() : undo(); return; }
      if (meta && e.key.toLowerCase() === 'y') { e.preventDefault(); redo(); return; }
      if (e.key === 'Delete' || e.key === 'Backspace') { e.preventDefault(); deleteSelection(); return; }
      if (e.key === 'Escape') { connectFrom = null; selection = null; render(); return; }
      if (selection && selection.type === 'node' && ['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown'].indexOf(e.key) >= 0) {
        var n = byId(data, selection.id);
        if (!n) return;
        e.preventDefault();
        if (!e.repeat) pushUndo();
        var step = e.shiftKey ? 10 : 2;
        if (e.key === 'ArrowLeft') n.x -= step;
        if (e.key === 'ArrowRight') n.x += step;
        if (e.key === 'ArrowUp') n.y -= step;
        if (e.key === 'ArrowDown') n.y += step;
        mutated();
      }
    }

    svg.addEventListener('pointerdown', onDown);
    svg.addEventListener('pointermove', onMove);
    svg.addEventListener('pointerup', onUp);
    svg.addEventListener('pointercancel', onUp);
    svg.addEventListener('dblclick', onDbl);
    svg.addEventListener('wheel', onWheel, { passive: false });
    svg.addEventListener('keydown', onKey);
    window.addEventListener('beforeunload', function () { clearTimeout(saveTimer); persist(); });

    // ── 导出 ──
    function exportPng() {
      var bb = bbox(data);
      if (!bb) { toast('画布为空，先添加节点'); return; }
      var pad = 40;
      var cloneSvg = svg.cloneNode(true);
      var junk = cloneSvg.querySelectorAll('[data-ui]');
      for (var i = 0; i < junk.length; i++) junk[i].parentNode.removeChild(junk[i]);
      var g = cloneSvg.querySelector('g');
      g.removeAttribute('transform');
      var bg = svgEl('rect', { x: bb.x - pad, y: bb.y - pad, width: bb.w + pad * 2, height: bb.h + pad * 2, fill: '#ffffff' });
      g.insertBefore(bg, g.firstChild);
      cloneSvg.setAttribute('xmlns', NS);
      cloneSvg.setAttribute('viewBox', (bb.x - pad) + ' ' + (bb.y - pad) + ' ' + (bb.w + pad * 2) + ' ' + (bb.h + pad * 2));
      cloneSvg.setAttribute('width', bb.w + pad * 2);
      cloneSvg.setAttribute('height', bb.h + pad * 2);
      cloneSvg.removeAttribute('style');
      cloneSvg.removeAttribute('class');
      var str = new XMLSerializer().serializeToString(cloneSvg);
      var img = new Image();
      img.onload = function () {
        var c = document.createElement('canvas');
        c.width = (bb.w + pad * 2) * 2;
        c.height = (bb.h + pad * 2) * 2;
        var ctx = c.getContext('2d');
        ctx.scale(2, 2);
        ctx.drawImage(img, 0, 0);
        c.toBlob(function (blob) {
          if (blob) { download(blob, docName() + '.png'); toast('已导出 PNG'); }
          else toast('导出 PNG 失败');
        }, 'image/png');
      };
      img.onerror = function () { toast('导出 PNG 失败'); };
      img.src = 'data:image/svg+xml;charset=utf-8,' + encodeURIComponent(str);
    }
    function exportJson() {
      download(new Blob([JSON.stringify(data, null, 2)], { type: 'application/json' }), docName() + '.flow.json');
      toast('已导出 JSON');
    }
    fileInput.addEventListener('change', function () {
      var f = fileInput.files && fileInput.files[0];
      fileInput.value = '';
      if (!f) return;
      var reader = new FileReader();
      reader.onload = function () {
        try {
          var incoming = JSON.parse(String(reader.result));
          if (!Array.isArray(incoming.nodes) || !Array.isArray(incoming.edges)) throw new Error('bad');
          pushUndo();
          data.nodes = incoming.nodes;
          data.edges = incoming.edges;
          data.nodes.forEach(function (n) {
            if (!n.id) n.id = uid('n');
            if (!SHAPES[n.shape]) n.shape = 'rounded';
            var d = SHAPES[n.shape];
            n.w = n.w || d.w; n.h = n.h || d.h;
          });
          data.edges.forEach(function (e) { if (!e.id) e.id = uid('e'); });
          selection = null;
          fit(); mutated();
          toast('已导入 JSON');
        } catch (err) { toast('导入失败：不是有效的画板 JSON'); }
      };
      reader.readAsText(f);
    });
    function saveDoc() {
      closeEditor(true);
      var html = buildSavedHtml();
      var name = docName() + '.html';
      if (typeof window.__fcSaveHtml === 'function') {
        Promise.resolve()
          .then(function () { return window.__fcSaveHtml(html); })
          .then(function (ok) {
            if (ok) toast('✓ 已保存到工作区文件');
            else { download(new Blob([html], { type: 'text/html' }), name); toast('已下载更新后的 HTML'); }
          })
          .catch(function () {
            download(new Blob([html], { type: 'text/html' }), name);
            toast('已下载更新后的 HTML');
          });
      } else {
        download(new Blob([html], { type: 'text/html' }), name);
        toast('已下载更新后的 HTML（覆盖原文件即可持久保存）');
      }
    }

    bar.addEventListener('click', function (e) {
      var btn = e.target.closest ? e.target.closest('[data-act]') : null;
      if (!btn || btn.disabled) return;
      var act = btn.getAttribute('data-act');
      var r = rect();
      if (act === 'add') addNode((r.width / 2 - view.x) / view.k + (Math.random() * 40 - 20), (r.height / 2 - view.y) / view.k + (Math.random() * 40 - 20));
      else if (act === 'connect') { connectMode = !connectMode; connectFrom = null; render(); if (connectMode) toast('连线模式：依次点击起点和终点节点'); }
      else if (act === 'del') deleteSelection();
      else if (act === 'undo') undo();
      else if (act === 'redo') redo();
      else if (act === 'grid') { snapOn = !snapOn; render(); }
      else if (act === 'zin') zoomAt(1.2, r.width / 2, r.height / 2);
      else if (act === 'zout') zoomAt(1 / 1.2, r.width / 2, r.height / 2);
      else if (act === 'zreset') zoomAt(1 / view.k, r.width / 2, r.height / 2);
      else if (act === 'fit') fit();
      else if (act === 'save') saveDoc();
      else if (act === 'png') exportPng();
      else if (act === 'json') exportJson();
      else if (act === 'import') fileInput.click();
    });

    var inst = {
      scriptEl: scriptEl,
      data: data,
      persist: persist,
      getData: function () { return clone(data); }
    };
    // buildSavedHtml 读取的是 inst.data，undo/redo 会替换闭包里的 data，需保持同步
    Object.defineProperty(inst, 'data', { get: function () { return data; } });
    registry.push(inst);

    fit();
    render();
    if (restored) {
      statusEl.textContent = '';
      var msg = document.createElement('span');
      msg.textContent = '已恢复上次编辑';
      var reset = document.createElement('button');
      reset.textContent = '还原初始';
      reset.addEventListener('click', function () {
        pushUndo();
        data = clone(pristine);
        selection = null;
        fit(); mutated();
        statusEl.textContent = '已还原初始版本';
      });
      statusEl.appendChild(msg);
      statusEl.appendChild(reset);
    }
    return inst;
  }

  function mountAll() {
    if (!document.getElementById('fc-style')) {
      var style = document.createElement('style');
      style.id = 'fc-style';
      style.textContent = CSS;
      document.head.appendChild(style);
    }
    var blocks = document.querySelectorAll('script[type="application/json"][data-flow-canvas]');
    for (var i = 0; i < blocks.length; i++) {
      if (blocks[i].__fcMounted) continue;
      blocks[i].__fcMounted = true;
      createInstance(blocks[i], i);
    }
  }

  window.FlowCanvas = {
    version: 1,
    mountAll: mountAll,
    instances: registry,
    saveHtml: buildSavedHtml
  };
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', mountAll);
  else mountAll();
})();