import { useEffect, useState } from 'react';

type Summary = { id: string; name: string; archived: boolean };
type Draft = { id: string; action: string; path: string; content: string; remote: boolean };
type Props = {
  project: string;
  token: string;
  conv: string;
  visible: boolean;
  streaming: boolean;
  onChange: (id: string) => void;
};

export default function ProjectScope({ project, token, conv, visible, streaming, onChange }: Props) {
  const [projects, setProjects] = useState<Summary[]>([]);
  const [bases, setBases] = useState<string[]>([]);
  const [items, setItems] = useState<Draft[]>([]);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState('');
  const [error, setError] = useState('');
  const [refresh, setRefresh] = useState(0);
  const endpoint = '/api/projects/' + encodeURIComponent(project) + '/drafts';

  useEffect(() => {
    if (!visible) return;
    const reload = () => setRefresh(n => n + 1);
    window.addEventListener('focus', reload);
    return () => window.removeEventListener('focus', reload);
  }, [visible]);

  async function request(url: string, body?: object) {
    const res = await fetch(url, {
      headers: { Authorization: 'Bearer ' + token, 'Content-Type': 'application/json' },
      ...(body ? { method: 'POST', body: JSON.stringify(body) } : {}),
    });
    const result = await res.json();
    if (!res.ok) throw new Error(result.error || '加载项目失败');
    return result;
  }

  useEffect(() => {
    if (!visible) return;
    let alive = true;
    request('/api/projects').then(rows => {
      if (alive) setProjects(rows.filter((x: Summary) => !x.archived));
    }).catch(e => { if (alive) setError(e.message); });
    return () => { alive = false; };
  }, [visible, token, refresh]);

  useEffect(() => {
    if (!visible || !project || busy) return;
    if (streaming) { setNotice(''); return; }
    let alive = true;
    request(endpoint + '?conv=' + encodeURIComponent(conv)).then(data => {
      if (!alive) return;
      setBases(data.bases);
      setItems(data.items);
    }).catch(e => {
      if (alive) { setItems([]); setBases([]); setError(e.message); }
    });
    return () => { alive = false; };
  }, [visible, token, project, conv, streaming, busy, refresh]);

  async function decide(d: Draft, approve: boolean) {
    setBusy(true);
    setError('');
    setNotice('');
    try {
      await request(endpoint, { conv, id: d.id, approve });
      setItems(old => old.filter(x => x.id !== d.id));
      const verb = !approve ? '已取消' : d.action === 'delete' ? '已删除' : d.remote ? '已保存并同步飞书' : '已保存';
      setNotice(verb + ' · ' + d.path);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }

  return <div style={{ fontSize: 12, color: '#98b4d6', marginBottom: 9, overflowWrap: 'anywhere' }}>
    <div style={{ display: 'flex', gap: 9, alignItems: 'center' }}>
      <label htmlFor={'scope-' + conv}>项目</label>
      <select id={'scope-' + conv} value={project} disabled={streaming || busy}
        style={{ color: '#dceaff', background: '#15253c', border: '1px solid #345477', borderRadius: 7, padding: '5px 9px', maxWidth: '50%' }}
        title="切换项目将开启独立对话" onChange={e => onChange(e.target.value)}>
        <option value="">普通对话</option>
        {project && !projects.some(x => x.id === project) && <option value={project}>当前项目</option>}
        {projects.map(x => <option key={x.id} value={x.id}>{x.name}</option>)}
      </select>
      {project && <span style={{ overflow: 'hidden', whiteSpace: 'nowrap', textOverflow: 'ellipsis', flex: 1 }} title={bases.join('、')}>
        {bases.length ? '项目知识库 · ' + bases.join('、') : '未关联知识库，可使用已启用的技能'}
      </span>}
      {project && <button className="tech-icon-btn" disabled={busy} onClick={() => {setError(''); setRefresh(x => x + 1);}}>刷新</button>}
    </div>
    {notice && <div role="status">{notice}</div>}
    {error && <div role="alert" style={{color:'#ffac90'}}>{error}</div>}
    <div style={{ maxHeight: '32vh', overflowY: 'auto' }}>
      {items.map(d => <div key={d.id} style={{ padding: 8, marginTop: 6, background: '#182639', borderRadius: 8 }}>
        <strong>{d.action === 'delete' ? '永久删除本地文件' : d.remote ? '修改飞书原文' : d.action === 'create' ? '新建本地文档' : '修改本地文档'} · {d.path}</strong>
        {d.action !== 'delete' && <details><summary style={{ cursor: 'pointer' }}>查看保存内容</summary>
          <pre style={{ whiteSpace: 'pre-wrap' }}>{d.content}</pre></details>}
        <div style={{display:'flex',gap:8,marginTop:6}}>
          <button className="tech-icon-btn" disabled={streaming || busy} onClick={() => decide(d, true)}>
            {d.action === 'delete' ? '确认删除' : d.remote ? '确认保存并同步飞书' : '确认保存'}
          </button>
          <button className="tech-icon-btn" disabled={streaming || busy} onClick={() => decide(d, false)}>取消</button>
        </div>
      </div>)}
    </div>
  </div>;
}
