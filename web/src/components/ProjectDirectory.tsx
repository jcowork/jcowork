import { useEffect, useState } from 'react';

export type Contact = { id: string; name: string; role: string };
type Props = {
  token: string;
  groups: boolean;
  bound: Contact[];
  bind: (groups: Contact[], importMembers: boolean) => void;
  members: Contact[];
  choose: (item: Contact) => void;
};

export function ProjectDirectory({ token, groups, bound, members, choose, bind }: Props) {
  const [path, setPath] = useState<Contact[]>([]);
  const [groupId, setGroupId] = useState(groups ? '' : bound[0]?.id || '');
  const inGroup = !!groupId;
  const group = bound.find(g => g.id === groupId);
  const [selected, setSelected] = useState<Contact[]>([]);
  const [importMembers, setImportMembers] = useState(true);
  const [attempt, setAttempt] = useState(0);
  const [filter, setFilter] = useState('');
  const [role, setRole] = useState('项目成员');
  const [items, setItems] = useState<Contact[]>([]);
  const [departments, setDepartments] = useState<Contact[]>([]);
  const [error, setError] = useState('');
  const [loading, setLoading] = useState(true);
  const parent = groupId || path.at(-1)?.id;
  useEffect(() => {
    const controller = new AbortController();
    const warnings = new Set<string>();
    const load = async (kind: string, update: (list: Contact[]) => void) => {
      let page = '';
      const rows = new Map<string, Contact>();
      const dirs = new Map<string, Contact>();
      const seen = new Set<string>();
      do {
        const q = new URLSearchParams({ kind, page, parent: parent || '' });
        const res = await fetch('/api/projects/directory?' + q, {
          signal: controller.signal,
          headers: { Authorization: 'Bearer ' + token },
        });
        const data = await res.json();
        if (controller.signal.aborted) return;
        if (!res.ok) throw new Error(data.error || '读取飞书失败');
        for (const item of data.items) rows.set(item.id, item);
        update([...rows.values()]);
        if (kind === 'scope') {
          for (const item of data.departments || []) dirs.set(item.id, item);
          setDepartments([...dirs.values()]);
          for (const warning of data.warnings || []) warnings.add(warning);
        }
        page = data.next;
        if (seen.has(page)) throw new Error('飞书目录分页异常');
        seen.add(page);
      } while (page);
    };
    const timer = setTimeout(async () => {
      setLoading(true);
      setError('');
      try {
        if (groups || inGroup) {
          await load(groups ? 'groups' : 'groupMembers', setItems);
        } else {
          const department = async () => {
            const results = await Promise.allSettled([
              load('members', setItems), load('departments', setDepartments),
            ]);
            for (const result of results) {
              if (result.status === 'rejected') warnings.add(result.reason.message);
            }
          };
          if (parent) await department();
          else {
            try { await load('scope', setItems); }
            catch (e) {
              // Older apps may have department permissions but no scope API.
              if (controller.signal.aborted) return;
              if (e instanceof Error && e.message.includes('未授权读取通讯录')) await department();
              else throw e;
            }
          }
        }
      } catch (e) {
        warnings.add(e instanceof Error ? e.message : '无法读取飞书，请重试');
      }
      if (controller.signal.aborted) return;
      setError([...warnings].join(' '));
      setLoading(false);
    }, 0);
    return () => {
      clearTimeout(timer);
      controller.abort();
    };
  }, [token, groups, inGroup, parent, attempt]);
  function navigate(next: Contact[], fromGroup = '') {
    setAttempt(n => n + 1);
    setItems([]);
    setDepartments([]);
    setPath(next);
    setFilter('');
    setLoading(true);
    setGroupId(fromGroup);
  }
  const match = (x: Contact) => x.name.toLowerCase().includes(filter.trim().toLowerCase());
  const contacts = items.filter(match);
  const dirs = departments.filter(match);
  return (
    <>
      <p className="pj-muted">
        {groups
          ? '可多选机器人已加入的群聊。相同成员只添加一次，保留已有角色。不会自动发送消息或共享文件。'
          : '仅显示当前飞书应用有权访问的联系人。添加成员不会发送邀请或共享文件。'}
      </p>
      {!groups && (
        <div className="pj-row">
          <button onClick={() => navigate([])} className={!inGroup ? 'selected' : ''}>
            通讯录
          </button>
          {bound.length > 0 && (
            <select aria-label="工作群成员" value={groupId} onChange={e => navigate([], e.target.value)}>
              <option value="">选择工作群</option>
              {bound.map(g => <option key={g.id} value={g.id}>{g.name} · …{g.id.slice(-6)}</option>)}
            </select>
          )}
          {!inGroup &&
            path.map((x, i) => (
              <button key={x.id} onClick={() => navigate(path.slice(0, i + 1))}>
                {x.name}
              </button>
            ))}
        </div>
      )}
      <div className="pj-grid">
        <input placeholder="搜索当前列表" value={filter} onChange={(e) => setFilter(e.target.value)} />
        {!groups && (
          <input
            aria-label="项目角色"
            maxLength={40}
            value={role}
            onChange={(e) => setRole(e.target.value)}
            placeholder="项目角色"
          />
        )}
      </div>
      {groups && (
        <div className="pj-line">
          <label className="pj-check">
            <input type="checkbox" checked={importMembers} onChange={e => setImportMembers(e.target.checked)} />
            将群成员添加为项目成员
          </label>
          <button className="primary" disabled={!selected.length} onClick={() => bind(selected, importMembers)}>
            绑定所选群（{selected.length}）
          </button>
        </div>
      )}
      {loading && <small>正在读取飞书…</small>}
      {error && (
        <div role="alert">
          {error}
          <button onClick={() => navigate(path, groupId)}>重试</button>
          {bound.length > 0 && !groups && <button onClick={() => navigate([], inGroup ? '' : bound[0].id)}>
            {inGroup ? '改用通讯录' : '改用工作群成员'}
          </button>}
        </div>
      )}
      {!loading && !groups && !error && <small>
        {inGroup ? group?.name + ' · 工作群成员' : '飞书授权范围'} · {items.length} 位联系人
        {!inGroup && !path.length && '。如需更多联系人，请管理员调整应用通讯录范围。'}
      </small>}
      {dirs.map((x) => (
        <button className="pj-wide" key={x.id} onClick={() => navigate([...path, x])}>
          ▸ {x.name}
        </button>
      ))}
      {contacts.map((x) => {
        if (groups) {
          const linked = bound.some(g => g.id === x.id);
          return (
            <label className="pj-check" key={x.id}>
              <input type="checkbox" disabled={linked} checked={linked || selected.some(g => g.id === x.id)}
                onChange={e => setSelected(e.target.checked
                  ? [...selected, { ...x, role: '' }] : selected.filter(g => g.id !== x.id))} />
              <b>{x.name}</b>
              <small>…{x.id.slice(-6)} {linked && '已关联'}</small>
            </label>
          );
        }
        const added = members.some((m) => m.id === x.id);
        return (
          <div className="pj-line" key={x.id}>
            <b>{x.name}</b>
            <small>…{x.id.slice(-6)}</small>
            <button
              disabled={added}
              onClick={() => choose({ ...x, role: role.trim() || '项目成员' })}
            >
              {added ? '已添加' : '添加'}
            </button>
          </div>
        );
      })}
      {!loading && !error && !dirs.length && !contacts.length && <p>当前范围内没有匹配结果。</p>}
    </>
  );
}
