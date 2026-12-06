// Declarative generative-UI protocol (路线二：界面描述与渲染解耦).
//
// The agent emits ```a2ui fenced JSON blocks inside its reply — a structured
// interface DESCRIPTION, never HTML/JS. The host validates the description
// against a fixed component registry (the generation ceiling) and renders it
// with native React components (see components/GenUi.tsx). Interaction flows
// back as three strictly separated event kinds:
//   value   — control changes, debounced, only update context (never a turn)
//   action  — explicit clicks, immediate, idempotent via requestId, costly
//             ones require a second confirmation
//   context — low-frequency browsing signals, reference only, never commands

export const GEN_UI_VERSION = 1;

/// Host-side resource ceilings (文档 §6：深度与节点数上限，防资源耗尽).
export const LIMITS = {
  maxDepth: 5,
  maxNodes: 80,
  maxChildren: 24,
  maxString: 2000,
  maxSpeech: 300,
  maxOptions: 20,
  maxRows: 50,
  maxColumns: 10,
  maxSeries: 6,
  maxPoints: 60,
  maxStats: 12,
  maxKv: 30,
  maxButtons: 6,
  maxSlots: 60,
  maxSelectOptions: 30,
  maxPayloadBytes: 2000,
  maxTtlSeconds: 3600,
};

/// The component registry — ONLY these components can ever be rendered.
export const COMPONENTS = [
  'stack', 'text', 'divider', 'notice',
  'stat-grid', 'kv-list', 'table', 'option-list', 'trend-chart', 'progress',
  'slider', 'stepper', 'toggle', 'select', 'chips', 'time-slots',
  'actions', 'confirm-bar',
] as const;

export type ComponentName = (typeof COMPONENTS)[number];

export interface UiAction {
  id: string;
  label: string;
  payload?: Record<string, unknown>;
  /// Present → the host MUST show a second confirmation before sending.
  confirm?: string;
  style?: 'primary' | 'danger' | 'ghost';
}

export interface UiNode {
  component: string;
  props?: Record<string, unknown>;
  children?: UiNode[];
}

export interface UiDesc {
  version: number;
  id: string;
  title?: string;
  /// 播报稿：1–3 句口语化摘要，界面出现时由宿主朗读。
  speech?: string;
  /// 易变数据的存活秒数；到期后界面标记过期并要求重新核对。
  ttlSeconds?: number;
  /// 数据核对时间（展示用，ISO 或 HH:mm）。
  dataAsOf?: string;
  root: UiNode;
}

export type UiEvent =
  | { kind: 'value'; uiId: string; title?: string; bind: string; value: unknown }
  | { kind: 'context'; uiId: string; title?: string; event: string; data?: unknown }
  | {
      kind: 'action'; uiId: string; title?: string; actionId: string;
      requestId: string; payload?: Record<string, unknown>;
      /// Canonical user-message text; the gateway runs the turn with exactly
      /// this content so the persisted bubble matches the task fingerprint.
      content: string;
    };

// ── Message segmentation ──────────────────────────────────────────────

export type Segment =
  | { type: 'markdown'; text: string }
  | { type: 'ui'; desc: UiDesc }
  | { type: 'ui_invalid'; reason: string; raw: string; title?: string; speech?: string }
  | { type: 'ui_pending' };

const A2UI_OPEN = /^\s*```a2ui\s*$/;
const FENCE_CLOSE = /^\s*```\s*$/;
const FENCE_ANY = /^\s*```/;

/// Split assistant message content into markdown / UI segments. While the
/// message is still streaming, an unterminated a2ui block yields a pending
/// segment so the host can show a skeleton (流式渐进渲染).
export function parseSegments(content: string, streaming = false): Segment[] {
  const lines = content.split('\n');
  const out: Segment[] = [];
  let md: string[] = [];
  const flushMd = () => {
    const text = md.join('\n');
    md = [];
    if (text.trim()) out.push({ type: 'markdown', text });
  };
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    if (A2UI_OPEN.test(line)) {
      flushMd();
      i++;
      const body: string[] = [];
      let closed = false;
      while (i < lines.length) {
        if (FENCE_CLOSE.test(lines[i])) { closed = true; i++; break; }
        body.push(lines[i]);
        i++;
      }
      const raw = body.join('\n');
      if (!closed) {
        if (streaming) { out.push({ type: 'ui_pending' }); return out; }
        out.push({ type: 'ui_invalid', reason: '界面描述未闭合', raw });
        continue;
      }
      let parsed: unknown;
      try { parsed = JSON.parse(raw); } catch {
        out.push({ type: 'ui_invalid', reason: 'JSON 解析失败', raw });
        continue;
      }
      const v = validateDesc(parsed);
      if (v.ok) out.push({ type: 'ui', desc: v.desc });
      else {
        const obj = (parsed ?? {}) as Record<string, unknown>;
        out.push({
          type: 'ui_invalid', reason: v.reason, raw,
          title: typeof obj.title === 'string' ? obj.title : undefined,
          speech: typeof obj.speech === 'string' ? obj.speech : undefined,
        });
      }
    } else if (FENCE_ANY.test(line)) {
      // Other fenced code (html/json/…): copy verbatim, never interpret.
      md.push(line);
      i++;
      while (i < lines.length && !FENCE_CLOSE.test(lines[i])) { md.push(lines[i]); i++; }
      if (i < lines.length) { md.push(lines[i]); i++; }
    } else {
      md.push(line);
      i++;
    }
  }
  flushMd();
  return out;
}

/// Collect the broadcast scripts of all valid UI blocks in a message.
export function collectSpeeches(content: string): string[] {
  const speeches: string[] = [];
  for (const seg of parseSegments(content)) {
    if (seg.type === 'ui' && seg.desc.speech?.trim()) speeches.push(seg.desc.speech.trim());
  }
  return speeches;
}

// ── Validation (取模板前的校验：白名单 + 资源上限) ─────────────────────

type VResult = { ok: true; desc: UiDesc } | { ok: false; reason: string };

const fail = (reason: string): VResult => ({ ok: false, reason });

function isObj(v: unknown): v is Record<string, unknown> {
  return !!v && typeof v === 'object' && !Array.isArray(v);
}

function str(v: unknown, max = LIMITS.maxString): v is string {
  return typeof v === 'string' && v.length <= max;
}

function num(v: unknown): v is number {
  return typeof v === 'number' && Number.isFinite(v);
}

function arr(v: unknown, min: number, max: number): v is unknown[] {
  return Array.isArray(v) && v.length >= min && v.length <= max;
}

/// Deep size/depth guard for prop payloads (no unbounded trees). The deepest
/// legitimate registry path is option-list.props.options[].action.payload.k.v
/// (depth 6); fields[].label sits at depth 5. Size stays bounded by the array/
/// key/string caps below plus each component's own counts and payload bytes.
function propShapeOk(v: unknown, depth = 0): boolean {
  if (depth > 6) return false;
  if (typeof v === 'string') return v.length <= LIMITS.maxString;
  if (typeof v === 'number') return Number.isFinite(v);
  if (typeof v === 'boolean' || v === null || v === undefined) return true;
  if (Array.isArray(v)) return v.length <= LIMITS.maxNodes && v.every((x) => propShapeOk(x, depth + 1));
  if (isObj(v)) return Object.keys(v).length <= 40 && Object.values(v).every((x) => propShapeOk(x, depth + 1));
  return false;
}

function actionOk(v: unknown): v is UiAction {
  if (!isObj(v)) return false;
  if (!str(v.id, 64) || !(v.id as string).trim()) return false;
  if (!str(v.label, 120) || !(v.label as string).trim()) return false;
  if (v.confirm !== undefined && !str(v.confirm, 500)) return false;
  if (v.style !== undefined && !['primary', 'danger', 'ghost'].includes(v.style as string)) return false;
  if (v.payload !== undefined) {
    if (!isObj(v.payload)) return false;
    if (JSON.stringify(v.payload).length > LIMITS.maxPayloadBytes) return false;
    if (!propShapeOk(v.payload)) return false;
  }
  return true;
}

function bindOk(v: unknown): v is string {
  return str(v, 64) && /^[A-Za-z0-9_.-]+$/.test(v as string);
}

function validateProps(component: string, p: Record<string, unknown>): string | null {
  switch (component) {
    case 'stack':
      if (p.direction !== undefined && !['vertical', 'horizontal'].includes(p.direction as string)) return 'stack.direction 非法';
      if (p.gap !== undefined && (!num(p.gap) || p.gap < 0 || p.gap > 48)) return 'stack.gap 非法';
      return null;
    case 'text':
      if (!str(p.text) || !(p.text as string).trim()) return 'text.text 缺失';
      if (p.variant !== undefined && !['title', 'subtitle', 'body', 'caption', 'metric'].includes(p.variant as string)) return 'text.variant 非法';
      return null;
    case 'divider':
      return null;
    case 'notice':
      if (!str(p.text) || !(p.text as string).trim()) return 'notice.text 缺失';
      if (p.tone !== undefined && !['info', 'success', 'warning', 'danger'].includes(p.tone as string)) return 'notice.tone 非法';
      return null;
    case 'stat-grid': {
      if (!arr(p.stats, 1, LIMITS.maxStats)) return 'stat-grid.stats 数量非法';
      for (const s of p.stats as unknown[]) {
        if (!isObj(s) || !str(s.label, 120) || !(str(s.value, 120) || num(s.value))) return 'stat-grid 项缺少 label/value';
      }
      return null;
    }
    case 'kv-list': {
      if (!arr(p.items, 1, LIMITS.maxKv)) return 'kv-list.items 数量非法';
      for (const it of p.items as unknown[]) {
        if (!isObj(it) || !str(it.label, 120) || !str(it.value, 500)) return 'kv-list 项缺少 label/value';
      }
      return null;
    }
    case 'table': {
      if (!arr(p.columns, 1, LIMITS.maxColumns)) return 'table.columns 数量非法';
      for (const c of p.columns as unknown[]) {
        if (!isObj(c) || !str(c.key, 64) || !str(c.label, 120)) return 'table 列缺少 key/label';
      }
      if (!arr(p.rows, 0, LIMITS.maxRows)) return 'table.rows 数量非法';
      for (const r of p.rows as unknown[]) if (!isObj(r) || !propShapeOk(r)) return 'table 行非法';
      return null;
    }
    case 'option-list': {
      if (!arr(p.options, 1, LIMITS.maxOptions)) return 'option-list.options 数量非法';
      for (const o of p.options as unknown[]) {
        if (!isObj(o) || !str(o.id, 64) || !str(o.title, 200)) return 'option 缺少 id/title';
        if (o.fields !== undefined) {
          if (!arr(o.fields, 0, 8)) return 'option.fields 数量非法';
          for (const f of o.fields as unknown[]) {
            if (!isObj(f) || !str(f.label, 60) || !(str(f.value, 200) || num(f.value))) return 'field 缺少 label/value';
          }
        }
        if (o.tags !== undefined && (!arr(o.tags, 0, 6) || !(o.tags as unknown[]).every((t) => str(t, 40)))) return 'option.tags 非法';
        if (o.action !== undefined && !actionOk(o.action)) return 'option.action 非法';
      }
      if (p.mode !== undefined && !['single', 'multi', 'none'].includes(p.mode as string)) return 'option-list.mode 非法';
      if (p.mode !== 'none' && p.bind !== undefined && !bindOk(p.bind)) return 'option-list.bind 非法';
      if (p.selectAction !== undefined && !actionOk(p.selectAction)) return 'selectAction 非法';
      return null;
    }
    case 'trend-chart': {
      if (!arr(p.labels, 2, LIMITS.maxPoints) || !(p.labels as unknown[]).every((l) => str(l, 40))) return 'trend-chart.labels 非法';
      if (!arr(p.series, 1, LIMITS.maxSeries)) return 'trend-chart.series 数量非法';
      const n = (p.labels as unknown[]).length;
      for (const s of p.series as unknown[]) {
        if (!isObj(s) || !str(s.name, 60)) return 'series 缺少 name';
        if (!arr(s.values, n, n) || !(s.values as unknown[]).every(num)) return 'series.values 长度必须与 labels 一致';
        if (s.color !== undefined && !str(s.color, 32)) return 'series.color 非法';
      }
      return null;
    }
    case 'progress': {
      if (p.steps !== undefined) {
        if (!arr(p.steps, 1, 10)) return 'progress.steps 数量非法';
        for (const s of p.steps as unknown[]) {
          if (!isObj(s) || !str(s.label, 120) || !['done', 'active', 'todo'].includes(s.state as string)) return 'step 缺少 label/state';
        }
        return null;
      }
      if (!num(p.value)) return 'progress.value 缺失';
      if (p.max !== undefined && (!num(p.max) || p.max <= 0)) return 'progress.max 非法';
      return null;
    }
    case 'slider':
    case 'stepper': {
      if (!bindOk(p.bind)) return `${component}.bind 缺失`;
      if (!num(p.min) || !num(p.max) || p.min >= p.max) return `${component} min/max 非法`;
      if (!num(p.value)) return `${component}.value 缺失`;
      if (p.step !== undefined && (!num(p.step) || p.step <= 0)) return `${component}.step 非法`;
      if (p.label !== undefined && !str(p.label, 120)) return `${component}.label 非法`;
      if (p.unit !== undefined && !str(p.unit, 20)) return `${component}.unit 非法`;
      return null;
    }
    case 'toggle':
      if (!bindOk(p.bind)) return 'toggle.bind 缺失';
      if (typeof p.value !== 'boolean') return 'toggle.value 必须是布尔';
      if (p.label !== undefined && !str(p.label, 120)) return 'toggle.label 非法';
      return null;
    case 'select': {
      if (!bindOk(p.bind)) return 'select.bind 缺失';
      if (!arr(p.options, 1, LIMITS.maxSelectOptions)) return 'select.options 数量非法';
      for (const o of p.options as unknown[]) {
        if (!isObj(o) || !str(o.value, 120) || !str(o.label, 120)) return 'select 项缺少 value/label';
      }
      return null;
    }
    case 'chips': {
      if (!bindOk(p.bind)) return 'chips.bind 缺失';
      if (!arr(p.options, 1, LIMITS.maxSelectOptions)) return 'chips.options 数量非法';
      for (const o of p.options as unknown[]) {
        if (!isObj(o) || !str(o.value, 120) || !str(o.label, 120)) return 'chips 项缺少 value/label';
      }
      if (p.value !== undefined && (!Array.isArray(p.value) || !(p.value as unknown[]).every((x) => str(x, 120)))) return 'chips.value 非法';
      return null;
    }
    case 'time-slots': {
      if (!bindOk(p.bind)) return 'time-slots.bind 缺失';
      if (!arr(p.slots, 1, LIMITS.maxSlots)) return 'time-slots.slots 数量非法';
      for (const s of p.slots as unknown[]) {
        if (!isObj(s) || !str(s.id, 64) || !str(s.label, 60)) return 'slot 缺少 id/label';
        if (s.day !== undefined && !str(s.day, 40)) return 'slot.day 非法';
      }
      if (p.days !== undefined) {
        if (!arr(p.days, 1, 14)) return 'time-slots.days 数量非法';
        for (const d of p.days as unknown[]) {
          if (!isObj(d) || !str(d.date, 40) || !str(d.label, 40)) return 'day 缺少 date/label';
        }
      }
      return null;
    }
    case 'actions': {
      if (!arr(p.buttons, 1, LIMITS.maxButtons)) return 'actions.buttons 数量非法';
      for (const b of p.buttons as unknown[]) if (!actionOk(b)) return 'actions 按钮非法';
      return null;
    }
    case 'confirm-bar': {
      if (typeof p.summary === 'string') { if (!str(p.summary, 500)) return 'confirm-bar.summary 非法'; }
      else if (Array.isArray(p.summary)) {
        if (!arr(p.summary, 1, LIMITS.maxKv)) return 'confirm-bar.summary 数量非法';
        for (const it of p.summary as unknown[]) {
          if (!isObj(it) || !str(it.label, 120) || !str(it.value, 300)) return 'summary 项缺少 label/value';
        }
      } else return 'confirm-bar.summary 缺失';
      if (!actionOk(p.confirm)) return 'confirm-bar.confirm 缺失';
      if (p.cancel !== undefined && !actionOk(p.cancel)) return 'confirm-bar.cancel 非法';
      return null;
    }
    default:
      return `未知组件 ${component}`;
  }
}

/// Validate a parsed description against the registry + resource ceilings.
/// Any failure degrades to a plain-text card with an observable reason.
export function validateDesc(v: unknown): VResult {
  if (!isObj(v)) return fail('描述必须是 JSON 对象');
  if (v.version !== GEN_UI_VERSION) return fail(`version 必须为 ${GEN_UI_VERSION}`);
  if (!str(v.id, 64) || !(v.id as string).trim()) return fail('缺少合法 id');
  if (v.title !== undefined && !str(v.title, 200)) return fail('title 非法');
  if (v.speech !== undefined && !str(v.speech, LIMITS.maxSpeech)) return fail('speech 超长');
  if (v.ttlSeconds !== undefined && (!num(v.ttlSeconds) || v.ttlSeconds < 5 || v.ttlSeconds > LIMITS.maxTtlSeconds)) return fail('ttlSeconds 非法');
  if (v.dataAsOf !== undefined && !str(v.dataAsOf, 40)) return fail('dataAsOf 非法');
  if (!isObj(v.root)) return fail('缺少 root 节点');

  let count = 0;
  const walk = (node: unknown, depth: number): string | null => {
    if (depth > LIMITS.maxDepth) return `组件树深度超过 ${LIMITS.maxDepth}`;
    if (!isObj(node)) return '节点必须是对象';
    count++;
    if (count > LIMITS.maxNodes) return `节点数超过 ${LIMITS.maxNodes}`;
    const component = node.component;
    if (typeof component !== 'string' || !(COMPONENTS as readonly string[]).includes(component)) {
      return `组件「${String(component)}」不在注册表内`;
    }
    const props = node.props === undefined ? {} : node.props;
    if (!isObj(props)) return `${component}.props 必须是对象`;
    if (!propShapeOk(props)) return `${component}.props 超出资源上限`;
    const err = validateProps(component, props);
    if (err) return err;
    if (node.children !== undefined) {
      if (!Array.isArray(node.children) || node.children.length > LIMITS.maxChildren) return `${component}.children 数量非法`;
      for (const c of node.children) {
        const e = walk(c, depth + 1);
        if (e) return e;
      }
    }
    return null;
  };
  const err = walk(v.root, 1);
  if (err) return fail(err);
  return { ok: true, desc: v as unknown as UiDesc };
}

// ── Event helpers ─────────────────────────────────────────────────────

export function newRequestId(uiId: string, actionId: string): string {
  return `${uiId}.${actionId}.${Date.now().toString(36)}.${Math.random().toString(36).slice(2, 8)}`;
}

/// Canonical user-message text for an action. The gateway runs the agent
/// turn with exactly this string; the chat bubble persists the same text so
/// reconnect replay fingerprints match.
export function buildActionContent(
  desc: Pick<UiDesc, 'id' | 'title'>,
  action: Pick<UiAction, 'id' | 'label' | 'payload'>,
  values?: Record<string, unknown>,
): string {
  const lines = [
    `[界面动作] ${action.label}`,
    `界面: ${desc.title || desc.id} (id=${desc.id})`,
    `动作: ${action.id}`,
    `参数: ${JSON.stringify(action.payload ?? {})}`,
  ];
  if (values && Object.keys(values).length > 0) {
    lines.push(`界面当前值: ${JSON.stringify(values)}`);
  }
  return lines.join('\n');
}

/// Initial control values declared by the description (bind → value).
export function initialValues(desc: UiDesc): Record<string, unknown> {
  const values: Record<string, unknown> = {};
  const walk = (node: UiNode) => {
    const p = node.props ?? {};
    const bind = p.bind;
    if (typeof bind === 'string' && bind && p.value !== undefined && values[bind] === undefined) {
      values[bind] = p.value;
    }
    (node.children ?? []).forEach(walk);
  };
  walk(desc.root);
  return values;
}