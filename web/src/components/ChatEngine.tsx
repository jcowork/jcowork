import { useEffect, useRef, useState } from 'react';

type Status = 'checking' | 'offline' | 'pending' | 'ready' | 'failed' | 'error';

export function useChatEngine(user: string, token: string, conv: string, visible: boolean, busy: boolean) {
  const key = 'jcowork_engine_' + JSON.stringify([user, conv]);
  const [selection, setSelection] = useState({ key: '', value: '' });
  const saved = selection.key === key ? selection.value : localStorage.getItem(key);
  const engine = saved === 'codex' || saved === 'qoder' ? saved : 'default';
  const [state, setState] = useState<{ id: string; status: Status; error?: string }>();
  const pendingLogin = useRef("");
  const [request, setRequest] = useState(0);
  const id = key + engine;
  const status = state?.id === id ? state.status : 'checking';
  const ready = engine === 'default' || status === 'ready';

  useEffect(() => {
    if (!visible || engine === 'default' || !token) return;
    const controller = new AbortController();
    let timer: number;
    async function check(login = false) {
      try {
        const res = await fetch('/api/chat-cli/' + engine, {
          method: login ? 'POST' : 'GET',
          signal: controller.signal,
          headers: { Authorization: 'Bearer ' + token },
        });
        const data = await res.json();
        if (!res.ok) throw new Error(data.error || '无法检查登录状态');
        if (controller.signal.aborted) return;
        setState({ id, status: data.status });
        if (data.status === 'pending') timer = window.setTimeout(() => check(), 1800);
      } catch (e) {
        if (!controller.signal.aborted) setState({ id, status: 'error', error: String(e) });
      }
    }
    const login = pendingLogin.current === id;
    pendingLogin.current = "";
    void check(login);
    return () => { controller.abort(); window.clearTimeout(timer); };
  }, [id, engine, token, visible, request]);

  const refresh = (login: boolean) => {
    setState({ id, status: 'checking' });
    pendingLogin.current = login ? id : "";
    setRequest(n => n + 1);
  };
  const selector = <select aria-label="对话引擎" title="切换对话引擎" disabled={busy} value={engine}
      onChange={e => {
        const value = e.target.value;
        localStorage.setItem(key, value);
        setState(undefined);
        setSelection({ key, value });
      }}>
      <option value="default">默认对话</option>
      <option value="codex">Codex CLI</option>
      <option value="qoder">Qoder CLI</option>
    </select>;
  const engineStatus = engine !== 'default' && <div className="chat-engine-status">
      {status === 'checking' ? '检查登录中…' : status === 'pending' ? '等待浏览器授权…' :
        status === 'ready' ? <button type="button" disabled={busy} onClick={() => refresh(false)} title="刷新登录状态" style={{ color:'#59cfaf' }}>已登录 ↻</button> :
        status === 'error' ? <><span>{state?.error}</span><button type="button" onClick={() => refresh(false)}>重试</button></> :
        <>{status === 'failed' && '登录未完成'}<button type="button" className="tech-btn" style={{ padding:'3px 8px', fontSize:12 }} onClick={() => refresh(true)}>浏览器登录</button></>}
      <span>将向所选服务发送对话上下文</span>
  </div>;
  return { engine, ready, selector, engineStatus };
}
