import { type ReactNode, useCallback, useEffect, useState } from 'react';

import { useProjectUpdates } from './useProjectUpdates';

type Summary = { role: string; creator: string; id: string; name: string; archived: boolean };
type Draft = { id: string; action: string; path: string; content: string; remote: boolean };
type Props = {
  engineSelector: ReactNode;
  engineStatus: ReactNode;
  project: string;
  token: string;
  conv: string;
  visible: boolean;
  streaming: boolean;
  onChange: (id: string) => void;
};

export default function ProjectScope({ engineSelector, engineStatus, project, token, conv, visible, streaming, onChange }: Props) {
  const [projects, setProjects] = useState<Summary[]>([]);
  const [items, setItems] = useState<Draft[]>([]);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState('');
  const [docUrl, setDocUrl] = useState('');
  const [error, setError] = useState('');
  const [refresh, setRefresh] = useState(0);
  const endpoint = '/api/projects/' + encodeURIComponent(project) + '/drafts';

  useProjectUpdates(token, visible, () => setRefresh(n => n + 1));

  const request = useCallback(async (url: string, body?: object) => {
    const res = await fetch(url, {
      headers: { Authorization: 'Bearer ' + token, 'Content-Type': 'application/json' },
      ...(body ? { method: 'POST', body: JSON.stringify(body) } : {}),
    });
    const result = await res.json();
    if (!res.ok) throw new Error(result.error || '加载项目失败');
    return result;
  }, [token]);

  useEffect(() => {
    if (!visible) return;
    let alive = true;
    request('/api/projects').then(rows => {
      if (alive) setProjects(rows.filter((x: Summary) => !x.archived));
    }).catch(e => { if (alive) setError(e.message); });
    return () => { alive = false; };
  }, [visible, request, refresh]);

  useEffect(() => {
    if (!visible || !project || busy) return;
    if (streaming) return;
    let alive = true;
    request(endpoint + '?conv=' + encodeURIComponent(conv)).then(data => {
      if (!alive) return;
      setError('');
      setItems(data.items);
    }).catch(e => {
      if (alive) { setItems([]); setError(e.message); }
    });
    return () => { alive = false; };
  }, [visible, request, endpoint, project, conv, streaming, busy, refresh]);

  async function decide(d: Draft, approve: boolean) {
    setBusy(true);
    setError('');
    setNotice('');
    setDocUrl('');
    try {
      const result = await request(endpoint, { conv, id: d.id, approve });
      setItems(old => old.filter(x => x.id !== d.id));
      if (approve && d.action === 'create_feishu') {
        setDocUrl(result.url);
        setNotice(result.warning || (result.paused ? '飞书文档已创建，恢复同步后可在本地查看。' : '飞书文档已创建，下次同步后可在本地查看。'));
        return;
      }
      const verb = !approve ? '已取消' : d.action === 'delete' ? '已删除' : d.remote ? '已保存并同步飞书' : '已保存';
      setNotice(verb + ' · ' + d.path);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }

  return <div style={{ fontSize: 12, color: '#98b4d6', marginBottom: 9, overflowWrap: 'anywhere' }}>
    <div className="chat-scope-row">
      {engineSelector}
      <select aria-label="项目" id={'scope-' + conv} value={project} disabled={streaming || busy}
        title={projects.find(x => x.id === project)?.name || '选择项目，开启独立对话'} onChange={e => onChange(e.target.value)}>
        <option value="">默认项目</option>
        {project && !projects.some(x => x.id === project) && <option value={project}>当前项目不可用</option>}
        {projects.map(x => (
          <option key={x.id} value={x.id}>
            {x.role === 'collaborator' && '[共享 · ' + x.creator + '] '}
            {projects.some(other => other.id !== x.id && other.name === x.name)
              ? x.name + ' · ' + x.id.slice(-6) : x.name}
          </option>
        ))}
      </select>
    </div>
    {engineStatus}
    {notice && !streaming && <div role="status">{notice} {docUrl && <a href={docUrl} target="_blank" rel="noopener noreferrer">打开飞书文档</a>}</div>}
    {error && <div role="alert" style={{color:'#ffac90'}}>{error}</div>}
    <div style={{ maxHeight: '32vh', overflowY: 'auto' }}>
      {items.map(d => <div key={d.id} style={{ padding: 8, marginTop: 6, background: '#182639', borderRadius: 8 }}>
        <strong>{d.action === 'delete' ? '永久删除本地文件' : d.action === 'create_feishu' ? '在知识库绑定的飞书位置新建文档' : d.remote ? '修改飞书原文' : d.action === 'create' ? '新建本地文档' : '修改本地文档'} · {d.path}</strong>
        {d.action !== 'delete' && <details><summary style={{ cursor: 'pointer' }}>查看保存内容</summary>
          <pre style={{ whiteSpace: 'pre-wrap' }}>{d.content}</pre></details>}
        <div style={{display:'flex',gap:8,marginTop:6}}>
          <button className="tech-icon-btn" disabled={streaming || busy} onClick={() => decide(d, true)}>
            {d.action === 'delete' ? '确认删除' : d.action === 'create_feishu' ? '确认在飞书创建' : d.remote ? '确认保存并同步飞书' : '确认保存'}
          </button>
          <button className="tech-icon-btn" disabled={streaming || busy} onClick={() => decide(d, false)}>取消</button>
        </div>
      </div>)}
    </div>
  </div>;
}
