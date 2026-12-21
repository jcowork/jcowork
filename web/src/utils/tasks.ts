// Background task protocol shared by the text chat WS and the voice call WS.
//
// The daemon broadcasts `task_update` (state/progress changes) and
// `task_result` (terminal state, with `announcement` / `notice` text) for the
// conversation. Clients keep a task list for the task panel, persist one
// `task_result` assistant message per finished task, and cancel active tasks
// with `{ type: 'task_cancel', task_id }`.

export type TaskStatus =
  | 'queued'
  | 'running'
  | 'succeeded'
  | 'failed'
  | 'cancelled'
  | 'interrupted';

export interface BackgroundTask {
  id: string;
  conv_id: string;
  user_id: string;
  kind: string;
  objective: string;
  context?: string;
  status: TaskStatus;
  created_at: string;
  started_at?: string | null;
  finished_at?: string | null;
  result?: string | null;
  result_summary?: string | null;
  error?: string | null;
  announced?: boolean;
  tool_calls?: number;
  progress?: string | null;
  /** Spoken notification text (present on `task_result` events). */
  announcement?: string;
  /** LLM-facing result notice (present on `task_result` events). */
  notice?: string;
}

export function isTaskActive(t: Pick<BackgroundTask, 'status'>): boolean {
  return t.status === 'queued' || t.status === 'running';
}

export function taskStatusLabel(status: TaskStatus): string {
  switch (status) {
    case 'queued':
      return '排队中';
    case 'running':
      return '执行中';
    case 'succeeded':
      return '已完成';
    case 'failed':
      return '失败';
    case 'cancelled':
      return '已取消';
    case 'interrupted':
      return '已中断';
    default:
      return status;
  }
}

export function taskStatusIcon(status: TaskStatus): string {
  switch (status) {
    case 'queued':
      return '⏳';
    case 'running':
      return '⚙️';
    case 'succeeded':
      return '✅';
    case 'failed':
      return '❌';
    case 'cancelled':
      return '⛔';
    case 'interrupted':
      return '⚠️';
    default:
      return '•';
  }
}

export function taskKindLabel(kind: string): string {
  switch (kind) {
    case 'research':
      return '调研';
    case 'coding':
      return '编码';
    case 'cua':
      return '电脑操作';
    case 'analysis':
      return '分析';
    default:
      return '通用';
  }
}

function truncate(raw: string, max: number): string {
  const collapsed = raw.split(/\s+/).filter(Boolean).join(' ');
  if (collapsed.length <= max) return collapsed;
  return collapsed.slice(0, max) + '…';
}

/**
 * Spoken notification for a finished task — mirrors the daemon's
 * `announcement_text` when the server-side copy is absent (e.g. a task
 * rehydrated from `task_list`).
 */
export function taskAnnouncement(t: BackgroundTask): string {
  if (t.announcement && t.announcement.trim()) return t.announcement.trim();
  const objective = truncate(t.objective.trim(), 24);
  switch (t.status) {
    case 'succeeded': {
      const detail = truncate((t.result_summary || t.result || '').trim(), 120);
      return detail
        ? `后台任务「${objective}」已完成：${detail}`
        : `后台任务「${objective}」已完成，可以查看结果了。`;
    }
    case 'failed': {
      const err = truncate((t.error || '').trim(), 80);
      return err
        ? `后台任务「${objective}」执行失败：${err}`
        : `后台任务「${objective}」执行失败。`;
    }
    case 'cancelled':
      return `后台任务「${objective}」已取消。`;
    case 'interrupted':
      return `后台任务「${objective}」已中断。`;
    default:
      return `后台任务「${objective}」有新进展。`;
  }
}

/**
 * Chat message body persisted for a finished background task: the spoken
 * announcement as the headline plus the full result/error so follow-up turns
 * (and reloaded history) keep the substance, not just the one-liner.
 */
export function formatTaskResultMessage(t: BackgroundTask): string {
  const head = taskAnnouncement(t);
  let body = '';
  if (t.status === 'succeeded') {
    body = (t.result || t.result_summary || '').trim();
  } else if (t.status === 'failed') {
    body = (t.error || '').trim();
  }
  if (body.length > 4000) body = body.slice(0, 4000) + '…';
  const lines = [`**${taskStatusIcon(t.status)} ${head}**`];
  if (body && !head.includes(body)) {
    lines.push('', body);
  }
  lines.push('', `_任务 ${t.id} · ${taskKindLabel(t.kind)} · ${taskStatusLabel(t.status)}_`);
  return lines.join('\n');
}
