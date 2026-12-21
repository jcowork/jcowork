// Background task panel (daemon-delegated work: research, coding, ...).
//
// Shows queued/running tasks with live progress and a cancel button; finished
// tasks expand to their full result. Collapsed by default, auto-opens when
// work is delegated. The finished-task chat notice is persisted separately by
// Chat as an assistant message (kind: 'task_result').

import { useEffect, useState } from 'react';
import {
  isTaskActive,
  taskKindLabel,
  taskStatusIcon,
  taskStatusLabel,
  type BackgroundTask,
} from '../utils/tasks';

interface Props {
  tasks: BackgroundTask[];
  onCancel: (taskId: string) => void;
}

export default function BackgroundTasks({ tasks, onCancel }: Props) {
  const [open, setOpen] = useState(false);
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const activeCount = tasks.filter(isTaskActive).length;

  // Pop open as soon as work is delegated; the user can collapse it again.
  useEffect(() => {
    if (activeCount > 0) setOpen(true);
  }, [activeCount]);

  if (tasks.length === 0) return null;

  const toggle = (id: string) =>
    setExpanded((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });

  return (
    <div
      style={{
        borderTop: '1px solid rgba(120,140,180,0.16)',
        background: 'rgba(14,20,32,0.55)',
        padding: '6px 16px',
      }}
    >
      <button
        onClick={() => setOpen(!open)}
        style={{
          padding: '3px 8px',
          borderRadius: 6,
          border: '1px solid rgba(120,140,180,0.28)',
          background: 'transparent',
          color: activeCount > 0 ? '#f5c56a' : '#9cb0d4',
          cursor: 'pointer',
          fontSize: 12,
        }}
      >
        {open ? '▾' : '▸'} 后台任务
        {activeCount > 0 ? ` · ${activeCount} 个进行中` : ` · ${tasks.length}`}
      </button>
      {open && (
        <div
          style={{
            display: 'flex',
            flexDirection: 'column',
            gap: 6,
            marginTop: 6,
            maxHeight: 190,
            overflowY: 'auto',
          }}
        >
          {tasks.map((t) => {
            const active = isTaskActive(t);
            const detail =
              t.status === 'succeeded'
                ? (t.result || t.result_summary || '')
                : t.status === 'failed'
                  ? (t.error || '')
                  : '';
            const isExp = expanded.has(t.id);
            return (
              <div
                key={t.id}
                style={{
                  display: 'flex',
                  flexDirection: 'column',
                  gap: 4,
                  padding: '6px 10px',
                  borderRadius: 8,
                  background: 'rgba(19,27,44,0.8)',
                  border: '1px solid rgba(120,140,180,0.2)',
                  fontSize: 12,
                  color: '#c6d2e8',
                }}
              >
                <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                  <span>{taskStatusIcon(t.status)}</span>
                  <span
                    style={{
                      padding: '1px 6px',
                      borderRadius: 6,
                      background: 'rgba(79,140,255,0.14)',
                      color: '#9cc0ff',
                      fontSize: 11,
                      flexShrink: 0,
                    }}
                  >
                    {taskKindLabel(t.kind)}
                  </span>
                  <span
                    style={{
                      flex: 1,
                      overflow: 'hidden',
                      textOverflow: 'ellipsis',
                      whiteSpace: 'nowrap',
                    }}
                    title={t.objective}
                  >
                    {t.objective}
                  </span>
                  <span
                    style={{
                      color: active
                        ? '#f5c56a'
                        : t.status === 'succeeded'
                          ? '#7fd58f'
                          : '#f08a8a',
                      flexShrink: 0,
                    }}
                  >
                    {taskStatusLabel(t.status)}
                  </span>
                  {active && (
                    <button
                      onClick={() => onCancel(t.id)}
                      title="取消后台任务"
                      style={{
                        padding: '1px 8px',
                        borderRadius: 6,
                        border: '1px solid rgba(240,138,138,0.5)',
                        background: 'transparent',
                        color: '#f08a8a',
                        cursor: 'pointer',
                        fontSize: 11,
                        flexShrink: 0,
                      }}
                    >
                      取消
                    </button>
                  )}
                  {!active && detail && (
                    <button
                      onClick={() => toggle(t.id)}
                      style={{
                        padding: '1px 8px',
                        borderRadius: 6,
                        border: '1px solid rgba(120,140,180,0.3)',
                        background: 'transparent',
                        color: '#9cb0d4',
                        cursor: 'pointer',
                        fontSize: 11,
                        flexShrink: 0,
                      }}
                    >
                      {isExp ? '收起' : '结果'}
                    </button>
                  )}
                </div>
                {active && t.progress && (
                  <div
                    style={{
                      color: '#7d8db0',
                      fontSize: 11,
                      overflow: 'hidden',
                      textOverflow: 'ellipsis',
                      whiteSpace: 'nowrap',
                    }}
                    title={t.progress}
                  >
                    {t.progress}
                  </div>
                )}
                {!active && isExp && detail && (
                  <pre
                    style={{
                      margin: 0,
                      padding: '8px 10px',
                      borderRadius: 6,
                      background: 'rgba(10,15,26,0.85)',
                      border: '1px solid rgba(120,140,180,0.25)',
                      color: '#c6d2e8',
                      whiteSpace: 'pre-wrap',
                      wordBreak: 'break-word',
                      maxHeight: 220,
                      overflowY: 'auto',
                      fontSize: 12,
                      lineHeight: 1.5,
                    }}
                  >
                    {detail}
                  </pre>
                )}
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}
