/* flow-canvas-editor v2 — 自包含可编辑画板（流程图 + 趋势图）。
 * 用法：在 HTML 中放置 <script type="application/json" data-flow-canvas data-title="标题">{"nodes":[...],"edges":[...]}<\/script>
 * 趋势图数据块：{"kind":"chart","labels":[...],"series":[{"name","color","values":[...]}],"area":true}
 * 然后原样内联本脚本（每份文档一次）。脚本会在数据块后自动挂载画板。
 * 默认只读展示（无工具栏/提示）；鼠标悬停图右上角出现「编辑」，点击后才进入编辑模式。
 * 能力：拖拽节点 / 双击改文字 / 增删节点与连线 / 趋势图拖点改值 / 增删数据点与系列 /
 *       缩放平移 / 撤销重做 / 自动保存(localStorage) / 保存HTML / 导出导入JSON / 导出PNG。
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
  var CHART_COLORS = ['#2563eb', '#f59e0b', '#10b981', '#ef4444', '#8b5cf6', '#06b6d4', '#ec4899', '#84cc16'];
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
    '.fc-root.fc-view{background:#fcfdff;border-color:#d9e2ef;box-shadow:0 2px 12px rgba(15,23,42,.08)}',
    '.fc-root.fc-view .fc-bar,.fc-root.fc-view .fc-hint{display:none}',
    '.fc-root.fc-view .fc-canvas{background:#fcfdff}',
    '.fc-root.fc-view .fc-canvas svg{background-image:none}',
    '.fc-root.fc-chart .fc-graph-only{display:none}',
    '.fc-root.fc-graph .fc-chart-only{display:none}',
    '.fc-fab{position:absolute;top:10px;right:10px;z-index:25;display:inline-flex;align-items:center;gap:6px;border:1px solid #2a3a5e;background:rgba(13,21,38,.88);color:#e2ecff;font-size:12px;line-height:1;padding:7px 13px;border-radius:999px;cursor:pointer;font-family:inherit;opacity:0;transition:opacity .18s,background .15s;backdrop-filter:blur(4px)}',
    '.fc-fab svg{width:13px;height:13px}',
    '.fc-canvas:hover .fc-fab,.fc-fab:focus-visible{opacity:1}',
    '.fc-fab:hover{background:#1d4ed8;border-color:#3b82f6}',
    '.fc-root.fc-editing .fc-fab{opacity:1;background:linear-gradient(90deg,#2563eb,#0891b2);border-color:#38bdf8;font-weight:600}',
    '@media (hover:none){.fc-fab{opacity:.95}}',
    '.fc-tip{position:absolute;z-index:26;pointer-events:none;background:#0d1526;color:#e2ecff;border:1px solid #38bdf8;font-size:11px;padding:4px 9px;border-radius:8px;white-space:nowrap;transform:translate(-50%,-135%);box-shadow:0 4px 14px rgba(8,15,35,.3)}',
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
    imp: 'M8 2v8M5 7l3 3 3-3M2 12h12',
    pencil: 'M2 14l1-4 8-8 3 3-8 8-4 1zM9 4l3 3',
    check: 'M3 8.5l3.5 3.5L13 4',
    point: 'M2 11l4-5 3 3 5-7M2 14h12',
    series: 'M3 12l3-4 3 2 4-6M3 3v10h10'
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
    var isChart = data.kind === 'chart';
    if (isChart) {
      if (!Array.isArray(data.labels)) data.labels = [];
      if (!Array.isArray(data.series)) data.series = [];
      data.series.forEach(function (s, si) {
        if (!Array.isArray(s.values)) s.values = [];
        if (!s.name) s.name = '系列' + (si + 1);
        if (!s.color) s.color = CHART_COLORS[si % CHART_COLORS.length];
        while (s.values.length < data.labels.length) s.values.push(0);
      });
      data.nodes = [];
      data.edges = [];
    }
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

    // chart 不参与平移/缩放：view 必须归零，否则内容偏移 40px 导致右侧/底部裁切、hover 错位
    var view = isChart ? { x: 0, y: 0, k: 1 } : { x: 40, y: 40, k: 1 };
    var fitted = false;
    var editMode = false;
    var selection = null;           // {type:'node'|'edge', id} 或 chart: {type:'point'|'xlabel'|'series', ...}
    var hoverId = null;
    var connectMode = false, connectFrom = null;
    var snapOn = true;
    var undoStack = [], redoStack = [];
    var drag = null;                // move / pan / link / resize
    var lastDown = { t: 0, x: 0, y: 0, key: '' }; // 手动双击检测（pointerdown 重渲染会拆掉原生 dblclick 的 target）
    var raf = 0, saveTimer = 0;

    // DOM 骨架
    var root = scriptEl.nextElementSibling;
    if (!root || !root.classList || !root.classList.contains('fc-root')) {
      root = document.createElement('div');
      root.className = 'fc-root';
      scriptEl.parentNode.insertBefore(root, scriptEl.nextSibling);
    }
    root.innerHTML = '';
    root.classList.add(isChart ? 'fc-chart' : 'fc-graph');
    var bar = document.createElement('div');
    bar.className = 'fc-bar';
    var shapeOpts = Object.keys(SHAPES).map(function (k) {
      return '<option value="' + k + '">' + SHAPE_NAMES[k] + '</option>';
    }).join('');
    bar.innerHTML =
      '<span class="fc-title"></span>' +
      '<select class="fc-shape fc-graph-only" title="新节点形状">' + shapeOpts + '</select>' +
      '<button class="fc-btn fc-graph-only" data-act="add" title="添加节点（也可双击空白处）">' + icon('plus') + '节点</button>' +
      '<button class="fc-btn fc-chart-only" data-act="addpoint" title="追加一个数据点">' + icon('point') + '数据点</button>' +
      '<button class="fc-btn fc-chart-only" data-act="addseries" title="追加一条系列">' + icon('series') + '系列</button>' +
      '<button class="fc-btn fc-graph-only" data-act="connect" title="连线模式：依次点击两个节点">' + icon('link') + '连线</button>' +
      '<button class="fc-btn fc-danger" data-act="del" title="删除所选 (Delete)">' + icon('trash') + '</button>' +
      '<span class="fc-sep"></span>' +
      '<button class="fc-btn" data-act="undo" title="撤销 (Ctrl+Z)">' + icon('undo') + '</button>' +
      '<button class="fc-btn" data-act="redo" title="重做 (Ctrl+Y)">' + icon('redo') + '</button>' +
      '<button class="fc-btn fc-on fc-graph-only" data-act="grid" title="网格吸附">' + icon('grid') + '</button>' +
      '<span class="fc-sep fc-graph-only"></span>' +
      '<button class="fc-btn fc-graph-only" data-act="zout" title="缩小">' + icon('zout') + '</button>' +
      '<button class="fc-btn fc-zoom fc-graph-only" data-act="zreset" title="重置为 100%">100%</button>' +
      '<button class="fc-btn fc-graph-only" data-act="zin" title="放大">' + icon('zin') + '</button>' +
      '<button class="fc-btn fc-graph-only" data-act="fit" title="适应画布">' + icon('fit') + '</button>' +
      '<span class="fc-sep"></span>' +
      '<button class="fc-btn fc-primary" data-act="save" title="保存修改后的完整 HTML">' + icon('save') + '保存</button>' +
      '<button class="fc-btn" data-act="png" title="导出 PNG 图片">' + icon('png') + 'PNG</button>' +
      '<button class="fc-btn" data-act="json" title="导出图数据 JSON">' + icon('json') + 'JSON</button>' +
      '<button class="fc-btn" data-act="import" title="导入图数据 JSON">' + icon('imp') + '导入</button>' +
      '<button class="fc-btn" data-act="done" title="退出编辑模式">' + icon('check') + '完成</button>' +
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
    var fab = document.createElement('button');
    fab.type = 'button';
    fab.className = 'fc-fab';
    canvasDiv.appendChild(fab);
    var tip = document.createElement('div');
    tip.className = 'fc-tip';
    tip.style.display = 'none';
    canvasDiv.appendChild(tip);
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
    // 祖先可能有 transform:scale（如缩放演示 deck）：宽高返回未缩放布局尺寸，
    // scale 用于把屏幕坐标换算回画布局部坐标
    function rect() {
      var r = svg.getBoundingClientRect();
      var w = svg.clientWidth, h = svg.clientHeight;
      var s = (w > 0 && r.width > 0) ? r.width / w : 1;
      return { left: r.left, top: r.top, width: w || r.width, height: h || r.height, scale: s };
    }
    function world(e) {
      var r = rect();
      return [((e.clientX - r.left) / r.scale - view.x) / view.k, ((e.clientY - r.top) / r.scale - view.y) / view.k];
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
    function syncFab() {
      fab.innerHTML = editMode ? icon('check') + '完成' : icon('pencil') + '编辑';
      fab.title = editMode ? '退出编辑模式，回到只读展示' : '进入编辑模式';
    }
    function setEditMode(on) {
      editMode = on;
      root.classList.toggle('fc-view', !on);
      root.classList.toggle('fc-editing', on);
      syncFab();
      if (!on) {
        closeEditor(true);
        selection = null;
        connectFrom = null;
        drag = null;
        hoverId = null;
        hideTip();
        if (!isChart) fit();
      }
      render();
    }
    fab.addEventListener('click', function () { setEditMode(!editMode); });
    function hideTip() { tip.style.display = 'none'; }
    // 聚焦不滚动页面：避免编辑中画布/页面跳动（deck 缩放舞台尤其敏感）
    function focusNoScroll(el) { try { el.focus({ preventScroll: true }); } catch (e) { el.focus(); } }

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
      svg.style.backgroundImage = (editMode && !isChart) ? '' : 'none';
      while (gWorld.firstChild) gWorld.removeChild(gWorld.firstChild);
      if (isChart) { renderChart(); updateBar(); return; }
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
        var isSel = editMode && selection && selection.type === 'edge' && selection.id === e.id;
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
        var isSel = editMode && selection && selection.type === 'node' && selection.id === n.id;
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
        if (isSel || (editMode && connectFrom === n.id)) {
          g.appendChild(shapeNode(n, { fill: 'none', stroke: '#2563eb', 'stroke-width': 2.4, 'data-ui': '1', 'pointer-events': 'none' }));
        }
        if (isSel) {
          g.appendChild(svgEl('rect', { x: n.w - 5, y: n.h - 5, width: 10, height: 10, rx: 2, fill: '#fff', stroke: '#2563eb', 'stroke-width': 1.6, cursor: 'nwse-resize', 'data-resize': n.id, 'data-ui': '1' }));
        }
        nodeLayer.appendChild(g);
        if (editMode && (isSel || hoverId === n.id || connectMode)) {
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
      if (isChart) return;
      var bb = bbox(data);
      var r = rect();
      // 容器尚未显示（如 display:none 的幻灯片）时不做 fit，等可见后由 IntersectionObserver 补
      if (r.width < 40 || r.height < 40) return;
      if (!bb) { view = { x: 40, y: 40, k: 1 }; applyView(); fitted = true; return; }
      var k = clamp(Math.min((r.width - 90) / bb.w, (r.height - 90) / bb.h), 0.25, 1.4);
      view.k = k;
      view.x = (r.width - bb.w * k) / 2 - bb.x * k;
      view.y = (r.height - bb.h * k) / 2 - bb.y * k;
      fitted = true;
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
      focusNoScroll(svg);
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
      focusNoScroll(ta);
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

    // ── 趋势图（chart 模式）──
    var CL = null;
    function niceStep(raw) {
      var p = Math.pow(10, Math.floor(Math.log(raw || 1) / Math.LN10));
      var f = raw / p;
      return (f <= 1 ? 1 : f <= 2 ? 2 : f <= 5 ? 5 : 10) * p;
    }
    function chartLayout() {
      var r = rect();
      var L = 64, R = 22, T = 36, B = 46;
      var w = Math.max(80, r.width - L - R), h = Math.max(60, r.height - T - B);
      var mn = 0, mx = 1;
      data.series.forEach(function (s) {
        s.values.forEach(function (v) { v = +v || 0; if (v < mn) mn = v; if (v > mx) mx = v; });
      });
      var step = niceStep((mx - mn) / 4);
      mn = Math.floor(mn / step) * step;
      mx = Math.ceil(mx / step) * step;
      if (mx === mn) mx = mn + step;
      return { L: L, T: T, w: w, h: h, mn: mn, mx: mx, step: step };
    }
    function cx(i) {
      var n = data.labels.length;
      return CL.L + (n <= 1 ? CL.w / 2 : CL.w * i / (n - 1));
    }
    function cy(v) { return CL.T + CL.h * (1 - ((+v || 0) - CL.mn) / (CL.mx - CL.mn)); }
    function invY(y) { return CL.mn + (1 - (y - CL.T) / CL.h) * (CL.mx - CL.mn); }
    function legendPos(si) {
      var lx = CL.L, ly = 10;
      for (var q = 0; q < si; q++) {
        var wq = 16 + measureCtx.measureText(data.series[q].name).width + 22;
        if (lx + wq > CL.L + CL.w) { lx = CL.L; ly += 18; }
        lx += wq;
      }
      return { x: lx, y: ly };
    }
    function renderChart() {
      CL = chartLayout();
      var g = svgEl('g', {});
      gWorld.appendChild(g);
      var ui = svgEl('g', { 'data-ui': '1' });
      gWorld.appendChild(ui);
      for (var v = CL.mn; v <= CL.mx + 1e-9; v += CL.step) {
        var y = cy(v);
        g.appendChild(svgEl('line', { x1: CL.L, y1: y, x2: CL.L + CL.w, y2: y, stroke: Math.abs(v) < 1e-9 ? '#b6c2d6' : '#e3eaf4', 'stroke-width': 1 }));
        var tl = svgEl('text', { x: CL.L - 8, y: y, 'text-anchor': 'end', 'dominant-baseline': 'middle', 'font-size': 11, 'font-family': FONT, fill: '#8fa3b8' });
        tl.textContent = String(+v.toFixed(4));
        g.appendChild(tl);
      }
      g.appendChild(svgEl('line', { x1: CL.L, y1: CL.T, x2: CL.L, y2: CL.T + CL.h, stroke: '#b6c2d6', 'stroke-width': 1 }));
      if (data.yUnit) {
        var un = svgEl('text', { x: CL.L - 8, y: CL.T - 14, 'text-anchor': 'end', 'font-size': 11, 'font-family': FONT, fill: '#8fa3b8' });
        un.textContent = data.yUnit;
        g.appendChild(un);
      }
      var every = Math.max(1, Math.ceil(data.labels.length * 52 / CL.w));
      data.labels.forEach(function (lb, i) {
        if (i % every !== 0 && i !== data.labels.length - 1) return;
        var t = svgEl('text', { x: cx(i), y: CL.T + CL.h + 20, 'text-anchor': 'middle', 'font-size': 11.5, 'font-family': FONT, fill: '#5b6b82', 'data-xlabel': i, cursor: editMode ? 'text' : 'default' });
        t.textContent = lb;
        g.appendChild(t);
        if (editMode && selection && selection.type === 'xlabel' && selection.i === i) {
          ui.appendChild(svgEl('rect', { x: cx(i) - 24, y: CL.T + CL.h + 6, width: 48, height: 20, rx: 6, fill: 'none', stroke: '#2563eb', 'stroke-width': 1.6, 'pointer-events': 'none' }));
        }
      });
      data.series.forEach(function (s, si) {
        var isSelS = editMode && selection && selection.type === 'series' && selection.s === si;
        var lp = legendPos(si);
        g.appendChild(svgEl('rect', { x: lp.x, y: lp.y, width: 11, height: 11, rx: 3, fill: s.color, 'data-series': si, cursor: editMode ? 'pointer' : 'default' }));
        var nt = svgEl('text', { x: lp.x + 16, y: lp.y + 6, 'dominant-baseline': 'middle', 'font-size': 12, 'font-weight': isSelS ? 700 : 500, 'font-family': FONT, fill: isSelS ? '#1d4ed8' : '#42536b', 'data-series': si, cursor: editMode ? 'pointer' : 'default' });
        nt.textContent = s.name;
        g.appendChild(nt);
      });
      data.series.forEach(function (s, si) {
        if (!data.labels.length) return;
        var pts = s.values.map(function (val, i) { return [cx(i), cy(val)]; });
        var line = pts.map(function (p) { return p[0] + ' ' + p[1]; }).join(' L');
        if (data.area) {
          g.appendChild(svgEl('path', { d: 'M' + line + ' L' + pts[pts.length - 1][0] + ' ' + (CL.T + CL.h) + ' L' + pts[0][0] + ' ' + (CL.T + CL.h) + ' Z', fill: s.color, opacity: 0.10, 'pointer-events': 'none' }));
        }
        g.appendChild(svgEl('path', { d: 'M' + line, fill: 'none', stroke: s.color, 'stroke-width': 2.2, 'stroke-linejoin': 'round', 'pointer-events': 'none' }));
        pts.forEach(function (p, i) {
          var isSelP = editMode && selection && selection.type === 'point' && selection.s === si && selection.i === i;
          if (isSelP) ui.appendChild(svgEl('circle', { cx: p[0], cy: p[1], r: 8, fill: 'none', stroke: s.color, 'stroke-width': 2, 'pointer-events': 'none' }));
          g.appendChild(svgEl('circle', { cx: p[0], cy: p[1], r: isSelP ? 4.6 : 3.6, fill: '#fff', stroke: s.color, 'stroke-width': 2, 'data-point': si + ':' + i, cursor: editMode ? 'grab' : 'default' }));
          if (isSelP) {
            var vt = svgEl('text', { x: p[0], y: p[1] - 13, 'text-anchor': 'middle', 'font-size': 11.5, 'font-weight': 700, 'font-family': FONT, fill: s.color, 'pointer-events': 'none' });
            vt.textContent = String(s.values[i]);
            ui.appendChild(vt);
          }
        });
      });
      if (!data.series.length || !data.labels.length) {
        var et = svgEl('text', { x: CL.L + CL.w / 2, y: CL.T + CL.h / 2, 'text-anchor': 'middle', 'class': 'fc-empty', 'font-family': FONT });
        et.textContent = '空白趋势图：点击「数据点」/「系列」开始添加数据';
        ui.appendChild(et);
      }
    }
    function chartHover(e) {
      if (!CL) return;
      var r = rect();
      var mx = (e.clientX - r.left) / r.scale, my = (e.clientY - r.top) / r.scale;
      var best = null, bd = 20;
      data.series.forEach(function (s, si) {
        s.values.forEach(function (val, i) {
          var d = Math.hypot(cx(i) - mx, cy(val) - my);
          if (d < bd) { bd = d; best = { s: si, i: i, x: cx(i), y: cy(val) }; }
        });
      });
      if (!best) { hideTip(); return; }
      var s = data.series[best.s];
      tip.textContent = s.name + ' · ' + (data.labels[best.i] || '') + '：' + s.values[best.i] + (data.yUnit || '');
      tip.style.display = 'block';
      // 边缘数据点的提示框夹在画布内，避免被 overflow:hidden 裁切
      var tw = tip.offsetWidth, th = tip.offsetHeight, rr = rect();
      tip.style.left = clamp(best.x, tw / 2 + 6, Math.max(tw / 2 + 6, rr.width - tw / 2 - 6)) + 'px';
      tip.style.top = Math.max(best.y, th * 1.35 + 4) + 'px';
    }
    function chartEdit(so) {
      if (so.type === 'point') {
        var s = data.series[so.s];
        if (!s) return;
        openEditor(cx(so.i) - 60, cy(s.values[so.i]) - 46, 120, 36, String(s.values[so.i]), function (val) {
          var num = parseFloat(val);
          if (isFinite(num)) s.values[so.i] = num;
        });
      } else if (so.type === 'xlabel') {
        openEditor(cx(so.i) - 60, CL.T + CL.h + 4, 120, 34, data.labels[so.i], function (val) { data.labels[so.i] = val; });
      } else if (so.type === 'series') {
        var ss = data.series[so.s];
        if (!ss) return;
        var lp2 = legendPos(so.s);
        openEditor(lp2.x, lp2.y - 6, 150, 32, ss.name, function (val) { ss.name = val; });
      }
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
      if (isChart) {
        pushUndo();
        if (selection.type === 'series') data.series.splice(selection.s, 1);
        else {
          var idx = selection.i;
          data.labels.splice(idx, 1);
          data.series.forEach(function (s) { s.values.splice(idx, 1); });
        }
        selection = null;
        mutated();
        return;
      }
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
    // 手动双击检测：pointerdown 选中即重渲染，原生 mousedown target 被拆除后
    // 浏览器不再生成 click/dblclick，故用两次 pointerdown 的时距/位移判定
    function isDbl(e, key) {
      var now = Date.now();
      var hit = lastDown.key === key && now - lastDown.t < 400 && Math.abs(e.clientX - lastDown.x) < 8 && Math.abs(e.clientY - lastDown.y) < 8;
      lastDown = { t: hit ? 0 : now, x: e.clientX, y: e.clientY, key: key };
      return hit;
    }
    function onDown(e) {
      if (e.button !== 0 && e.pointerType === 'mouse') return;
      if (!editMode) return;
      closeEditor(true);
      focusNoScroll(svg);
      var w = world(e);
      var t = e.target;
      if (isChart) {
        var cp = t.closest ? t.closest('[data-point]') : null;
        var xl = t.closest ? t.closest('[data-xlabel]') : null;
        var lg = t.closest ? t.closest('[data-series]') : null;
        var ck = cp ? 'p' + cp.getAttribute('data-point') : xl ? 'x' + xl.getAttribute('data-xlabel') : lg ? 's' + lg.getAttribute('data-series') : '';
        if (ck && isDbl(e, ck)) {
          e.preventDefault(); // 阻止默认 mousedown 聚焦 svg，否则编辑框立即 blur 关闭
          drag = null;
          if (cp) { var pp0 = cp.getAttribute('data-point').split(':'); chartEdit({ type: 'point', s: +pp0[0], i: +pp0[1] }); }
          else if (xl) chartEdit({ type: 'xlabel', i: +xl.getAttribute('data-xlabel') });
          else chartEdit({ type: 'series', s: +lg.getAttribute('data-series') });
          return;
        }
        try { svg.setPointerCapture(e.pointerId); } catch (err) { /* 合成指针事件可能无活动 pointerId */ }
        if (cp) {
          var pp = cp.getAttribute('data-point').split(':');
          selection = { type: 'point', s: +pp[0], i: +pp[1] };
          drag = { type: 'cpoint', s: +pp[0], i: +pp[1], moved: false };
          hideTip();
        } else if (xl) selection = { type: 'xlabel', i: +xl.getAttribute('data-xlabel') };
        else if (lg) selection = { type: 'series', s: +lg.getAttribute('data-series') };
        else selection = null;
        render();
        return;
      }
      var port = t.closest ? t.closest('[data-port]') : null;
      var resize = t.closest ? t.closest('[data-resize]') : null;
      var nodeG = t.closest ? t.closest('[data-nid]') : null;
      var edgeG = t.closest ? t.closest('[data-eid]') : null;
      var gk = nodeG ? 'n' + nodeG.getAttribute('data-nid') : edgeG ? 'e' + edgeG.getAttribute('data-eid') : (!port && !resize ? 'bg' : '');
      if (gk && isDbl(e, gk)) {
        e.preventDefault(); // 同上：保住编辑框焦点
        drag = null;
        if (nodeG) { var dn = byId(data, nodeG.getAttribute('data-nid')); if (dn) editNode(dn); }
        else if (edgeG) { var de = null; data.edges.forEach(function (x) { if (x.id === edgeG.getAttribute('data-eid')) de = x; }); if (de) editEdge(de); }
        else addNode(w[0], w[1]);
        return;
      }
      try { svg.setPointerCapture(e.pointerId); } catch (err) { /* 同上 */ }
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
      if (!editMode) { if (isChart) chartHover(e); return; }
      var w = world(e);
      if (!drag) {
        if (isChart) { chartHover(e); return; }
        var g = e.target.closest ? e.target.closest('[data-nid]') : null;
        var id = g ? g.getAttribute('data-nid') : null;
        if (id !== hoverId) { hoverId = id; scheduleRender(); }
        return;
      }
      if (drag.type === 'cpoint') {
        var cs = data.series[drag.s];
        if (!cs || !CL) return;
        if (!drag.moved) { drag.moved = true; pushUndo(); }
        var dec = CL.step >= 1 ? 0 : (CL.step >= 0.1 ? 1 : 2);
        cs.values[drag.i] = +invY(w[1]).toFixed(dec);
        scheduleRender();
      } else if (drag.type === 'move') {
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
        var ps = rect().scale;
        view.x = drag.vx + (e.clientX - drag.sx) / ps;
        view.y = drag.vy + (e.clientY - drag.sy) / ps;
        applyView();
      } else if (drag.type === 'link') {
        drag.wx = w[0]; drag.wy = w[1];
        var target = nodeAt(data, w[0], w[1], drag.from);
        hoverId = target ? target.id : null;
        scheduleRender();
      }
    }
    function onUp(e) {
      if (!editMode) { drag = null; return; }
      if (!drag) return;
      var d = drag; drag = null;
      if (d.type === 'link') {
        var w = world(e);
        var target = nodeAt(data, w[0], w[1], d.from);
        if (target) addEdge(d.from, target.id);
        render();
      } else if ((d.type === 'move' || d.type === 'resize' || d.type === 'cpoint') && d.moved) {
        autosave();
      }
    }
    function onWheel(e) {
      if (!editMode || isChart) return;
      e.preventDefault();
      var r = rect();
      zoomAt(e.deltaY < 0 ? 1.12 : 1 / 1.12, (e.clientX - r.left) / r.scale, (e.clientY - r.top) / r.scale);
    }
    function onKey(e) {
      if (editor || !editMode) return;
      var meta = e.ctrlKey || e.metaKey;
      if (meta && e.key.toLowerCase() === 'z') { e.preventDefault(); e.shiftKey ? redo() : undo(); return; }
      if (meta && e.key.toLowerCase() === 'y') { e.preventDefault(); redo(); return; }
      if (e.key === 'Delete' || e.key === 'Backspace') { e.preventDefault(); deleteSelection(); return; }
      if (e.key === 'Escape') { connectFrom = null; selection = null; render(); return; }
      if (e.key === ' ') { e.preventDefault(); return; } // 编辑态空格不滚动页面/不触发容器翻页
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
    svg.addEventListener('wheel', onWheel, { passive: false });
    svg.addEventListener('keydown', onKey);
    svg.addEventListener('pointerleave', hideTip);
    window.addEventListener('resize', scheduleRender);
    window.addEventListener('beforeunload', function () { clearTimeout(saveTimer); persist(); });

    // 编辑态屏蔽容器（PPT deck 等）的全局手势：翻页键盘/滚轮/滑动/点击。
    // 冒泡阶段在 root 拦截：自身 svg/bar/fab 监听先执行，document/window 上的容器监听不再收到。
    function shield(e) { if (editMode && root.contains(e.target)) e.stopPropagation(); }
    ['keydown', 'click', 'dblclick', 'wheel', 'pointerdown', 'pointermove', 'pointerup', 'touchstart', 'touchmove'].forEach(function (t) {
      root.addEventListener(t, shield);
    });

    // 隐藏幻灯片（display:none）挂载时尺寸为 0：首次可见时补 fit/render；打印前重排
    if (typeof IntersectionObserver === 'function') {
      new IntersectionObserver(function (entries) {
        entries.forEach(function (en) {
          if (!en.isIntersecting) return;
          if (!isChart && !fitted) fit();
          scheduleRender();
        });
      }, { threshold: 0.05 }).observe(root);
    }
    window.addEventListener('beforeprint', function () { if (!isChart) fit(); scheduleRender(); });
    window.addEventListener('afterprint', scheduleRender);

    // ── 导出 ──
    function exportPng() {
      var bb = isChart ? { x: 0, y: 0, w: rect().width, h: rect().height } : bbox(data);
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
          var wantChart = incoming.kind === 'chart';
          if (wantChart !== isChart) { toast('导入失败：数据类型不匹配（流程图/趋势图）'); return; }
          if (isChart) {
            if (!Array.isArray(incoming.labels) || !Array.isArray(incoming.series)) throw new Error('bad');
            pushUndo();
            data.labels = incoming.labels;
            data.series = incoming.series;
            data.series.forEach(function (s, si) {
              if (!Array.isArray(s.values)) s.values = [];
              if (!s.name) s.name = '系列' + (si + 1);
              if (!s.color) s.color = CHART_COLORS[si % CHART_COLORS.length];
              while (s.values.length < data.labels.length) s.values.push(0);
            });
            if (incoming.area != null) data.area = !!incoming.area;
            if (incoming.yUnit != null) data.yUnit = incoming.yUnit;
            selection = null;
            mutated();
            toast('已导入 JSON');
            return;
          }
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
      else if (act === 'addpoint') {
        pushUndo();
        data.labels.push('点' + (data.labels.length + 1));
        data.series.forEach(function (s) { s.values.push(s.values.length ? s.values[s.values.length - 1] : 0); });
        selection = { type: 'xlabel', i: data.labels.length - 1 };
        mutated();
      }
      else if (act === 'addseries') {
        pushUndo();
        data.series.push({ name: '系列' + (data.series.length + 1), color: CHART_COLORS[data.series.length % CHART_COLORS.length], values: data.labels.map(function () { return 0; }) });
        selection = { type: 'series', s: data.series.length - 1 };
        mutated();
      }
      else if (act === 'done') setEditMode(false);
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

    if (!isChart) fit();
    setEditMode(false);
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
    // 文档被原地重写（document.open/write）后旧实例指向已脱离节点：先清理再挂载
    for (var j = registry.length - 1; j >= 0; j--) {
      if (!registry[j].scriptEl.isConnected) registry.splice(j, 1);
    }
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
    version: 2,
    mountAll: mountAll,
    instances: registry,
    saveHtml: buildSavedHtml
  };
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', mountAll);
  else mountAll();
  // document.open/write 原地重写后：内联脚本可能不再执行、window 监听被清空，
  // 但定时器与闭包仍在——检测到实例脱离文档时自动重挂载（对正常页面无副作用）
  setInterval(function () {
    if (registry.length && registry[0].scriptEl && !registry[0].scriptEl.isConnected) mountAll();
  }, 1200);
})();