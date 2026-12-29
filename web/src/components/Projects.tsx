import { useEffect, useRef, useState } from 'react';
import { ProjectDirectory, type Contact } from './ProjectDirectory';
import KnowledgeBases from './KnowledgeBases';
import { buildDocUrl, openStandaloneDoc } from '../utils/docUrl';
import './Projects.css';

const states = { todo: '待开始', doing: '进行中', blocked: '受阻', review: '待验收', closed: '已关闭' };
type Status = keyof typeof states;
const columns = Object.keys(states) as Status[];
const tabs = ['看板', '清单', '时间线', '成员与群', '知识库', '动态'] as const;
type Tab = (typeof tabs)[number];
type Task = {
  id: string;
  title: string;
  description: string;
  owner: string;
  stage: string;
  priority: string;
  start: string;
  due: string;
  estimate: number;
  progress: number;
  status: Status;
  depends: string[];
  milestone: boolean;
  remote: string;
  url: string;
};
type Log = { at: number; actor: string; task: string; text: string };
type Details = { name: string; goal: string; start: string; due: string };
type Project = Details & {
  notification?: 'sent' | 'pending';
  id: string;
  rev: number;
  archived: boolean;
  members: Contact[];
  groups: Contact[];
  bases: string[];
  tasks: Task[];
  history: Log[];
};
type Summary = Pick<Project, 'name' | 'id' | 'rev' | 'archived' | 'due'> & { total: number; closed: number };
type Modal =
  | '新建项目'
  | '项目设置'
  | '任务详情'
  | '新增任务'
  | '添加成员'
  | '绑定工作群'
  | '关联知识库'
  | '发送项目周报'
  | '提醒负责人'
  | '委派到飞书'
  | '记录跟进'
  | '编辑角色';
const blank: Task = {
  id: '',
  title: '',
  description: '',
  owner: '',
  stage: '',
  priority: 'P2',
  start: '',
  due: '',
  progress: 0,
  estimate: 0,
  status: 'todo',
  depends: [],
  milestone: false,
  remote: '',
  url: '',
};
const empty: Details = { name: '', goal: '', start: '', due: '' };
const today = () => new Date().toLocaleDateString('sv-SE');
const late = (t: Task) => !!t.due && t.due < today() && t.status !== 'closed';
const date = (s: string) => new Date(s + 'T00:00:00Z').getTime() / 86400000;
const format = (n: number) => new Date(n * 86400000).toISOString().slice(5, 10);
function progress(tasks: Task[]) {
  const total = tasks.reduce((a, t) => a + (t.estimate || 1), 0);
  return total ? Math.round(tasks.reduce((a, t) => a + t.progress * (t.estimate || 1), 0) / total) : 0;
}
function move(t: Task, status: Status): Task {
  return {
    ...t,
    status,
    progress: status === 'closed' ? 100 : status === 'todo' || t.status === 'closed' ? 0 : t.progress,
  };
}
function Activity({ events }: { events: Log[] }) {
  return (
    <div className="pj-log">
      {!events.length && <small>暂无跟进记录</small>}
      {events
        .slice()
        .reverse()
        .map((h, i) => (
          <div key={i}>
            <small>
              {new Date(h.at).toLocaleString()} · {h.actor}
            </small>
            <div>{h.text}</div>
          </div>
        ))}
    </div>
  );
}
function Timeline({ tasks, edit }: { tasks: Task[]; edit: (t: Task) => void }) {
  const dates = tasks
    .flatMap((t) => [t.start, t.due])
    .filter(Boolean)
    .map(date);
  const min = Math.min(...dates, date(today()));
  const max = Math.max(...dates, min + 6, date(today()));
  const span = max - min + 1;
  const pos = (n: number) => (100 * (n - min)) / span + '%';
  return (
    <div className="pj-scroll">
      <div className="pj-timeline">
        <div className="pj-time-row">
          <b>任务 / 里程碑</b>
          <div className="pj-line">
            {Array.from({ length: 7 }, (_, i) => (
              <small key={i}>{format(min + Math.floor(((max - min) * i) / 6))}</small>
            ))}
          </div>
        </div>
        {tasks.map((t) => (
          <button key={t.id} className="pj-time-row" title={t.start + ' — ' + t.due} onClick={() => edit(t)}>
            <span>{t.title}</span>
            <div className="pj-track">
              <i style={{ left: pos(date(today())) }} />
              {t.start || t.due ? (
                <div
                  className={'pj-bar ' + t.status + (t.milestone ? ' diamond' : '')}
                  style={{
                    left: pos(date(t.milestone ? t.due || t.start : t.start || t.due)),
                    width: t.milestone
                      ? 12
                      : (100 * (date(t.due || t.start) - date(t.start || t.due) + 1)) / span + '%',
                  }}
                />
              ) : (
                <small>未排期</small>
              )}
            </div>
          </button>
        ))}
      </div>
    </div>
  );
}

export default function Projects({
  token,
  userId,
  username,
}: {
  token: string;
  userId: string;
  username: string;
}) {
  const [list, setList] = useState<Summary[]>([]);
  const [p, setProject] = useState<Project | null>(null);
  const [tab, setTab] = useState<Tab>('看板');
  const [modal, setModal] = useState<Modal | null>(null);
  const [details, setDetails] = useState(empty);
  const [task, setTask] = useState(blank);
  const [reportGroup, setReportGroup] = useState('');
  const [person, setPerson] = useState<Contact | null>(null);
  const [search, setSearch] = useState('');
  const [filter, setFilter] = useState('');
  const [owner, setOwner] = useState('');
  const [stage, setStage] = useState('');
  const [priority, setPriority] = useState('');
  const [note, setNote] = useState('');
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [bases, setBases] = useState<string[]>([]);
  const [docs, setDocs] = useState<string[]>([]);
  const [folder, setFolder] = useState('');
  const [page, setPage] = useState(1);
  const [cardLimit, setCardLimit] = useState(60);
  const seq = useRef(0);
  const storageKey = 'jcowork_project_' + userId;
  const headers = { Authorization: 'Bearer ' + token };
  async function api(path: string, body?: unknown) {
    const res = await fetch(
      '/api/' + path,
      body
        ? {
            method: 'POST',
            headers: { ...headers, 'Content-Type': 'application/json' },
            body: JSON.stringify(body),
          }
        : { headers },
    );
    const data = await res.json().catch(() => null);
    if (!res.ok || data === null) throw new Error(data?.error || '请求失败 ' + res.status);
    return data;
  }
  function clearFilters() {
    setSearch('');
    setFilter('');
    setOwner('');
    setStage('');
    setPriority('');
    setPage(1);
  }
  function open(m: Modal | null) {
    setError('');
    setNotice('');
    setNote('');
    setModal(m);
  }
  function select(next: Project | null) {
    setProject(next);
    setFolder('');
    setDocs([]);
    clearFilters();
    setTab('看板');
    open(null);
    if (next) localStorage.setItem(storageKey, next.id);
  }
  async function load(id?: string) {
    const n = ++seq.current;
    setBusy(true);
    setError('');
    try {
      const rows: Summary[] = await api('projects');
      const target =
        rows.find((x) => x.id === (id || localStorage.getItem(storageKey))) ??
        rows.find((x) => !x.archived) ??
        rows[0];
      const next = target ? await api('projects/' + target.id) : null;
      if (n === seq.current) {
        setList(rows);
        select(next);
      }
    } catch (e) {
      if (n === seq.current) setError(String(e));
    } finally {
      if (n === seq.current) setBusy(false);
    }
  }
  useEffect(() => {
    const timer = setTimeout(() => void load(), 0);
    return () => {
      clearTimeout(timer);
    };
    // Reload only when the account changes.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [token, userId]);
  async function change(action: string, data: unknown = {}) {
    if (busy) return;
    setBusy(true);
    setError('');
    try {
      const next: Project = await api('projects', {
        action,
        id: action === 'create' ? '' : p?.id,
        rev: action === 'create' ? 0 : p?.rev,
        data,
      });
      if (action === 'create') select(next);
      else setProject(next);
      if (action === 'task') setPage(1);
      const summary: Summary = {
        id: next.id,
        name: next.name,
        rev: next.rev,
        due: next.due,
        archived: next.archived,
        total: next.tasks.length,
        closed: next.tasks.filter((t) => t.status === 'closed').length,
      };
      setList((old) => [summary, ...old.filter((x) => x.id !== next.id)]);
      open(null);
      if (action === 'unlinkBase') {
        setFolder('');
        setDocs([]);
      }
      setNotice(
        action === 'group' || action === 'syncGroup' ? next.history.at(-1)?.text || '已保存'
          : next.notification === 'sent' ? '任务已保存，已向负责人发送飞书私信'
          : next.notification === 'pending' ? '任务已保存，飞书私信待重试，请检查飞书配置和消息权限'
          : ['report', 'remind'].includes(action)
          ? '飞书消息已发送'
          : action === 'delegate'
            ? '已在飞书创建并委派任务'
            : '已保存',
      );
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }
  const tasks = p?.tasks || [];
  const members = p?.members || [];
  const groups = p?.groups || [];
  const names = new Map(members.map((m) => [m.id, m.name]));
  const byId = new Map(tasks.map((t) => [t.id, t]));
  const stages = [...new Set(tasks.map((t) => t.stage).filter(Boolean))];
  const closed = tasks.filter((t) => t.status === 'closed').length;
  const issues = tasks.filter((t) => late(t) || t.status === 'blocked');
  const visible = tasks
    .filter(
      (t) =>
        (!owner || (owner === 'none' ? !t.owner : t.owner === owner)) &&
        (!stage || t.stage === stage) &&
        (!priority || t.priority === priority) &&
        (!filter ||
          (filter === 'late' && late(t)) ||
          (filter === 'mile' && t.milestone) ||
          (filter === 'risk' && (late(t) || t.status === 'blocked')) ||
          filter === t.status) &&
        [t.title, t.description, t.stage, names.get(t.owner)]
          .join(' ')
          .toLowerCase()
          .includes(search.trim().toLowerCase()),
    )
    .sort((a, b) => a.priority.localeCompare(b.priority) || (a.due || '9999').localeCompare(b.due || '9999'));
  const archived = p?.archived;
  const dirtyTask = !!note || JSON.stringify(task) !== JSON.stringify(byId.get(task.id));
  const active = !!p && !archived;
  const draft = modal === '新增任务' || modal === '任务详情';
  function edit(t: Task) {
    setTask(t);
    open(t.id ? '任务详情' : '新增任务');
  }
  function create() {
    setDetails(empty);
    open('新建项目');
  }
  function assign(t: Task) {
    setTask(t);
    open('委派到飞书');
  }
  function message(t?: Task) {
    if (!p) return;
    if (t) setTask(t);
    if (!t) setReportGroup(groups.length === 1 ? groups[0].id : '');
    open(t ? '提醒负责人' : '发送项目周报');
    setNote(
      t
        ? '【' +
            p.name +
            '】请跟进「' +
            t.title +
            '」，目前进度 ' +
            t.progress +
            '%。' +
            (t.due ? '截止日期 ' + t.due + '。' : '') +
            '请反馈最新进度及需要协调的问题。'
        : [
            '【' + p.name + '】项目周报 · ' + today(),
            '总进度 ' + progress(tasks) + '%，已关闭 ' + closed + '/' + tasks.length + ' 项。',
            '本周动态',
            ...p.history
              .filter((x) => x.at > Date.now() - 7 * 86400000 && x.task)
              .slice(-10)
              .map((x) => '· ' + x.text.split('\n')[0]),
            '延期与受阻 ' + issues.length + ' 项',
            ...issues
              .slice(0, 15)
              .map(
                (t) =>
                  '· ' + t.title + ' / ' + (names.get(t.owner) || '待分配') + ' / ' + (t.due || '未排期'),
              ),
            '后续里程碑',
            ...tasks
              .filter((t) => t.milestone && t.status !== 'closed')
              .sort((a, b) => a.due.localeCompare(b.due))
              .slice(0, 8)
              .map((t) => '· ' + t.title + ' ' + t.due),
          ].join('\n'),
    );
  }
  async function getBases() {
    try {
      const data = await api('knowledge');
      setBases(data.items.map((x: { name: string }) => x.name));
    } catch (e) {
      setError(String(e));
    }
  }
  async function browse(name: string) {
    setBusy(true);
    setError('');
    setDocs([]);
    setFolder(name);
    try {
      const data = await api('workspace/files-recursive?path=' + encodeURIComponent('知识库/' + name));
      setDocs(data.filter((x: string) => !/(^|\/)media\/[^/]+\.(jpg|gif|webp|bmp|png)$/i.test(x)));
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }
  function exportCsv() {
    const rows = [
      ['任务', '阶段', '负责人', '优先级', '状态', '进度', '开始', '截止', '预计工时', '前置任务', '说明'],
      ...visible.map((t) => [
        t.title,
        t.stage,
        names.get(t.owner) || '',
        t.priority,
        states[t.status],
        t.progress + '%',
        t.start,
        t.due,
        String(t.estimate),
        t.depends.map((id) => byId.get(id)?.title).join('、'),
        t.description,
      ]),
    ];
    const csv = rows
      .map((row) =>
        row.map((v) => '"' + (/^[\s]*[=+@-]/.test(v) ? "'" : '') + v.replaceAll('"', '""') + '"').join(','),
      )
      .join('\r\n');
    const a = document.createElement('a');
    a.download = p?.name + '-任务.csv';
    a.href = URL.createObjectURL(new Blob(['\ufeff', csv], { type: 'text/csv;charset=utf-8' }));
    a.click();
    setTimeout(() => URL.revokeObjectURL(a.href), 1000);
  }
  function shift(t: Task, status: Status) {
    if (archived || busy || status === t.status) return;
    if (
      t.remote &&
      (status === 'closed' || t.status === 'closed') &&
      !confirm('此操作也会更新飞书任务的完成状态，继续吗？')
    )
      return;
    void change('task', move(t, status));
  }
  function dismiss() {
    if (busy) return;
    if (
      draft &&
      (task.id ? dirtyTask : !!task.title || !!task.description || !!note) &&
      !confirm('放弃尚未保存的任务更改？')
    )
      return;
    open(null);
  }
  function patch(values: Partial<Task>) {
    setTask((prev) => ({ ...prev, ...values }));
  }
  const userName = (t: Task) => names.get(t.owner) || '待分配';
  const percent = progress(tasks);
  const controls = (
    <div className="pj-row">
      <button disabled={busy} onClick={() => void load(p?.id)}>
        刷新
      </button>
      <button onClick={create} disabled={busy}>
        ＋ 新建项目
      </button>
    </div>
  );
  const problem = error && (
    <div role="alert">
      {error}
      {error.includes('刷新') && <button onClick={() => void load(p?.id)}>重新加载</button>}
    </div>
  );
  return (
    <div className="pj">
      <div className="pj-line pj-head">
        <div className="pj-row">
          <h2>项目</h2>
          {list.length > 0 && (
            <select
              aria-label="切换项目"
              value={p?.id || ''}
              disabled={busy}
              onChange={(e) => void load(e.target.value)}
            >
              {list.map((s) => (
                <option value={s.id} key={s.id}>
                  {s.archived ? '[归档] ' : ''}
                  {s.name} · {s.closed}/{s.total}
                </option>
              ))}
            </select>
          )}
        </div>
        {controls}
      </div>
      {!modal && problem}
      {!p ? (
        <div className="pj-blank">
          {busy ? (
            '加载中…'
          ) : (
            <>
              <h2>创建你的第一个项目</h2>
              <p>规划里程碑和任务，关联知识库，再从飞书添加协作成员。</p>
              <button className="primary" onClick={create}>
                新建项目
              </button>
            </>
          )}
        </div>
      ) : (
        <>
          <section className="pj-overview">
            <div className="pj-line">
              <div>
                <h2>
                  {p.name} {archived && <small>已归档</small>}
                </h2>
                {p.goal && <p>{p.goal}</p>}
                <small>
                  {p.start || '未设开始日'} — {p.due || '未设截止日'} · {members.length} 位成员 ·{' '}
                  {groups.length ? groups.map(g => g.name).join('、') : '未绑定工作群'}
                </small>
              </div>
              <div className="pj-row">
                {archived ? (
                  <button onClick={() => void change('restore')}>恢复项目</button>
                ) : (
                  <>
                    <button
                      onClick={() => {
                        setDetails({ name: p.name, start: p.start, due: p.due, goal: p.goal });
                        open('项目设置');
                      }}
                    >
                      项目设置
                    </button>
                    {groups.length > 0 && <button onClick={() => message()}>发送周报</button>}
                    <button
                      className="primary"
                      onClick={() => edit({ ...blank, stage, owner: owner === 'none' ? '' : owner })}
                    >
                      ＋ 新增任务
                    </button>
                  </>
                )}
              </div>
            </div>
            <div className="pj-metrics">
              <button
                onClick={() => {
                  setTab('看板');
                  clearFilters();
                }}
                title="按预计工时加权，未估时按 1 小时计算"
              >
                <small>总进度</small>
                <strong>{percent}%</strong>
                <progress max={100} value={percent} />
              </button>
              {(
                [
                  ['已关闭', closed + '/' + tasks.length, 'closed'],
                  ['待验收', tasks.filter((t) => t.status === 'review').length, 'review'],
                  ['延期或受阻', issues.length, 'risk'],
                  ['里程碑', tasks.filter((t) => t.milestone).length, 'mile'],
                ] as const
              ).map(([label, n, value]) => (
                <button
                  key={label}
                  onClick={() => {
                    clearFilters();
                    setTab('清单');
                    setFilter(value);
                  }}
                >
                  <small>{label}</small>
                  <strong className={value === 'risk' && n ? 'danger' : ''}>{n}</strong>
                </button>
              ))}
            </div>
          </section>
          <div className="pj-line">
            <nav>
              {tabs.map((x) => (
                <button
                  key={x}
                  aria-pressed={tab === x}
                  onClick={() => {
                    setTab(x);
                    setPage(1);
                    setNotice('');
                  }}
                >
                  {x}
                </button>
              ))}
            </nav>
            <small role="status">{busy ? '处理中…' : notice}</small>
          </div>
          {['看板', '清单', '时间线'].includes(tab) && (
            <>
              <div className="pj-row pj-tools" onChangeCapture={() => setPage(1)}>
                <input
                  placeholder="搜索任务或成员"
                  value={search}
                  onChange={(e) => setSearch(e.target.value)}
                />
                <select aria-label="负责人筛选" value={owner} onChange={(e) => setOwner(e.target.value)}>
                  <option value="">全部负责人</option>
                  <option value="none">待分配</option>
                  {members.map((m) => (
                    <option key={m.id} value={m.id}>
                      {m.name}
                    </option>
                  ))}
                </select>
                <select aria-label="阶段筛选" value={stage} onChange={(e) => setStage(e.target.value)}>
                  <option value="">全部阶段</option>
                  {stages.map((s) => (
                    <option key={s}>{s}</option>
                  ))}
                </select>
                <select aria-label="状态筛选" value={filter} onChange={(e) => setFilter(e.target.value)}>
                  <option value="">全部状态</option>
                  {columns.map((x) => (
                    <option key={x} value={x}>
                      {states[x]}
                    </option>
                  ))}
                  <option value="risk">延期或受阻</option>
                  <option value="late">已延期</option>
                  <option value="mile">里程碑</option>
                </select>
                <select
                  aria-label="优先级筛选"
                  value={priority}
                  onChange={(e) => setPriority(e.target.value)}
                >
                  <option value="">全部优先级</option>
                  {['P0', 'P1', 'P2', 'P3'].map((x) => (
                    <option key={x}>{x}</option>
                  ))}
                </select>
                <button onClick={clearFilters}>重置</button>
                <button disabled={!visible.length} onClick={exportCsv}>
                  导出 CSV
                </button>
                <small>{visible.length} 项</small>
              </div>
              {tab === '看板' ? (
                <div className="pj-board">
                  {columns.map((s) => {
                    const cards = visible.filter((t) => t.status === s);
                    return (
                      <section
                        key={s}
                        onDragOver={(e) => e.preventDefault()}
                        onDrop={(e) => {
                          e.preventDefault();
                          const t = byId.get(e.dataTransfer.getData('text/plain'));
                          if (t) shift(t, s);
                        }}
                      >
                        <div className="pj-line">
                          <b>
                            <i className={'pj-dot ' + s} />
                            {states[s]}
                          </b>
                          <small>{cards.length}</small>
                        </div>
                        {cards.slice(0, cardLimit).map((t) => (
                          <button
                            className="pj-card"
                            key={t.id}
                            draggable={!archived}
                            onDragStart={(e) => e.dataTransfer.setData('text/plain', t.id)}
                            onClick={() => edit(t)}
                          >
                            <div className="pj-line">
                              <small className={t.priority}>
                                {t.priority} {t.stage}
                              </small>
                              <small>
                                {t.remote ? '飞书 ' : ''}
                                {t.progress}%
                              </small>
                            </div>
                            <b>
                              {t.milestone ? '◆ ' : ''}
                              {t.title}
                            </b>
                            {t.depends.some((id) => byId.get(id)?.status !== 'closed') && (
                              <small className="danger">等待前置任务</small>
                            )}
                            <progress value={t.progress} max="100" />
                            <div className="pj-line">
                              <span>{userName(t)}</span>
                              <small className={late(t) ? 'danger' : ''}>
                                {late(t) ? '延期 ' : ''}
                                {t.due || '未排期'}
                              </small>
                            </div>
                          </button>
                        ))}
                        {cards.length > cardLimit && (
                          <button className="pj-add" onClick={() => setCardLimit((n) => n + 60)}>
                            更多 · 还有 {cards.length - cardLimit} 项
                          </button>
                        )}
                        {active && s !== 'closed' && (
                          <button className="pj-add" onClick={() => edit({ ...blank, status: s, stage })}>
                            ＋ 添加任务
                          </button>
                        )}
                      </section>
                    );
                  })}
                </div>
              ) : tab === '时间线' ? (
                <Timeline tasks={visible} edit={edit} />
              ) : (
                <>
                  <div className="pj-scroll">
                    <table>
                      <thead>
                        <tr>
                          {['任务', '阶段', '负责人', '优先级', '状态', '进度', '截止日期', '委派'].map(
                            (x) => (
                              <th key={x}>{x}</th>
                            ),
                          )}
                        </tr>
                      </thead>
                      <tbody>
                        {visible.slice((page - 1) * 50, page * 50).map((t) => (
                          <tr key={t.id}>
                            <td>
                              <button className="link" onClick={() => edit(t)}>
                                {t.milestone ? '◆ ' : ''}
                                {t.title}
                              </button>
                            </td>
                            <td>{t.stage || '—'}</td>
                            <td>{userName(t)}</td>
                            <td className={t.priority}>{t.priority}</td>
                            <td>
                              <select
                                disabled={archived || busy}
                                value={t.status}
                                onChange={(e) => shift(t, e.target.value as Status)}
                              >
                                {columns.map((s) => (
                                  <option key={s} value={s}>
                                    {states[s]}
                                  </option>
                                ))}
                              </select>
                            </td>
                            <td>{t.progress}%</td>
                            <td className={late(t) ? 'danger' : ''}>{t.due || '—'}</td>
                            <td>
                              {t.remote ? (
                                '已委派'
                              ) : active && t.owner && t.status !== 'closed' ? (
                                <button onClick={() => assign(t)}>委派</button>
                              ) : (
                                '—'
                              )}
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                  {!visible.length && <p>暂无符合条件的任务</p>}
                  {visible.length > 50 && (
                    <div className="pj-row">
                      <button disabled={page === 1} onClick={() => setPage(page - 1)}>
                        上一页
                      </button>
                      {page}/{Math.ceil(visible.length / 50)}
                      <button disabled={page * 50 >= visible.length} onClick={() => setPage(page + 1)}>
                        下一页
                      </button>
                    </div>
                  )}
                </>
              )}
            </>
          )}
          {tab === '成员与群' && (
            <>
              <div className="pj-panel">
                <div className="pj-line">
                  <h3>飞书工作群 · {groups.length}</h3>
                  {active && <button onClick={() => open('绑定工作群')}>＋ 绑定工作群</button>}
                </div>
                <p className="pj-muted">绑定时默认添加群成员。后续可手动同步新增成员，解除关联不会移除项目成员。</p>
                {groups.map(g => (
                  <div className="pj-line pj-member" key={g.id}>
                    <b>{g.name}</b>
                    <small>…{g.id.slice(-6)}</small>
                    {active && (
                      <div className="pj-row">
                        <button disabled={busy} onClick={() => void change('syncGroup', { id: g.id })}>同步群成员</button>
                        <button disabled={busy} onClick={() => {
                          if (confirm('解除与「' + g.name + '」的关联？项目成员将保留。')) void change('unlinkGroup', { id: g.id });
                        }}>解除关联</button>
                      </div>
                    )}
                  </div>
                ))}
              </div>
              <div className="pj-panel">
                <div className="pj-line">
                  <h3>项目成员 · {members.length}</h3>
                  {active && (
                    <button className="primary" onClick={() => open('添加成员')}>
                      ＋ 添加成员
                    </button>
                  )}
                </div>
                <p className="pj-muted">
                  角色用于项目分工。成员在飞书接收委派，项目工作区和知识库仍由当前账号管理。
                </p>
                {members.map((m) => {
                  const mine = tasks.filter((t) => t.owner === m.id && t.status !== 'closed');
                  return (
                    <div key={m.id} className="pj-line pj-member">
                      <b>{m.name}</b>
                      <small>{m.role}</small>
                      <button
                        className="link"
                        onClick={() => {
                          clearFilters();
                          setOwner(m.id);
                          setTab('清单');
                        }}
                      >
                        {mine.length} 项未关闭 · {mine.reduce((a, t) => a + t.estimate, 0)} h
                      </button>
                      <span className={mine.some(late) ? 'danger' : ''}>
                        {mine.filter(late).length} 项延期
                      </span>
                      {active && (
                        <div className="pj-row">
                          <button
                            onClick={() => {
                              setPerson(m);
                              open('编辑角色');
                            }}
                          >
                            编辑角色
                          </button>
                          <button
                            onClick={() => {
                              if (confirm('从项目中移除 ' + m.name + '？')) void change('removeMember', m);
                            }}
                          >
                            移除
                          </button>
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>
            </>
          )}
          {tab === '知识库' && (
            <div className="pj-panel">
              <div className="pj-line">
                <h3>项目知识库 · {p.bases.length}</h3>
                {active && (
                  <button
                    className="primary"
                    onClick={() => {
                      open('关联知识库');
                      void getBases();
                    }}
                  >
                    ＋ 关联知识库
                  </button>
                )}
              </div>
              <p className="pj-muted">
                引用本地文档中的知识库，自动使用同步后的最新文件。解除关联不会删除文件。
              </p>
              {p.bases.map((name) => (
                <div key={name} className="pj-line pj-member">
                  <button className="link" onClick={() => void browse(name)}>
                    ▸ {name}
                  </button>
                  {active && <button onClick={() => void change('unlinkBase', { name })}>解除关联</button>}
                </div>
              ))}
              {folder && (
                <>
                  <h3>
                    {folder} · {docs.length} 个文件
                  </h3>
                  {docs.map((x) => (
                    <button
                      className="pj-wide"
                      key={x}
                      onClick={() =>
                        openStandaloneDoc(buildDocUrl(userId, username, '知识库/' + folder + '/' + x, false))
                      }
                    >
                      {x}
                    </button>
                  ))}
                </>
              )}
            </div>
          )}
          {tab === '动态' && (
            <div className="pj-panel">
              <div className="pj-line">
                <h3>项目动态</h3>
                {active && <button onClick={() => open('记录跟进')}>＋ 记录跟进</button>}
              </div>
              <Activity events={p.history} />
            </div>
          )}
        </>
      )}
      {modal && (
        <div
          className="pj-mask"
          onKeyDown={(e) => {
            if (e.key === 'Escape') dismiss();
          }}
        >
          <div className="pj-dialog" role="dialog" aria-modal="true" aria-label={modal}>
            <div className="pj-line pj-heading">
              <h2>{modal}</h2>
              <button disabled={busy} aria-label="关闭" onClick={dismiss}>
                ×
              </button>
            </div>
            {problem}
            <fieldset disabled={busy}>
              {(modal === '新建项目' || modal === '项目设置') && (
                <form
                  onSubmit={(e) => {
                    e.preventDefault();
                    void change(modal === '新建项目' ? 'create' : 'edit', details);
                  }}
                >
                  <label>
                    项目名称
                    <input
                      autoFocus
                      required
                      maxLength={100}
                      value={details.name}
                      onChange={(e) => setDetails({ ...details, name: e.target.value })}
                    />
                  </label>
                  <label>
                    目标与验收标准
                    <textarea
                      rows={4}
                      value={details.goal}
                      onChange={(e) => setDetails({ ...details, goal: e.target.value })}
                    />
                  </label>
                  <div className="pj-grid">
                    <label>
                      开始日期
                      <input
                        type="date"
                        value={details.start}
                        onChange={(e) => setDetails({ ...details, start: e.target.value })}
                      />
                    </label>
                    <label>
                      计划完成
                      <input
                        type="date"
                        value={details.due}
                        onChange={(e) => setDetails({ ...details, due: e.target.value })}
                      />
                    </label>
                  </div>
                  <div className="pj-line">
                    {modal === '项目设置' && (
                      <button
                        type="button"
                        onClick={() => {
                          if (confirm('归档后项目将转为只读，可随时恢复。')) void change('archive');
                        }}
                      >
                        归档项目
                      </button>
                    )}
                    <button className="primary" disabled={!details.name.trim()}>
                      {modal === '新建项目' ? '创建项目' : '保存设置'}
                    </button>
                  </div>
                </form>
              )}
              {draft && (
                <>
                  <form
                    onSubmit={(e) => {
                      e.preventDefault();
                      void change('task', { ...task, note });
                    }}
                  >
                    <fieldset disabled={archived}>
                      <label>
                        任务名称
                        <input
                          autoFocus
                          required
                          maxLength={150}
                          value={task.title}
                          onChange={(e) => patch({ title: e.target.value })}
                        />
                      </label>
                      <label>
                        说明与交付要求
                        <textarea
                          rows={3}
                          value={task.description}
                          onChange={(e) => patch({ description: e.target.value })}
                        />
                      </label>
                      <div className="pj-grid">
                        <label>
                          负责人
                          <select
                            aria-label="负责人"
                            disabled={!!task.remote}
                            value={task.owner}
                            onChange={(e) => patch({ owner: e.target.value })}
                          >
                            <option value="">待分配</option>
                            {members.map((m) => (
                              <option key={m.id} value={m.id}>
                                {m.name} · {m.role}
                              </option>
                            ))}
                          </select>
                        </label>
                        <label>
                          阶段
                          <input
                            aria-label="阶段"
                            list="pj-stages"
                            placeholder="如：方案设计"
                            value={task.stage}
                            onChange={(e) => patch({ stage: e.target.value })}
                          />
                          <datalist id="pj-stages">
                            {stages.map((s) => (
                              <option key={s}>{s}</option>
                            ))}
                          </datalist>
                        </label>
                        <label>
                          优先级
                          <select value={task.priority} onChange={(e) => patch({ priority: e.target.value })}>
                            {['P0 紧急', 'P1 高', 'P2 中', 'P3 低'].map((x) => (
                              <option key={x} value={x.slice(0, 2)}>
                                {x}
                              </option>
                            ))}
                          </select>
                        </label>
                        <label>
                          预计工时 (h)
                          <input
                            type="number"
                            min="0"
                            max="100000"
                            value={task.estimate || ''}
                            onChange={(e) => patch({ estimate: Number(e.target.value) })}
                          />
                        </label>
                        <label>
                          开始日期
                          <input
                            type="date"
                            value={task.start}
                            onChange={(e) => patch({ start: e.target.value })}
                          />
                        </label>
                        <label>
                          截止日期
                          <input
                            type="date"
                            value={task.due}
                            onChange={(e) => patch({ due: e.target.value })}
                          />
                        </label>
                        <label>
                          状态
                          <select
                            aria-label="状态"
                            value={task.status}
                            onChange={(e) => setTask(move(task, e.target.value as Status))}
                          >
                            {columns.map((s) => (
                              <option key={s} value={s}>
                                {states[s]}
                              </option>
                            ))}
                          </select>
                        </label>
                        <label>
                          完成进度 · {task.progress}%
                          <input
                            type="range"
                            min="0"
                            max="100"
                            disabled={task.status === 'closed'}
                            value={task.progress}
                            onChange={(e) =>
                              patch({
                                progress: Number(e.target.value),
                                status: task.status === 'todo' ? 'doing' : task.status,
                              })
                            }
                          />
                        </label>
                      </div>
                      {!members.length && <small>需要委派？先在「成员与群」里添加飞书联系人。</small>}
                      {task.owner && !task.remote && (
                        <small>
                          新建任务或更换负责人后，会自动发送飞书私信。委派到飞书仍需单独确认。
                        </small>
                      )}
                      {task.owner && task.due && task.status !== 'closed' && task.progress < 100 && (
                        <small>未完成的任务将在截止前一天上午 9 点（北京时间）提醒负责人。请保持 Jcowork 运行，当天重新启动会补发。</small>
                      )}
                      <label className="pj-check">
                        <input
                          type="checkbox"
                          checked={task.milestone}
                          onChange={(e) => patch({ milestone: e.target.checked })}
                        />
                        设为里程碑
                      </label>
                      {tasks.length > Number(!!task.id) && (
                        <details>
                          <summary>前置任务 · {task.depends.length}</summary>
                          <div className="pj-deps">
                            {tasks
                              .filter((t) => t.id !== task.id)
                              .map((t) => (
                                <label className="pj-check" key={t.id}>
                                  <input
                                    type="checkbox"
                                    checked={task.depends.includes(t.id)}
                                    onChange={(e) =>
                                      patch({
                                        depends: e.target.checked
                                          ? [...task.depends, t.id]
                                          : task.depends.filter((id) => id !== t.id),
                                      })
                                    }
                                  />
                                  {t.title} · {states[t.status]}
                                </label>
                              ))}
                          </div>
                        </details>
                      )}
                      <label>
                        跟进记录
                        <textarea
                          placeholder="最新进展、风险或验收结论"
                          value={note}
                          onChange={(e) => setNote(e.target.value)}
                        />
                      </label>
                      {task.remote && (
                        <p className="pj-muted">
                          已委派到飞书。保存标题、说明、截止日期或完成状态的更改也会更新飞书任务。进度百分比与跟进记录仅在项目内保存。
                        </p>
                      )}
                      {!archived && (
                        <div className="pj-row">
                          <button className="primary" disabled={!task.title.trim()}>
                            {task.id ? '保存任务' : '创建任务'}
                          </button>
                          {task.id && (
                            <button
                              type="button"
                              disabled={!task.title.trim()}
                              onClick={() => {
                                if (!task.remote || confirm('同步更改飞书任务的完成状态？'))
                                  void change('task', {
                                    ...move(task, task.status === 'closed' ? 'doing' : 'closed'),
                                    note,
                                  });
                              }}
                            >
                              {task.status === 'closed' ? '重新打开' : '关闭任务'}
                            </button>
                          )}
                        </div>
                      )}
                    </fieldset>
                  </form>
                  {task.id && (
                    <>
                      {active && (
                        <div className="pj-row">
                          {task.remote ? (
                            <button disabled={dirtyTask} onClick={() => void change('sync', { id: task.id })}>
                              读取飞书完成状态
                            </button>
                          ) : (
                            task.owner &&
                            task.status !== 'closed' && (
                              <button disabled={dirtyTask} onClick={() => assign(task)}>
                                委派到飞书
                              </button>
                            )
                          )}
                          {task.owner && task.status !== 'closed' && (
                            <button disabled={dirtyTask} onClick={() => message(task)}>
                              提醒负责人
                            </button>
                          )}
                          {task.url.startsWith('https://') && (
                            <a href={task.url} target="_blank" rel="noreferrer">
                              查看飞书任务
                            </a>
                          )}
                        </div>
                      )}
                      <h3>跟进历史</h3>
                      <Activity events={p?.history.filter((h) => h.task === task.id) || []} />
                    </>
                  )}
                </>
              )}
              {(modal === '添加成员' || modal === '绑定工作群') && (
                <ProjectDirectory
                  token={token}
                  groups={modal === '绑定工作群'}
                  members={members}
                  bound={groups}
                  bind={(selected, importMembers) => void change('group', { groups: selected, importMembers })}
                  choose={(x) => void change('member', x)}
                />
              )}
              {modal === '编辑角色' && person && (
                <>
                  <label>
                    {person.name}
                    <input
                      value={person.role}
                      onChange={(e) => setPerson({ ...person, role: e.target.value })}
                    />
                  </label>
                  <button className="primary" onClick={() => void change('member', person)}>
                    保存角色
                  </button>
                </>
              )}
              {modal === '关联知识库' && (
                <>
                  <div className="pj-line">
                    <b>已有知识库</b>
                    <button onClick={() => void getBases()}>刷新列表</button>
                  </div>
                  {bases.map((name) => (
                    <div key={name} className="pj-line">
                      <span>{name}</span>
                      <button
                        disabled={p?.bases.includes(name)}
                        onClick={() => void change('base', { name })}
                      >
                        {p?.bases.includes(name) ? '已关联' : '关联'}
                      </button>
                    </div>
                  ))}
                  <details
                    onToggle={(e) => {
                      if (!e.currentTarget.open) void getBases();
                    }}
                  >
                    <summary>管理知识库 · 上传、飞书导入或删除</summary>
                    <KnowledgeBases token={token} onDeleted={(name) => {
                      void getBases();
                      if (p?.bases.includes(name)) void load(p.id);
                    }} />
                  </details>
                </>
              )}
              {modal === '委派到飞书' && (
                <>
                  <p>
                    将为 <b>{userName(task)}</b> 创建飞书任务，成员可在飞书标记完成。
                  </p>
                  <h3>{task.title}</h3>
                  <p>{task.description}</p>
                  <p>截止日期 · {task.due || '未设置'}</p>
                  <button className="primary" onClick={() => void change('delegate', { id: task.id })}>
                    确认委派
                  </button>
                </>
              )}
              {['发送项目周报', '提醒负责人', '记录跟进'].includes(modal) && (
                <>
                  {modal === '发送项目周报' && (
                    <label>收件群
                      <select value={reportGroup} onChange={e => setReportGroup(e.target.value)}>
                        <option value="">请选择收件群</option>
                        {groups.map(g => <option key={g.id} value={g.id}>{g.name} · …{g.id.slice(-6)}</option>)}
                      </select>
                    </label>
                  )}
                  <label>
                    {modal === '记录跟进' ? '项目进展、风险或决策'
                      : modal === '发送项目周报' ? '周报内容' : '收件人 · ' + userName(task)}
                    <textarea rows={10} value={note} onChange={(e) => setNote(e.target.value)} />
                  </label>
                  <button
                    className="primary"
                    disabled={!note.trim() || (modal === '发送项目周报' && !reportGroup)}
                    onClick={() =>
                      void change(
                        modal === '记录跟进' ? 'note' : modal === '发送项目周报' ? 'report' : 'remind',
                        modal === '发送项目周报' ? { groupId: reportGroup, note } : { id: modal === '提醒负责人' ? task.id : '', note },
                      )
                    }
                  >
                    {modal === '记录跟进' ? '保存记录' : '确认发送到飞书'}
                  </button>
                </>
              )}
            </fieldset>
          </div>
        </div>
      )}
    </div>
  );
}
