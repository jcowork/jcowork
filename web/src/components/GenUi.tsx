// Native renderer for the declarative generative-UI protocol (路线二).
//
// The agent only ever supplies a validated JSON description (utils/genUi.ts);
// every pixel here is drawn by host-owned React components — no model HTML or
// JavaScript is executed. Interaction closes the loop through three event
// kinds with strictly different semantics:
//   value   → debounced 220ms, context update only, never re-renders the turn
//   action  → immediate, idempotent requestId, second confirmation when costly
//   context → low-frequency browsing signals, never treated as commands
// Volatile data carries a TTL: the card counts down, flags expiry and offers
// a re-verify action instead of silently serving stale numbers.

import { useState, useEffect, useRef, useCallback, useMemo } from 'react';
import { useT } from '../i18n';
import type { UiDesc, UiNode, UiAction, UiEvent } from '../utils/genUi';
import { newRequestId, buildActionContent, initialValues } from '../utils/genUi';

// ── Palette: console dark + electric blue / cyan accent family ────────
const C = {
  accent: '#4f8cff',
  cyan: '#22d3ee',
  text: '#e8edf7',
  sub: '#93a0b8',
  muted: '#5d6b85',
  panel: '#131b2c',
  line: 'rgba(120,140,180,0.18)',
  success: '#34d399',
  warning: '#f5a524',
  danger: '#fb5e5e',
  violet: '#a78bfa',
  magenta: '#f472b6',
};
const CHART_COLORS = ['#4f8cff', '#22d3ee', '#f5a524', '#34d399', '#f472b6', '#a78bfa', '#fb5e5e', '#facc15'];
const toneColor = (tone?: string): string =>
  tone === 'success' ? C.success : tone === 'warning' ? C.warning : tone === 'danger' ? C.danger : tone === 'info' ? C.accent : C.text;

type TFn = ReturnType<typeof useT>;

interface Ctx {
  values: Record<string, unknown>;
  setValue: (bind: string, value: unknown) => void;
  fireAction: (action: UiAction, forced?: boolean) => void;
  inspect: (data: unknown) => void;
  busy: boolean;
  expired: boolean;
  t: TFn;
}

// ── Prop shapes (guaranteed by the validator before render) ───────────
interface ActionProps { buttons: UiAction[]; align?: string }
interface OptionField { label: string; value: string | number; tone?: string }
interface OptionItem { id: string; title: string; subtitle?: string; fields?: OptionField[]; badge?: string; tags?: string[]; action?: UiAction }
interface OptionListProps { options: OptionItem[]; mode?: 'single' | 'multi' | 'none'; bind?: string; selectAction?: UiAction }
interface Series { name: string; values: number[]; color?: string }
interface TrendProps { labels: string[]; series: Series[]; yUnit?: string; area?: boolean }
interface Slot { id: string; label: string; disabled?: boolean; day?: string }
interface TimeSlotsProps { bind: string; label?: string; days?: { date: string; label: string }[]; slots: Slot[]; value?: string }
interface ConfirmBarProps { summary: string | { label: string; value: string }[]; confirm: UiAction; cancel?: UiAction }

const fmtNum = (v: number): string => {
  if (!Number.isFinite(v)) return '–';
  const abs = Math.abs(v);
  if (abs >= 10000) return (v / 1000).toFixed(1).replace(/\.0$/, '') + 'k';
  if (Number.isInteger(v)) return String(v);
  return v.toFixed(abs < 10 ? 2 : 1).replace(/\.?0+$/, '');
};

// ── Shared action button ──────────────────────────────────────────────
function ActionButton({ action, ctx, small }: { action: UiAction; ctx: Ctx; small?: boolean }) {
  const style = action.style ?? 'primary';
  return (
    <button
      className={`gui-btn gui-btn-${style}`}
      disabled={ctx.busy}
      title={ctx.busy ? ctx.t('uiBusy') : action.confirm || undefined}
      onClick={(e) => { e.stopPropagation(); ctx.fireAction(action); }}
      style={{ padding: small ? '5px 12px' : '8px 16px', fontSize: small ? 12 : 13, flexShrink: 0 }}
    >
      {action.label}
    </button>
  );
}

// ── Leaf components ───────────────────────────────────────────────────

function TextNode({ p }: { p: { text: string; variant?: string; tone?: string } }) {
  const v = p.variant ?? 'body';
  const styles: Record<string, React.CSSProperties> = {
    title: { fontSize: 17, fontWeight: 700, color: C.text, letterSpacing: '0.2px' },
    subtitle: { fontSize: 13.5, fontWeight: 600, color: '#9cc0ff' },
    body: { fontSize: 13.5, color: C.text, lineHeight: 1.65 },
    caption: { fontSize: 12, color: C.sub, lineHeight: 1.55 },
    metric: { fontSize: 24, fontWeight: 800, color: C.cyan, fontVariantNumeric: 'tabular-nums' },
  };
  return <div style={{ whiteSpace: 'pre-wrap', wordBreak: 'break-word', ...styles[v], ...(p.tone ? { color: toneColor(p.tone) } : {}) }}>{p.text}</div>;
}

function Notice({ p }: { p: { text: string; tone?: string } }) {
  const tone = p.tone ?? 'info';
  const color = toneColor(tone);
  const icon = tone === 'success' ? '✅' : tone === 'warning' ? '⚠️' : tone === 'danger' ? '⛔' : 'ℹ️';
  return (
    <div style={{ display: 'flex', gap: 8, alignItems: 'flex-start', padding: '9px 12px', borderRadius: 8, borderLeft: `3px solid ${color}`, background: `${color}14`, fontSize: 12.5, color: C.text, lineHeight: 1.55 }}>
      <span style={{ flexShrink: 0 }}>{icon}</span>
      <span style={{ whiteSpace: 'pre-wrap', wordBreak: 'break-word' }}>{p.text}</span>
    </div>
  );
}

function StatGrid({ p }: { p: { stats: { label: string; value: string | number; unit?: string; delta?: string; tone?: string }[] } }) {
  return (
    <div style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fit, minmax(118px, 1fr))', gap: 8 }}>
      {p.stats.map((s, i) => (
        <div key={i} style={{ padding: '10px 12px', borderRadius: 10, background: C.panel, border: `1px solid ${C.line}` }}>
          <div style={{ fontSize: 11, color: C.sub, marginBottom: 4, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{s.label}</div>
          <div style={{ display: 'flex', alignItems: 'baseline', gap: 3 }}>
            <span style={{ fontSize: 21, fontWeight: 800, color: s.tone ? toneColor(s.tone) : C.text, fontVariantNumeric: 'tabular-nums' }}>{s.value}</span>
            {s.unit && <span style={{ fontSize: 11, color: C.muted }}>{s.unit}</span>}
          </div>
          {s.delta && (
            <div style={{ fontSize: 11, marginTop: 3, color: s.delta.startsWith('-') ? C.danger : C.success }}>
              {s.delta.startsWith('-') ? '▼' : '▲'} {s.delta.replace(/^[+-]/, '')}
            </div>
          )}
        </div>
      ))}
    </div>
  );
}

function KvList({ p }: { p: { items: { label: string; value: string }[] } }) {
  return (
    <div style={{ borderRadius: 10, border: `1px solid ${C.line}`, overflow: 'hidden' }}>
      {p.items.map((it, i) => (
        <div key={i} style={{ display: 'flex', justifyContent: 'space-between', gap: 12, padding: '7px 12px', fontSize: 12.5, background: i % 2 ? 'transparent' : 'rgba(19,27,44,0.55)' }}>
          <span style={{ color: C.sub, flexShrink: 0 }}>{it.label}</span>
          <span style={{ color: C.text, fontWeight: 600, textAlign: 'right', wordBreak: 'break-word' }}>{it.value}</span>
        </div>
      ))}
    </div>
  );
}

function Table({ p }: { p: { columns: { key: string; label: string; align?: string }[]; rows: Record<string, unknown>[] } }) {
  return (
    <div className="gui-scroll" style={{ overflow: 'auto', maxHeight: 280, borderRadius: 10, border: `1px solid ${C.line}` }}>
      <table style={{ width: '100%', borderCollapse: 'collapse', fontSize: 12.5 }}>
        <thead>
          <tr>
            {p.columns.map((c) => (
              <th key={c.key} style={{ position: 'sticky', top: 0, background: '#182238', color: '#9cc0ff', fontWeight: 600, textAlign: (c.align as 'left' | 'right' | 'center') ?? 'left', padding: '8px 12px', borderBottom: `1px solid ${C.line}`, whiteSpace: 'nowrap', zIndex: 1 }}>
                {c.label}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {p.rows.map((r, i) => (
            <tr key={i} style={{ background: i % 2 ? 'transparent' : 'rgba(19,27,44,0.45)' }}>
              {p.columns.map((c) => {
                const v = r[c.key];
                return (
                  <td key={c.key} style={{ padding: '7px 12px', color: C.text, textAlign: (c.align as 'left' | 'right' | 'center') ?? 'left', borderBottom: `1px solid rgba(120,140,180,0.08)`, fontVariantNumeric: 'tabular-nums', whiteSpace: 'nowrap' }}>
                    {v === undefined || v === null ? '–' : String(v)}
                  </td>
                );
              })}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

function OptionList({ p, ctx }: { p: OptionListProps; ctx: Ctx }) {
  const mode = p.mode ?? 'single';
  const bind = p.bind ?? '';
  const cur = ctx.values[bind];
  const selectedIds: string[] = mode === 'multi' ? (Array.isArray(cur) ? (cur as string[]) : []) : typeof cur === 'string' && cur ? [cur] : [];
  const isSel = (id: string) => selectedIds.includes(id);
  const toggle = (id: string) => {
    if (mode === 'none') { ctx.inspect({ option: id }); return; }
    if (mode === 'multi') {
      ctx.setValue(bind, isSel(id) ? selectedIds.filter((x) => x !== id) : [...selectedIds, id]);
    } else {
      ctx.setValue(bind, id);
    }
  };
  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
      {p.options.map((o) => {
        const sel = isSel(o.id);
        return (
          <div
            key={o.id}
            className={`gui-opt${sel ? ' gui-selected' : ''}`}
            onClick={() => toggle(o.id)}
            role={mode === 'none' ? 'button' : mode === 'multi' ? 'checkbox' : 'radio'}
            aria-checked={mode !== 'none' ? sel : undefined}
            style={{ padding: '10px 12px', display: 'flex', gap: 10, alignItems: 'flex-start' }}
          >
            {mode !== 'none' && (
              <span style={{ width: 16, height: 16, marginTop: 2, flexShrink: 0, borderRadius: mode === 'multi' ? 4 : '50%', border: `2px solid ${sel ? C.accent : C.muted}`, background: sel ? C.accent : 'transparent', display: 'inline-flex', alignItems: 'center', justifyContent: 'center', fontSize: 10, color: '#fff', transition: 'all 0.15s' }}>
                {sel ? '✓' : ''}
              </span>
            )}
            <div style={{ flex: 1, minWidth: 0 }}>
              <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                <span style={{ fontSize: 13.5, fontWeight: 700, color: C.text }}>{o.title}</span>
                {o.badge && <span style={{ fontSize: 10, fontWeight: 700, color: '#0e1420', background: `linear-gradient(135deg, ${C.cyan}, ${C.accent})`, borderRadius: 999, padding: '1px 8px', flexShrink: 0 }}>{o.badge}</span>}
              </div>
              {o.subtitle && <div style={{ fontSize: 11.5, color: C.sub, marginTop: 2 }}>{o.subtitle}</div>}
              {o.fields && o.fields.length > 0 && (
                <div style={{ display: 'flex', flexWrap: 'wrap', gap: '4px 16px', marginTop: 7 }}>
                  {o.fields.map((f, fi) => (
                    <span key={fi} style={{ display: 'inline-flex', alignItems: 'baseline', gap: 5 }}>
                      <span style={{ fontSize: 10.5, color: C.muted }}>{f.label}</span>
                      <span style={{ fontSize: 12.5, fontWeight: 700, color: f.tone ? toneColor(f.tone) : '#cfe0ff', fontVariantNumeric: 'tabular-nums' }}>{f.value}</span>
                    </span>
                  ))}
                </div>
              )}
              {o.tags && o.tags.length > 0 && (
                <div style={{ display: 'flex', flexWrap: 'wrap', gap: 5, marginTop: 7 }}>
                  {o.tags.map((tag, ti) => (
                    <span key={ti} style={{ fontSize: 10.5, color: '#8fd6e8', background: 'rgba(34,211,238,0.1)', border: '1px solid rgba(34,211,238,0.25)', borderRadius: 999, padding: '1px 8px' }}>{tag}</span>
                  ))}
                </div>
              )}
            </div>
            {o.action && <ActionButton action={o.action} ctx={ctx} small />}
          </div>
        );
      })}
      {p.selectAction && mode !== 'none' && (
        <div style={{ display: 'flex', alignItems: 'center', gap: 10, marginTop: 2 }}>
          <span style={{ fontSize: 11.5, color: C.sub }}>
            {selectedIds.length > 0 ? `${ctx.t('uiSelected')} ${selectedIds.length}` : ctx.t('uiNoSelection')}
          </span>
          <div style={{ flex: 1 }} />
          <button
            className="gui-btn gui-btn-primary"
            disabled={ctx.busy || selectedIds.length === 0}
            title={ctx.busy ? ctx.t('uiBusy') : undefined}
            onClick={() => ctx.fireAction({ ...p.selectAction!, payload: { ...(p.selectAction!.payload ?? {}), selected: mode === 'multi' ? selectedIds : selectedIds[0] } })}
            style={{ padding: '7px 16px', fontSize: 12.5 }}
          >
            {p.selectAction.label}
          </button>
        </div>
      )}
    </div>
  );
}

function TrendChart({ p }: { p: TrendProps }) {
  const [hover, setHover] = useState<number | null>(null);
  const W = 560, H = 210, padL = 46, padR = 16, padT = 16, padB = 28;
  const n = p.labels.length;
  const { min, max } = useMemo(() => {
    const all = p.series.flatMap((s) => s.values);
    let lo = Math.min(...all), hi = Math.max(...all);
    if (lo === hi) { lo -= 1; hi += 1; }
    const pad = (hi - lo) * 0.1;
    return { min: lo - pad, max: hi + pad };
  }, [p.series]);
  const x = (i: number) => padL + (i * (W - padL - padR)) / Math.max(1, n - 1);
  const y = (v: number) => padT + (H - padT - padB) * (1 - (v - min) / (max - min));
  const colors = p.series.map((s, i) => s.color || CHART_COLORS[i % CHART_COLORS.length]);
  const xStep = Math.max(1, Math.ceil(n / 8));
  const onMove = (e: React.MouseEvent<SVGSVGElement>) => {
    const rect = e.currentTarget.getBoundingClientRect();
    const relX = ((e.clientX - rect.left) / rect.width) * W;
    const idx = Math.round(((relX - padL) / (W - padL - padR)) * (n - 1));
    setHover(Math.max(0, Math.min(n - 1, idx)));
  };
  return (
    <div>
      <div style={{ position: 'relative' }}>
        <svg viewBox={`0 0 ${W} ${H}`} style={{ width: '100%', display: 'block' }} onMouseMove={onMove} onMouseLeave={() => setHover(null)}>
          {[0, 1, 2, 3].map((g) => {
            const gv = min + ((max - min) * g) / 3;
            const gy = y(gv);
            return (
              <g key={g}>
                <line x1={padL} x2={W - padR} y1={gy} y2={gy} stroke="rgba(120,140,180,0.14)" strokeDasharray={g === 0 ? '' : '3 4'} />
                <text x={padL - 7} y={gy + 3.5} textAnchor="end" fontSize={9.5} fill={C.muted}>{fmtNum(gv)}</text>
              </g>
            );
          })}
          {p.labels.map((l, i) => i % xStep === 0 || i === n - 1 ? (
            <text key={i} x={x(i)} y={H - 8} textAnchor="middle" fontSize={9.5} fill={C.sub}>{l}</text>
          ) : null)}
          {p.series.map((s, si) => {
            const pts = s.values.map((v, i) => `${x(i)},${y(v)}`).join(' ');
            return (
              <g key={si}>
                {p.area && (
                  <polygon points={`${padL},${y(min)} ${pts} ${x(n - 1)},${y(min)}`} fill={colors[si]} opacity={0.1} />
                )}
                <polyline points={pts} fill="none" stroke={colors[si]} strokeWidth={2.2} strokeLinejoin="round" strokeLinecap="round" />
                {s.values.map((v, i) => (
                  <circle key={i} cx={x(i)} cy={y(v)} r={hover === i ? 4 : 2.2} fill={hover === i ? '#fff' : colors[si]} stroke={colors[si]} strokeWidth={hover === i ? 2.5 : 0} />
                ))}
                <text x={x(n - 1) - 4} y={y(s.values[n - 1]) - 7} textAnchor="end" fontSize={9.5} fontWeight={700} fill={colors[si]}>{s.name}</text>
              </g>
            );
          })}
          {hover !== null && <line x1={x(hover)} x2={x(hover)} y1={padT} y2={H - padB} stroke={C.cyan} strokeWidth={1} strokeDasharray="3 3" opacity={0.7} />}
        </svg>
        {hover !== null && (
          <div style={{ position: 'absolute', top: 4, left: `${(x(hover) / W) * 100}%`, transform: `translateX(${hover > n / 2 ? '-105%' : '5%'})`, background: 'rgba(10,15,26,0.95)', border: `1px solid ${C.line}`, borderRadius: 8, padding: '6px 10px', fontSize: 11, pointerEvents: 'none', zIndex: 2, boxShadow: '0 4px 14px rgba(0,0,0,0.5)' }}>
            <div style={{ color: C.sub, marginBottom: 3 }}>{p.labels[hover]}{p.yUnit ? ` (${p.yUnit})` : ''}</div>
            {p.series.map((s, si) => (
              <div key={si} style={{ display: 'flex', alignItems: 'center', gap: 6, color: C.text }}>
                <span style={{ width: 7, height: 7, borderRadius: 2, background: colors[si], flexShrink: 0 }} />
                <span style={{ color: C.sub }}>{s.name}</span>
                <b style={{ fontVariantNumeric: 'tabular-nums' }}>{fmtNum(s.values[hover])}</b>
              </div>
            ))}
          </div>
        )}
      </div>
      <div style={{ display: 'flex', flexWrap: 'wrap', gap: '4px 14px', marginTop: 6 }}>
        {p.series.map((s, si) => (
          <span key={si} style={{ display: 'inline-flex', alignItems: 'center', gap: 5, fontSize: 11, color: C.sub }}>
            <span style={{ width: 10, height: 3, borderRadius: 2, background: colors[si] }} />
            {s.name}
            <b style={{ color: C.text, fontVariantNumeric: 'tabular-nums' }}>{fmtNum(s.values[n - 1])}</b>
          </span>
        ))}
      </div>
    </div>
  );
}

function Progress({ p }: { p: { value?: number; max?: number; label?: string; tone?: string; steps?: { label: string; state: string }[] } }) {
  if (p.steps) {
    return (
      <div style={{ display: 'flex', alignItems: 'flex-start', gap: 0 }}>
        {p.steps.map((s, i) => {
          const color = s.state === 'done' ? C.success : s.state === 'active' ? C.accent : C.muted;
          return (
            <div key={i} style={{ flex: 1, display: 'flex', flexDirection: 'column', alignItems: 'center', gap: 5, position: 'relative' }}>
              {i > 0 && <div style={{ position: 'absolute', top: 9, right: '50%', width: '100%', height: 2, background: s.state === 'todo' ? 'rgba(120,140,180,0.2)' : C.success, zIndex: 0 }} />}
              <span className={s.state === 'active' ? 'gui-ttl-warn' : ''} style={{ width: 20, height: 20, borderRadius: '50%', background: s.state === 'todo' ? C.panel : color, border: `2px solid ${color}`, color: '#fff', fontSize: 10, display: 'inline-flex', alignItems: 'center', justifyContent: 'center', zIndex: 1, fontWeight: 700 }}>
                {s.state === 'done' ? '✓' : i + 1}
              </span>
              <span style={{ fontSize: 10.5, color: s.state === 'todo' ? C.muted : C.text, textAlign: 'center', fontWeight: s.state === 'active' ? 700 : 400 }}>{s.label}</span>
            </div>
          );
        })}
      </div>
    );
  }
  const max = p.max && p.max > 0 ? p.max : 100;
  const pct = Math.max(0, Math.min(100, ((p.value ?? 0) / max) * 100));
  const color = p.tone ? toneColor(p.tone) : C.accent;
  return (
    <div>
      {p.label && <div style={{ display: 'flex', justifyContent: 'space-between', fontSize: 11.5, color: C.sub, marginBottom: 5 }}><span>{p.label}</span><b style={{ color: C.text }}>{fmtNum(p.value ?? 0)} / {fmtNum(max)}</b></div>}
      <div style={{ height: 8, borderRadius: 4, background: '#1c2740', overflow: 'hidden' }}>
        <div style={{ width: `${pct}%`, height: '100%', borderRadius: 4, background: `linear-gradient(90deg, ${color}, ${C.cyan})`, transition: 'width 0.4s ease', boxShadow: `0 0 8px ${color}66` }} />
      </div>
    </div>
  );
}

function Slider({ p, ctx }: { p: { bind: string; label?: string; min: number; max: number; step?: number; value: number; unit?: string }; ctx: Ctx }) {
  const value = typeof ctx.values[p.bind] === 'number' ? (ctx.values[p.bind] as number) : p.value;
  const pct = ((value - p.min) / (p.max - p.min)) * 100;
  return (
    <div style={{ padding: '10px 12px', borderRadius: 10, background: C.panel, border: `1px solid ${C.line}` }}>
      <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'baseline', marginBottom: 8 }}>
        <span style={{ fontSize: 12.5, color: C.sub }}>{p.label ?? p.bind}</span>
        <span style={{ fontSize: 17, fontWeight: 800, color: C.cyan, fontVariantNumeric: 'tabular-nums' }}>{fmtNum(value)}<span style={{ fontSize: 11, color: C.muted, marginLeft: 3 }}>{p.unit ?? ''}</span></span>
      </div>
      <input
        type="range" className="gui-range" min={p.min} max={p.max} step={p.step ?? 1} value={value}
        style={{ ['--gui-fill' as string]: `${pct}%` }}
        onChange={(e) => ctx.setValue(p.bind, parseFloat(e.target.value))}
      />
      <div style={{ display: 'flex', justifyContent: 'space-between', fontSize: 10, color: C.muted, marginTop: 4 }}>
        <span>{fmtNum(p.min)}{p.unit ?? ''}</span><span>{fmtNum(p.max)}{p.unit ?? ''}</span>
      </div>
    </div>
  );
}

function Stepper({ p, ctx }: { p: { bind: string; label?: string; min: number; max: number; step?: number; value: number; unit?: string }; ctx: Ctx }) {
  const value = typeof ctx.values[p.bind] === 'number' ? (ctx.values[p.bind] as number) : p.value;
  const step = p.step ?? 1;
  const bump = (d: number) => {
    const next = Math.round(Math.max(p.min, Math.min(p.max, value + d * step)) * 1e6) / 1e6;
    ctx.setValue(p.bind, next);
  };
  const btn: React.CSSProperties = { width: 30, height: 30, borderRadius: 8, fontSize: 16, fontWeight: 700, padding: 0, display: 'inline-flex', alignItems: 'center', justifyContent: 'center' };
  return (
    <div style={{ display: 'flex', alignItems: 'center', gap: 12, padding: '9px 12px', borderRadius: 10, background: C.panel, border: `1px solid ${C.line}` }}>
      <span style={{ fontSize: 12.5, color: C.sub, flex: 1 }}>{p.label ?? p.bind}</span>
      <button className="gui-btn gui-btn-ghost" style={btn} disabled={value <= p.min} onClick={() => bump(-1)}>−</button>
      <span style={{ minWidth: 64, textAlign: 'center', fontSize: 16, fontWeight: 800, color: C.text, fontVariantNumeric: 'tabular-nums' }}>
        {fmtNum(value)}<span style={{ fontSize: 10.5, color: C.muted, marginLeft: 2 }}>{p.unit ?? ''}</span>
      </span>
      <button className="gui-btn gui-btn-ghost" style={btn} disabled={value >= p.max} onClick={() => bump(1)}>＋</button>
    </div>
  );
}

function Toggle({ p, ctx }: { p: { bind: string; label?: string; value: boolean; hint?: string }; ctx: Ctx }) {
  const on = typeof ctx.values[p.bind] === 'boolean' ? (ctx.values[p.bind] as boolean) : p.value;
  return (
    <div style={{ display: 'flex', alignItems: 'center', gap: 12, padding: '9px 12px', borderRadius: 10, background: C.panel, border: `1px solid ${C.line}` }}>
      <div style={{ flex: 1, minWidth: 0 }}>
        <div style={{ fontSize: 12.5, color: C.text }}>{p.label ?? p.bind}</div>
        {p.hint && <div style={{ fontSize: 11, color: C.muted, marginTop: 1 }}>{p.hint}</div>}
      </div>
      <button
        role="switch" aria-checked={on}
        onClick={() => ctx.setValue(p.bind, !on)}
        style={{ width: 42, height: 23, borderRadius: 999, border: 'none', cursor: 'pointer', background: on ? `linear-gradient(135deg, ${C.accent}, ${C.cyan})` : '#26314a', position: 'relative', transition: 'background 0.2s', flexShrink: 0, boxShadow: on ? `0 0 10px ${C.accent}55` : 'none' }}
      >
        <span style={{ position: 'absolute', top: 2.5, left: on ? 21.5 : 2.5, width: 18, height: 18, borderRadius: '50%', background: '#fff', transition: 'left 0.18s ease', boxShadow: '0 1px 4px rgba(0,0,0,0.4)' }} />
      </button>
    </div>
  );
}

function Select({ p, ctx }: { p: { bind: string; label?: string; options: { value: string; label: string }[]; value?: string }; ctx: Ctx }) {
  const value = typeof ctx.values[p.bind] === 'string' ? (ctx.values[p.bind] as string) : (p.value ?? p.options[0]?.value ?? '');
  return (
    <div style={{ padding: '9px 12px', borderRadius: 10, background: C.panel, border: `1px solid ${C.line}` }}>
      {p.label && <div style={{ fontSize: 12, color: C.sub, marginBottom: 6 }}>{p.label}</div>}
      <select className="gui-select" value={value} onChange={(e) => ctx.setValue(p.bind, e.target.value)}>
        {p.options.map((o) => <option key={o.value} value={o.value}>{o.label}</option>)}
      </select>
    </div>
  );
}

function Chips({ p, ctx }: { p: { bind: string; label?: string; options: { value: string; label: string }[]; value?: string[]; multi?: boolean }; ctx: Ctx }) {
  const raw = ctx.values[p.bind];
  const selected: string[] = Array.isArray(raw) ? (raw as string[]) : (p.value ?? []);
  const multi = p.multi !== false;
  const toggle = (v: string) => {
    if (multi) ctx.setValue(p.bind, selected.includes(v) ? selected.filter((x) => x !== v) : [...selected, v]);
    else ctx.setValue(p.bind, selected.includes(v) ? [] : [v]);
  };
  return (
    <div>
      {p.label && <div style={{ fontSize: 12, color: C.sub, marginBottom: 7 }}>{p.label}</div>}
      <div style={{ display: 'flex', flexWrap: 'wrap', gap: 7 }}>
        {p.options.map((o) => (
          <button key={o.value} className={`gui-chip${selected.includes(o.value) ? ' gui-selected' : ''}`} onClick={() => toggle(o.value)} style={{ padding: '5px 13px', fontSize: 12 }}>
            {selected.includes(o.value) ? '✓ ' : ''}{o.label}
          </button>
        ))}
      </div>
    </div>
  );
}

function TimeSlots({ p, ctx }: { p: TimeSlotsProps; ctx: Ctx }) {
  const days = p.days ?? [];
  const [day, setDay] = useState(days[0]?.date ?? '');
  const value = typeof ctx.values[p.bind] === 'string' ? (ctx.values[p.bind] as string) : (p.value ?? '');
  const slots = day ? p.slots.filter((s) => !s.day || s.day === day) : p.slots;
  return (
    <div>
      {p.label && <div style={{ fontSize: 12, color: C.sub, marginBottom: 7 }}>{p.label}</div>}
      {days.length > 0 && (
        <div className="gui-scroll" style={{ display: 'flex', gap: 6, overflowX: 'auto', marginBottom: 8, paddingBottom: 2 }}>
          {days.map((d) => (
            <button key={d.date} className={`gui-chip${day === d.date ? ' gui-selected' : ''}`} onClick={() => setDay(d.date)} style={{ padding: '4px 12px', fontSize: 11.5, flexShrink: 0 }}>
              {d.label}
            </button>
          ))}
        </div>
      )}
      <div className="gui-scroll" style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fill, minmax(78px, 1fr))', gap: 7, maxHeight: 180, overflowY: 'auto' }}>
        {slots.map((s) => (
          <button key={s.id} className={`gui-slot${value === s.id ? ' gui-selected' : ''}`} disabled={s.disabled} onClick={() => ctx.setValue(p.bind, s.id)} style={{ padding: '7px 4px', fontSize: 12 }}>
            {s.label}
          </button>
        ))}
      </div>
    </div>
  );
}

function ConfirmBar({ p, ctx }: { p: ConfirmBarProps; ctx: Ctx }) {
  const items = typeof p.summary === 'string' ? null : p.summary;
  return (
    <div style={{ borderRadius: 12, border: `1px solid rgba(245,165,36,0.4)`, background: 'linear-gradient(135deg, rgba(245,165,36,0.09), rgba(19,27,44,0.8))', padding: '12px 14px' }}>
      <div style={{ display: 'flex', alignItems: 'center', gap: 7, fontSize: 12, fontWeight: 700, color: C.warning, marginBottom: 8 }}>
        <span>🔐</span><span>{ctx.t('uiConfirmTitle')}</span>
      </div>
      {items ? (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 4, marginBottom: 11 }}>
          {items.map((it, i) => (
            <div key={i} style={{ display: 'flex', justifyContent: 'space-between', gap: 12, fontSize: 12.5 }}>
              <span style={{ color: C.sub }}>{it.label}</span>
              <span style={{ color: C.text, fontWeight: 700, textAlign: 'right' }}>{it.value}</span>
            </div>
          ))}
        </div>
      ) : (
        <div style={{ fontSize: 12.5, color: C.text, lineHeight: 1.6, marginBottom: 11, whiteSpace: 'pre-wrap' }}>{p.summary as string}</div>
      )}
      <div style={{ display: 'flex', gap: 8, justifyContent: 'flex-end' }}>
        {p.cancel && <ActionButton action={{ ...p.cancel, style: p.cancel.style ?? 'ghost' }} ctx={ctx} />}
        <ActionButton action={{ ...p.confirm, style: p.confirm.style ?? 'primary' }} ctx={{ ...ctx, fireAction: (a) => ctx.fireAction(a, true) }} />
      </div>
    </div>
  );
}

// ── Recursive node dispatch (registry-bounded) ────────────────────────
function RenderNode({ node, ctx }: { node: UiNode; ctx: Ctx }) {
  const p = (node.props ?? {}) as Record<string, never>;
  const kids = (node.children ?? []).map((c, i) => <RenderNode key={i} node={c} ctx={ctx} />);
  switch (node.component) {
    case 'stack': {
      const sp = p as unknown as { direction?: string; gap?: number; wrap?: boolean };
      const horizontal = sp.direction === 'horizontal';
      return (
        <div style={{ display: 'flex', flexDirection: horizontal ? 'row' : 'column', gap: sp.gap ?? 10, flexWrap: sp.wrap && horizontal ? 'wrap' : 'nowrap', alignItems: horizontal ? 'center' : 'stretch', minWidth: 0 }}>
          {kids}
        </div>
      );
    }
    case 'text': return <TextNode p={p as unknown as { text: string; variant?: string; tone?: string }} />;
    case 'divider': return <div style={{ height: 1, background: `linear-gradient(90deg, transparent, ${C.line}, transparent)`, margin: '2px 0' }} />;
    case 'notice': return <Notice p={p as unknown as { text: string; tone?: string }} />;
    case 'stat-grid': return <StatGrid p={p as unknown as { stats: { label: string; value: string | number; unit?: string; delta?: string; tone?: string }[] }} />;
    case 'kv-list': return <KvList p={p as unknown as { items: { label: string; value: string }[] }} />;
    case 'table': return <Table p={p as unknown as { columns: { key: string; label: string; align?: string }[]; rows: Record<string, unknown>[] }} />;
    case 'option-list': return <OptionList p={p as unknown as OptionListProps} ctx={ctx} />;
    case 'trend-chart': return <TrendChart p={p as unknown as TrendProps} />;
    case 'progress': return <Progress p={p as unknown as { value?: number; max?: number; label?: string; tone?: string; steps?: { label: string; state: string }[] }} />;
    case 'slider': return <Slider p={p as unknown as { bind: string; label?: string; min: number; max: number; step?: number; value: number; unit?: string }} ctx={ctx} />;
    case 'stepper': return <Stepper p={p as unknown as { bind: string; label?: string; min: number; max: number; step?: number; value: number; unit?: string }} ctx={ctx} />;
    case 'toggle': return <Toggle p={p as unknown as { bind: string; label?: string; value: boolean; hint?: string }} ctx={ctx} />;
    case 'select': return <Select p={p as unknown as { bind: string; label?: string; options: { value: string; label: string }[]; value?: string }} ctx={ctx} />;
    case 'chips': return <Chips p={p as unknown as { bind: string; label?: string; options: { value: string; label: string }[]; value?: string[]; multi?: boolean }} ctx={ctx} />;
    case 'time-slots': return <TimeSlots p={p as unknown as TimeSlotsProps} ctx={ctx} />;
    case 'actions': {
      const ap = p as unknown as ActionProps;
      return (
        <div style={{ display: 'flex', gap: 8, justifyContent: ap.align === 'left' ? 'flex-start' : ap.align === 'center' ? 'center' : 'flex-end', flexWrap: 'wrap' }}>
          {ap.buttons.map((b, i) => <ActionButton key={i} action={b} ctx={ctx} />)}
        </div>
      );
    }
    case 'confirm-bar': return <ConfirmBar p={p as unknown as ConfirmBarProps} ctx={ctx} />;
    default: return null;
  }
}

// ── The card shell ────────────────────────────────────────────────────

export interface GenUiCardProps {
  desc: UiDesc;
  /// Message timestamp — the TTL clock starts when the interface landed.
  createdAt: number;
  /// An agent turn is running: actions are locked, values still flow.
  busy: boolean;
  onEvent: (evt: UiEvent) => void;
  onReplay: (speech: string) => void;
}

export default function GenUiCard({ desc, createdAt, busy, onEvent, onReplay }: GenUiCardProps) {
  const t = useT();
  const [values, setValues] = useState<Record<string, unknown>>(() => initialValues(desc));
  const [pending, setPending] = useState<{ action: UiAction; forced?: boolean } | null>(null);
  const [sent, setSent] = useState<string | null>(null);
  const [now, setNow] = useState(() => Date.now());
  const cardRef = useRef<HTMLDivElement>(null);
  const timersRef = useRef<Record<string, number>>({});
  const pendingValsRef = useRef<Record<string, unknown>>({});
  const viewedRef = useRef(false);
  const onEventRef = useRef(onEvent);
  onEventRef.current = onEvent;

  // TTL countdown — 过期界面比没有界面更糟, so the clock is always visible.
  const ttl = desc.ttlSeconds;
  useEffect(() => {
    if (!ttl) return;
    const id = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(id);
  }, [ttl]);
  const remaining = ttl ? Math.max(0, Math.ceil((createdAt + ttl * 1000 - now) / 1000)) : null;
  const expired = remaining !== null && remaining <= 0;

  // value events: debounce 220ms, only update context — never trigger a turn.
  const setValue = useCallback((bind: string, value: unknown) => {
    setValues((prev) => ({ ...prev, [bind]: value }));
    pendingValsRef.current[bind] = value;
    window.clearTimeout(timersRef.current[bind]);
    timersRef.current[bind] = window.setTimeout(() => {
      delete pendingValsRef.current[bind];
      onEventRef.current({ kind: 'value', uiId: desc.id, title: desc.title, bind, value });
    }, 220);
  }, [desc.id, desc.title]);

  // Flush un-sent debounced values on unmount so the last drag is not lost.
  useEffect(() => {
    const timers = timersRef.current;
    const pendingVals = pendingValsRef.current;
    return () => {
      Object.values(timers).forEach((id) => window.clearTimeout(id));
      for (const [bind, value] of Object.entries(pendingVals)) {
        onEventRef.current({ kind: 'value', uiId: desc.id, title: desc.title, bind, value });
      }
    };
  }, [desc.id, desc.title]);

  // context: one low-frequency "viewed" signal after the card dwells in view.
  useEffect(() => {
    const el = cardRef.current;
    if (!el || viewedRef.current) return;
    let timer: number | null = null;
    const io = new IntersectionObserver((entries) => {
      for (const e of entries) {
        if (e.isIntersecting && e.intersectionRatio >= 0.5) {
          if (timer === null) {
            timer = window.setTimeout(() => {
              if (!viewedRef.current) {
                viewedRef.current = true;
                onEventRef.current({ kind: 'context', uiId: desc.id, title: desc.title, event: 'viewed' });
              }
            }, 900);
          }
        } else if (timer !== null) { window.clearTimeout(timer); timer = null; }
      }
    }, { threshold: [0, 0.5] });
    io.observe(el);
    return () => { io.disconnect(); if (timer !== null) window.clearTimeout(timer); };
  }, [desc.id, desc.title]);

  const sendAction = (action: UiAction) => {
    const requestId = newRequestId(desc.id, action.id);
    const content = buildActionContent(desc, action, values);
    setSent(action.label);
    setPending(null);
    onEventRef.current({ kind: 'action', uiId: desc.id, title: desc.title, actionId: action.id, requestId, payload: action.payload, content });
  };

  const fireAction = (action: UiAction, forced = false) => {
    if (busy) return;
    if (action.confirm || forced) setPending({ action, forced });
    else sendAction(action);
  };

  const ctx: Ctx = {
    values, setValue, fireAction, busy, expired, t,
    inspect: (data) => onEventRef.current({ kind: 'context', uiId: desc.id, title: desc.title, event: 'inspected', data }),
  };

  const refresh = () => fireAction({ id: '__refresh', label: t('uiRefresh'), payload: { uiId: desc.id, dataAsOf: desc.dataAsOf ?? null } });

  return (
    <div ref={cardRef} className="gui-card" style={{ margin: '10px 0', color: C.text }}>
      {/* Header: identity + freshness + broadcast replay */}
      <div style={{ display: 'flex', alignItems: 'center', gap: 8, padding: '10px 14px', borderBottom: `1px solid ${C.line}`, background: 'linear-gradient(135deg, rgba(79,140,255,0.12), rgba(34,211,238,0.04))' }}>
        <span style={{ width: 22, height: 22, borderRadius: 6, background: `linear-gradient(135deg, ${C.accent}, ${C.cyan})`, color: '#fff', fontSize: 12, display: 'inline-flex', alignItems: 'center', justifyContent: 'center', flexShrink: 0, boxShadow: `0 0 10px ${C.accent}55` }}>◈</span>
        <span style={{ fontSize: 14, fontWeight: 700, flex: 1, minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{desc.title || '交互界面'}</span>
        {desc.dataAsOf && (
          <span style={{ fontSize: 10.5, color: C.sub, background: 'rgba(19,27,44,0.8)', border: `1px solid ${C.line}`, borderRadius: 999, padding: '2px 9px', flexShrink: 0 }}>
            {t('uiDataAsOf')} {desc.dataAsOf}
          </span>
        )}
        {remaining !== null && (
          <span className={remaining <= 20 && !expired ? 'gui-ttl-warn' : ''} style={{ fontSize: 10.5, fontWeight: 700, color: expired ? C.danger : remaining <= 20 ? C.warning : C.cyan, background: expired ? 'rgba(251,94,94,0.12)' : 'rgba(34,211,238,0.08)', border: `1px solid ${expired ? 'rgba(251,94,94,0.4)' : 'rgba(34,211,238,0.3)'}`, borderRadius: 999, padding: '2px 9px', flexShrink: 0, fontVariantNumeric: 'tabular-nums' }}>
            {expired ? t('uiExpired') : `${remaining}s ${t('uiExpiresIn')}`}
          </span>
        )}
        {desc.speech && (
          <button className="gui-icon-btn" onClick={() => onReplay(desc.speech!)} title={t('uiReplay')} style={{ fontSize: 14, padding: '3px 6px', flexShrink: 0 }}>🔊</button>
        )}
      </div>

      {/* Expiry banner: stale data must never look fresh */}
      {expired && (
        <div style={{ display: 'flex', alignItems: 'center', gap: 10, padding: '8px 14px', background: 'rgba(251,94,94,0.1)', borderBottom: '1px solid rgba(251,94,94,0.25)', fontSize: 12, color: '#ffb4b4' }}>
          <span>⚠️ {t('uiExpired')}</span>
          <div style={{ flex: 1 }} />
          <button className="gui-btn gui-btn-ghost" onClick={refresh} disabled={busy} title={busy ? t('uiBusy') : undefined} style={{ padding: '4px 12px', fontSize: 11.5 }}>↻ {t('uiRefresh')}</button>
        </div>
      )}

      <div style={{ padding: 14, display: 'flex', flexDirection: 'column', gap: 10 }}>
        <RenderNode node={desc.root} ctx={ctx} />
      </div>

      {/* Submission feedback */}
      {sent && (
        <div style={{ padding: '7px 14px', borderTop: `1px solid ${C.line}`, fontSize: 11.5, color: C.success, display: 'flex', alignItems: 'center', gap: 6, background: 'rgba(52,211,153,0.06)' }}>
          <span>✓</span><span>{t('uiSubmitted')}：{sent}</span>
          {busy && <span style={{ color: C.sub }}>· {t('uiWaiting')}</span>}
        </div>
      )}

      {/* Second confirmation for costly actions — custom scrim, never window.confirm */}
      {pending && (
        <div className="gui-confirm-scrim" onClick={() => setPending(null)}>
          <div onClick={(e) => e.stopPropagation()} style={{ width: 'min(340px, 88%)', borderRadius: 12, border: `1px solid rgba(245,165,36,0.45)`, background: '#101828', boxShadow: '0 12px 40px rgba(0,0,0,0.6)', padding: '16px 18px' }}>
            <div style={{ display: 'flex', alignItems: 'center', gap: 8, fontSize: 14, fontWeight: 700, color: C.warning, marginBottom: 10 }}>
              <span>🔐</span><span>{t('uiConfirmTitle')}</span>
            </div>
            <div style={{ fontSize: 12.5, color: C.text, lineHeight: 1.65, marginBottom: expired ? 8 : 14, whiteSpace: 'pre-wrap' }}>
              {pending.action.confirm || `${pending.action.label}？`}
            </div>
            {expired && <div style={{ fontSize: 11.5, color: '#ffb4b4', marginBottom: 12 }}>⚠️ {t('uiExpiredWarn')}</div>}
            <div style={{ display: 'flex', gap: 8, justifyContent: 'flex-end' }}>
              <button className="gui-btn gui-btn-ghost" onClick={() => setPending(null)} style={{ padding: '7px 16px', fontSize: 12.5 }}>{t('uiConfirmCancel')}</button>
              <button
                className={`gui-btn ${pending.action.style === 'danger' ? 'gui-btn-danger' : 'gui-btn-primary'}`}
                onClick={() => sendAction(pending.action)}
                style={{ padding: '7px 16px', fontSize: 12.5 }}
              >
                {expired ? t('uiStillSubmit') : t('uiConfirmOk')}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}

// ── Streaming skeleton (先出骨架，再逐块填数据) ───────────────────────
export function GenUiSkeleton() {
  const t = useT();
  return (
    <div className="gui-card" style={{ margin: '10px 0', padding: 14 }}>
      <div style={{ display: 'flex', alignItems: 'center', gap: 8, marginBottom: 12 }}>
        <div className="gui-shimmer" style={{ width: 22, height: 22, borderRadius: 6 }} />
        <div className="gui-shimmer" style={{ width: '42%', height: 14 }} />
        <div style={{ flex: 1 }} />
        <span style={{ fontSize: 11, color: C.muted }}>{t('uiBuilding')}</span>
      </div>
      <div className="gui-shimmer" style={{ height: 52, marginBottom: 8 }} />
      <div className="gui-shimmer" style={{ height: 52, marginBottom: 8, opacity: 0.75 }} />
      <div className="gui-shimmer" style={{ height: 30, width: '60%', opacity: 0.5 }} />
    </div>
  );
}

// ── Degradation card (能力声明式降级，原因可观测) ─────────────────────
export function GenUiDegraded({ reason, raw, title, speech }: { reason: string; raw: string; title?: string; speech?: string }) {
  const t = useT();
  return (
    <div style={{ margin: '10px 0', borderRadius: 12, border: '1px solid rgba(245,165,36,0.35)', background: 'rgba(245,165,36,0.06)', padding: '12px 14px', color: C.text }}>
      <div style={{ display: 'flex', alignItems: 'center', gap: 7, fontSize: 12.5, fontWeight: 700, color: C.warning, marginBottom: 6 }}>
        <span>⚠️</span><span>{t('uiDegraded')}</span>
        <span style={{ fontWeight: 400, color: C.sub, fontSize: 11.5 }}>· {reason}</span>
      </div>
      {title && <div style={{ fontSize: 13.5, fontWeight: 600, marginBottom: 4 }}>{title}</div>}
      {speech && <div style={{ fontSize: 12.5, color: C.sub, lineHeight: 1.6 }}>{speech}</div>}
      <details style={{ marginTop: 8 }}>
        <summary style={{ fontSize: 11, color: C.muted, cursor: 'pointer' }}>{t('uiRawDesc')}</summary>
        <pre className="gui-scroll" style={{ margin: '6px 0 0', padding: 10, borderRadius: 8, background: '#0e1420', border: `1px solid ${C.line}`, fontSize: 11, color: '#8fa3c8', overflow: 'auto', maxHeight: 220, whiteSpace: 'pre-wrap', wordBreak: 'break-word' }}>{raw}</pre>
      </details>
    </div>
  );
}