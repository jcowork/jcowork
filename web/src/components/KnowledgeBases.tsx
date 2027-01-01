import { useCallback, useEffect, useRef, useState } from 'react';
import { useLang } from '../i18n';
import './KnowledgeBases.css';

type Mode = 'local' | 'document' | 'space';
type Base = { name: string; source: null | {
  kind: string; count: number; last: number | null; paused: boolean; message: string;
} };
const pathOf = (f: File) => f.webkitRelativePath || f.name;

type Label = (zh: string, en: string) => string;

function useKnowledgeRequest(token: string) {
  return useCallback(async (suffix = '', init?: RequestInit) => {
    const res = await fetch('/api/knowledge' + suffix, {
      ...init, headers: { Authorization: 'Bearer ' + token, ...init?.headers },
    });
    const data = await res.json().catch(() => null);
    if (!res.ok || !data) throw new Error(data?.error || 'HTTP ' + res.status);
    return data;
  }, [token]);
}

async function uploadFiles(request: ReturnType<typeof useKnowledgeRequest>, target: string, files: File[],
  setProgress: (value: string) => void, label: Label) {
  const problems: string[] = [];
  const retry: File[] = [];
  for (const [i, file] of files.entries()) {
    const path = pathOf(file);
    setProgress((i + 1) + ' / ' + files.length + ' · ' + path);
    try {
      if (file.size > 49 * 1024 * 1024) throw new Error('> 49 MB');
      const q = new URLSearchParams({ name: target, path });
      const result = await request('/upload?' + q, { method: 'POST', body: file });
      if (!result.indexed) problems.push(path + label(' 已保存，索引失败', ' saved, indexing failed'));
    } catch (e) {
      retry.push(file);
      problems.push(path + ' · ' + String(e));
    }
  }
  const notice = label('已保存 ', 'Saved ') + (files.length - retry.length) + ' / ' + files.length + '\n' + problems.join('\n');
  return { retry, notice };
}

function FilePicker({ files, onSelect, onClear }: {
  files: File[]; onSelect: (list: FileList | null) => void; onClear: () => void;
}) {
  const { lang } = useLang();
  const label: Label = (zh, en) => lang === 'zh' ? zh : en;
  return <>
    <div className="kb-row">
      {[false, true].map(folder => <label key={String(folder)} className="kb-picker">
        {folder ? label('选择文件夹', 'Choose folder') : label('选择文件', 'Choose files')}
        <input type="file" multiple {...(folder ? { webkitdirectory: '' } : {})}
          onChange={e => { onSelect(e.target.files); e.target.value = ''; }} />
      </label>)}
      {!!files.length && <button type="button" onClick={onClear}>{label('清空', 'Clear')} ({files.length})</button>}
    </div>
    <small>PDF · Word · Excel · PowerPoint · Markdown · TXT · CSV · HTML · ≤ 49 MB / {label('文件', 'file')}</small>
    {!!files.length && <details><summary>{label('已选择 ', 'Selected ')}{files.length}</summary>
      <pre>{files.map(pathOf).join('\n')}</pre></details>}
  </>;
}

function FeishuInput({ mode, input, setInput }: {
  mode: 'space' | 'document'; input: string; setInput: (value: string) => void;
}) {
  const { lang } = useLang();
  const label: Label = (zh, en) => lang === 'zh' ? zh : en;
  return <>
    <label>{mode === 'space' ? label('知识库 ID 或库内任一节点链接', 'Space ID or any wiki node URL') : label('文档或知识库节点链接', 'Document or wiki node URL')}
      <input required value={input} onChange={e => setInput(e.target.value)} placeholder="https://…feishu.cn/wiki/…" />
    </label>
    <small>{mode === 'space' ? label('导入整个空间。', 'Imports the entire space. ') : label('导入正文和全部可访问的下级节点。', 'Imports text and accessible descendants. ')}
      {label('请先配置飞书技能并授权应用读取。后端运行时每 15 分钟同步，源端更新会覆盖对应本地副本。', 'Configure the Feishu skill and grant read access. Sync runs every 15 minutes while the backend is running and overwrites local copies.')}</small>
  </>;
}

export function AddKnowledgeFiles({ token, target, disabled, onBusy, onSaved, sourceKind, onImported }: {
  onImported?: () => Promise<void>; sourceKind?: string | null; token: string; target: string; disabled: boolean; onBusy: (value: boolean) => void; onSaved?: () => Promise<void>;
}) {
  const { lang } = useLang();
  const label: Label = (zh, en) => lang === 'zh' ? zh : en;
  const request = useKnowledgeRequest(token);
  const [files, setFiles] = useState<File[]>([]);
  const [progress, setProgress] = useState('');
  const [notice, setNotice] = useState('');

  const [projectKind, setProjectKind] = useState<string>();
  const kind = sourceKind === undefined ? projectKind : sourceKind;
  const [mode, setMode] = useState<Mode | 'create'>('local');
  const [input, setInput] = useState('');
  const options = {
    local: label('本地上传', 'Local files'),
    document: label('飞书文档', 'Feishu document'),
    space: label('飞书知识库', 'Feishu wiki'),
    create: label('新建飞书文档', 'New Feishu document'),
  };
  const [title, setTitle] = useState('');
  const [url, setUrl] = useState('');
  useEffect(() => {
    if (sourceKind !== undefined) return;
    const controller = new AbortController();
    request('', { signal: controller.signal }).then(data => {
      setProjectKind(data.items.find((base: Base) => base.name === target)?.source?.kind);
    }).catch(e => { if (!controller.signal.aborted) setNotice(String(e)); });
    return () => controller.abort();
  }, [request, sourceKind, target]);

  async function createDocument() {
    if (disabled || !kind || !title.trim()) return;
    onBusy(true);
    setUrl('');
    setNotice('');
    setProgress(label('正在创建飞书文档…', 'Creating Feishu document…'));
    try {
      const data = await request('', {
        method: 'POST', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ name: target, action: 'create_feishu', input: title.trim() }),
      });
      setUrl(data.url);
      setTitle('');
      setNotice(data.paused ? label('已创建，恢复同步后可在本地查看。', 'Created. Resume sync to see the local copy.')
        : label('已创建，下次同步后可在本地查看。', 'Created. The local copy will appear after the next sync.'));
    } catch (e) {
      setNotice(String(e));
    } finally {
      setProgress('');
      onBusy(false);
    }
  }

  async function importSource() {
    if (disabled || !input.trim() || (mode !== 'document' && mode !== 'space')) return;
    onBusy(true);
    setNotice('');
    setProgress(label('正在核对飞书来源…', 'Checking Feishu source…'));
    try {
      await request('', {
        method: 'POST', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ name: target, action: 'add_' + mode, input: input.trim() }),
      });
      setInput('');
      if (!kind) setProjectKind(mode === 'space' ? 'space' : 'wiki');
      setNotice(label('来源已添加，正在后台导入。', 'Source added. Importing in the background.'));
      await onImported?.();
    } catch (e) {
      setNotice(String(e));
    } finally {
      setProgress('');
      onBusy(false);
    }
  }

  async function submit() {
    if (mode === 'create') return createDocument();
    if (mode !== 'local') return importSource();
    if (disabled || !files.length) return;
    onBusy(true);
    setNotice('');
    try {
      const result = await uploadFiles(request, target, files, setProgress, label);
      setFiles(result.retry);
      setNotice(result.notice);
      if (result.retry.length < files.length) await onSaved?.();
    } finally {
      setProgress('');
      onBusy(false);
    }
  }

  return <form onSubmit={e => { e.preventDefault(); void submit(); }}>
    <fieldset disabled={disabled}>
      <div>
        <b>{label('添加到「' + target + '」', 'Add to “' + target + '”')}</b>
      </div>
      <div className="kb-row">
        {(Object.keys(options) as (keyof typeof options)[]).map(m => (m !== 'create' || kind) &&
          <button type="button" key={m} aria-pressed={mode === m}
            onClick={() => { setMode(m); setNotice(''); setUrl(''); }}>
            {options[m]}
          </button>)}
      </div>
      {mode === 'document' || mode === 'space' ? <>
        <FeishuInput mode={mode} input={input} setInput={setInput} />
        <small>{label('已添加的文档和已包含的子文档无需重复添加。', 'Documents and descendants already included cannot be added twice.')}</small>
        <button className="kb-primary" disabled={!input.trim()}>{label('添加并导入', 'Add and import')}</button>
      </> : mode === 'create' ? <>
        <small>{['resolve', 'space'].includes(kind || '')
          ? label('位置：原飞书知识库根目录', 'Location: linked Feishu wiki root')
          : label('位置：原飞书文档下的子文档', 'Location: child of the linked Feishu document')}</small>
        <label>{label('文档标题', 'Document title')}
          <input required maxLength={200} value={title} onChange={e => setTitle(e.target.value)} />
        </label>
        <button className="kb-primary" disabled={!title.trim()}>{label('在飞书中创建', 'Create in Feishu')}</button>
      </> : <>
        <small>{label('保留文件夹结构，同一路径的同名文件不会被覆盖。', 'Folder structure is preserved. Existing files are never overwritten.')}</small>
        <FilePicker files={files} onSelect={list => {
          const next = Array.from(list ?? []);
          setFiles(old => [...old, ...next]);
          setNotice('');
        }} onClear={() => setFiles([])} />
        <button className="kb-primary" disabled={!files.length}>{label('开始上传', 'Upload')}</button>
      </>}
    </fieldset>
    {url && <a href={url} target="_blank" rel="noopener noreferrer" style={{ color: '#79baff' }}>{label('打开飞书文档', 'Open in Feishu')}</a>}
    {(progress || notice) && <pre role="status">{progress || notice}</pre>}
  </form>;
}

export default function KnowledgeBases({ token, onDeleted }: { token: string; onDeleted?: (name: string) => void }) {
  const { lang } = useLang();
  const label = (zh: string, en: string) => lang === 'zh' ? zh : en;
  const [items, setItems] = useState<Base[]>([]);
  const [adding, setAdding] = useState<string | null>(null);
  const [uploading, setUploading] = useState(false);
  const [deleting, setDeleting] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [open, setOpen] = useState(false);
  const [mode, setMode] = useState<Mode>('local');
  const [name, setName] = useState('');
  const [input, setInput] = useState('');
  const [files, setFiles] = useState<File[]>([]);
  const [progress, setProgress] = useState('');
  const [notice, setNotice] = useState('');
  const [loadError, setLoadError] = useState('');
  const version = useRef(0);
  const request = useKnowledgeRequest(token);
  const reload = useCallback(async () => {
    const seq = ++version.current;
    try {
      const data = await request();
      if (seq !== version.current) return;
      setItems(data.items);
      setBusy(data.busy);
      setLoadError('');
    } catch (e) {
      if (seq === version.current) setLoadError(String(e));
    }
  }, [request]);
  useEffect(() => {
    const initial = window.setTimeout(reload, 0);
    const timer = window.setInterval(reload, busy ? 2000 : 30000);
    return () => { window.clearTimeout(initial); window.clearInterval(timer); };
  }, [busy, reload]);

  function select(list: FileList | null) {
    if (!list?.length) return;
    const next = Array.from(list);
    setFiles(old => [...old, ...next]);
    if (!name) setName(pathOf(next[0]).split('/')[0].replace(/\.[^.]+$/, ''));
  }
  const locked = !!progress || busy || uploading;
  async function run(action: string, target: string) {
    setNotice('');
    setProgress(label('处理中…', 'Working…'));
    try {
      if (action === 'local') {
        const { retry, notice } = await uploadFiles(request, target, files, setProgress, label);
        setNotice(notice);
        setFiles(retry);
        if (retry.length) return;
      } else {
        const data = await request('', {
          method: 'POST', headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ name: target, action, input: input.trim() }),
        });
        if (data.started) setBusy(true);
        if (action === 'delete') {
          setDeleting(null);
          setItems(old => old.filter(item => item.name !== target));
          setNotice(label('已删除知识库「' + target + '」', 'Deleted “' + target + '”'));
          onDeleted?.(target);
        }
      }
      if (action === mode) {
        setOpen(false);
        setName('');
        setInput('');
        setFiles([]);
      }
    } catch (e) {
      setNotice(String(e));
    } finally {
      await reload();
      setProgress('');
    }
  }
  const modes = {
    local: label('本地上传', 'Local files'),
    document: label('飞书文档', 'Feishu document'),
    space: label('飞书知识库', 'Feishu wiki'),
  };
  return <section className="kb">
    <div className="kb-row">
      <strong>{label('知识库', 'Knowledge bases')} · {items.length}</strong>
      <button className="kb-primary" disabled={!!progress || uploading} aria-expanded={open}
        onClick={() => { setOpen(!open); setAdding(null); setDeleting(null); setNotice(''); }}>
        {open ? label('收起', 'Close') : label('＋ 添加知识库', '+ Add knowledge base')}
      </button>
    </div>
    <small>{label('文件保存在「本地文档 / 知识库」，建立索引后可在对话中检索。', 'Indexed files in Documents / 知识库 are searchable in chat.')}</small>
    {open && <form onSubmit={e => { e.preventDefault(); void run(mode, name.trim()); }}>
      <fieldset disabled={locked}>
        <div className="kb-row">
          {(Object.keys(modes) as Mode[]).map(m => <button key={m} type="button"
            aria-pressed={mode === m} onClick={() => { setMode(m); setNotice(''); }}>{modes[m]}</button>)}
        </div>
        <label>{label('知识库名称', 'Name')}
          <input required value={name} maxLength={64} onChange={e => setName(e.target.value)} />
        </label>
        {mode === 'local' ? (
          <FilePicker files={files} onSelect={select} onClear={() => setFiles([])} />
        ) : <>
          <FeishuInput mode={mode} input={input} setInput={setInput} />
        </>}
        <button className="kb-primary" disabled={!name.trim() || (mode === 'local' ? !files.length : !input.trim())}>
          {mode === 'local' ? label('开始上传', 'Upload') : label('导入并开启同步', 'Import and sync')}
        </button>
      </fieldset>
    </form>}
    <div role="status">{progress || (busy && label('正在同步知识库…', 'Syncing…'))}</div>
    {loadError && <div role="alert">{loadError}</div>}
    {notice && <pre role="status">{notice}</pre>}
    {items.map(({ name: title, source }) => <div className="kb-item" key={title}>
      <div className="kb-row">
        <b>{title}</b>
        <small>{!source ? modes.local : ['resolve','space'].includes(source.kind) ? modes.space : modes.document}
          {source && source.count > 1 && label(' · 共 ' + source.count + ' 个来源', ' · ' + source.count + ' sources')}
        </small>
        <button type="button" disabled={locked} aria-expanded={adding === title}
          onClick={() => { setOpen(false); setDeleting(null); setNotice(''); setAdding(adding === title ? null : title); }}>
          {adding === title ? label('收起', 'Close') : label('添加', 'Add')}
        </button>
        {source && <>
          <button disabled={locked} onClick={() => void run('sync', title)}>{label('立即同步', 'Sync now')}</button>
          <button disabled={locked} onClick={() => void run(source.paused ? 'resume' : 'pause', title)}>
            {source.paused ? label('恢复同步', 'Resume') : label('暂停同步', 'Pause')}
          </button>
        </>}
        <button type="button" className="kb-delete" disabled={locked} aria-expanded={deleting === title}
          onClick={() => { setNotice(''); setAdding(null); setDeleting(deleting === title ? null : title); }}>
          {label('删除', 'Delete')}
        </button>
      </div>
      {adding === title && <AddKnowledgeFiles token={token} target={title} sourceKind={source?.kind ?? null} onImported={reload} disabled={locked} onBusy={setUploading} />}
      {deleting === title && <div className="kb-confirm" role="group" aria-label={label('删除知识库', 'Delete knowledge base')}>
        <b>{label('确认删除知识库「' + title + '」？', 'Delete “' + title + '”?')}</b>
        <p>{label('将永久删除库内全部本地文档、索引和待确认的修改，并解除所有项目关联。此操作无法撤销。',
          'This permanently deletes all local documents, indexes and pending changes in this library and unlinks it from all projects. This cannot be undone.')}</p>
        <p>{source ? label('同步将停止，飞书原文不会删除。', 'Sync will stop. Feishu originals will remain intact.')
          : label('上传前的原始文件不会删除。', 'The original files you uploaded will remain intact.')}</p>
        <div className="kb-row">
          <button type="button" disabled={!!progress} onClick={() => setDeleting(null)}>{label('取消', 'Cancel')}</button>
          <button type="button" className="kb-danger" disabled={locked} onClick={() => void run('delete', title)}>{label('确认删除', 'Confirm deletion')}</button>
        </div>
      </div>}
      {source && <small>
        {source.paused ? label('已暂停', 'Paused') : label('每 15 分钟同步', 'Every 15 min')}
        {source.last && ' · ' + new Date(source.last * 1000).toLocaleString()}
      </small>}
      {source?.message && <pre>{source.message}</pre>}
    </div>)}
  </section>;
}
