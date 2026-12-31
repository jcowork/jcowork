import { useEffect, useState } from 'react';

export type Account = { id: string; username: string };
export type Sharing = {
  role: 'owner' | 'collaborator';
  creator: string;
  collaborators?: Account[];
  sharedCount: number;
};

export default function ProjectSharing({ project, token, change }: {
  project: Sharing & { name: string; id: string; archived: boolean };
  token: string;
  change: (action: string, data: unknown) => void;
}) {
  const [query, setQuery] = useState('');
  const [selected, setSelected] = useState<Account[]>([]);
  const [matches, setMatches] = useState<Account[]>([]);
  const [message, setMessage] = useState('');
  useEffect(() => {
    if (!query.trim()) return;
    const controller = new AbortController();
    const timer = setTimeout(async () => {
      try {
        const url = '/api/projects/' + project.id + '/candidates?q=' + encodeURIComponent(query.trim());
        const res = await fetch(url, { headers: { Authorization: 'Bearer ' + token }, signal: controller.signal });
        const result = await res.json();
        if (!res.ok) throw new Error(result.error || '搜索失败');
        setMatches(result);
        setMessage(result.length ? '' : '未找到可添加的用户，请核对完整账号。');
      } catch (e) {
        if (!controller.signal.aborted) setMessage(String(e));
      }
    }, 250);
    return () => { clearTimeout(timer); controller.abort(); };
  }, [query, token, project.id]);
  function search(value: string) {
    setQuery(value);
    setMatches([]);
    setMessage('');
  }
  return <>
    <div>
      <h3>{project.name}</h3>
      <p className="pj-muted">协作者可以修改项目资料、管理任务和记录跟进，并只读访问关联知识库。项目成员、工作群和共享权限仍由你管理。</p>
    </div>
    {!project.archived && <>
      <label>添加协作者
        <input autoFocus placeholder="搜索公开用户名，或输入完整用户名或账号 ID" value={query}
          onChange={e => search(e.target.value)} />
      </label>
      {message && <small role="status">{message}</small>}
      {matches.map(account => (
        <div className="pj-line" key={account.id}>
          <b>{account.username}</b>
          <button disabled={selected.some(a => a.id === account.id)}
            onClick={() => { setSelected([...selected, account]); search(''); }}>＋ 选择</button>
        </div>
      ))}
      {!!selected.length && <div className="pj-row">
        {selected.map(a => <button key={a.id} onClick={() => setSelected(selected.filter(x => x.id !== a.id))}>
          {a.username} ×
        </button>)}
        <button className="primary" onClick={() => change('share', { users: selected.map(a => a.id) })}>
          确认共享给 {selected.length} 人
        </button>
      </div>}
    </>}
    <div>
      <h3>当前访问权限</h3>
      <div className="pj-line pj-member"><b>{project.creator}</b><small>创建者</small></div>
      {project.collaborators?.map(a => (
        <div className="pj-line pj-member" key={a.id}>
          <b>{a.username}</b><small>协作者</small>
          <button onClick={() => {
            if (confirm('取消与「' + a.username + '」的共享？对方将立即失去项目访问权限。')) change('unshare', { user: a.id });
          }}>移除</button>
        </div>
      ))}
    </div>
  </>;
}
