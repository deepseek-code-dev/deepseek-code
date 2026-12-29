import { useEffect, useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { ArrowUp, Asterisk, Download, FileCode2, Folder, Plus, Settings2, Square, X } from 'lucide-react';
import { action, maxBytes, safeUrl, type Action, type Provider, type Reply } from './agent';
import { workspace, type Workspace } from './storage';
import './web.css';

const chinese = navigator.language.startsWith('zh');
document.documentElement.lang = chinese ? 'zh' : 'en';
const t = (en: string, zh: string) => chinese ? zh : en;
const settings = t('Connection', '连接设置');
const files = t('Files', '文件');

function App() {
  const [data, setData] = useState<Workspace>();
  const [provider, setProvider] = useState<Provider>();
  const [draft, setDraft] = useState('');
  const [busy, setBusy] = useState(false);
  const [saving, setSaving] = useState(false);
  const [pending, setPending] = useState<Action>();
  const [error, setError] = useState('');
  const [panel, setPanel] = useState('');
  const dialog = useRef<HTMLDialogElement>(null);
  const end = useRef<HTMLDivElement>(null);
  const worker = useRef<Worker | null>(null);
  const latest = useRef<Workspace>(undefined);

  function update(value: Workspace) { latest.current = value; setData(value); }
  useEffect(() => {
    workspace().then(update, e => setError(String(e)));
    return () => worker.current?.terminate();
  }, []);
  useEffect(() => { end.current?.scrollIntoView(); }, [data, busy, pending]);
  useEffect(() => { if (panel) dialog.current?.showModal(); }, [panel]);

  function stop() {
    worker.current?.terminate(); worker.current = null;
    setBusy(false); setPending(undefined);
  }
  function fail(e: unknown) { stop(); setError(String(e)); }
  async function save(value: Workspace) {
    setSaving(true);
    try { update(await workspace(value)); }
    finally { setSaving(false); }
  }
  function send() {
    if (!data || busy || saving || !draft.trim()) return;
    if (!provider) { setPanel(settings); return; }
    const messages = [...data.messages, { role: 'user' as const, content: draft.trim() }];
    setError(''); setBusy(true);
    try {
      const turn = new Worker(new URL('./worker.ts', import.meta.url), { type: 'module' });
      worker.current = turn;
      turn.onerror = e => { if (turn === worker.current) fail(e.message || 'Worker failed'); };
      turn.onmessage = ({ data: reply }: MessageEvent<Reply>) => {
        if (turn !== worker.current) return;
        if (reply.type === 'approval') { setPending(reply.action); return; }
        if (reply.type === 'error') { fail(reply.text); return; }
        stop();
        save({ ...latest.current!, messages: [...messages, { role: 'assistant', content: reply.text }] })
          .then(() => setDraft(''), fail);
      };
      turn.postMessage({ provider, messages });
    } catch (e) { fail(e); }
  }
  async function decide(allow: boolean) {
    const turn = worker.current;
    if (!pending || !data || !turn || saving) return;
    setPending(undefined);
    if (!allow) { turn.postMessage('Denied by user'); return; }
    if (pending.name === 'read_file') {
      turn.postMessage(data.files.get(pending.path) ?? 'File not found'); return;
    }
    try {
      await save({ ...data, files: new Map(data.files).set(pending.path, pending.content) });
      if (turn === worker.current) turn.postMessage('Saved');
    } catch (e) { fail(e); }
  }
  async function importFile(file: File) {
    if (!data || busy || saving) return;
    setError(''); setSaving(true);
    try {
      if (file.size > maxBytes) throw new Error('Maximum 256 KiB');
      const content = new TextDecoder('utf-8', { fatal: true }).decode(await file.arrayBuffer());
      action('write_file', JSON.stringify({ path: file.name, content }));
      if (data.files.has(file.name)) throw new Error(t('File already exists', '文件已存在'));
      await save({ ...data, files: new Map(data.files).set(file.name, content) });
    } catch (e) { fail(e); }
    finally { setSaving(false); }
  }
  const locked = busy || saving || !data;
  const problem = error && <p role="alert">{error}</p>;
  return <>
    <header>
      <Asterisk className="mark" strokeWidth={3} /><strong>DeepSeek Code</strong><small>Web</small>
      <button disabled={saving} onClick={() => setPanel(files)}><Folder />{files} · {data?.files.size ?? 0}</button>
      <button aria-label={settings} disabled={busy} onClick={() => setPanel(settings)}><Settings2 /></button>
    </header>
    <main>
      {!data?.messages.length && !busy && <section className="intro">
        <small>WebAssembly / {t('Browser workspace', '浏览器工作区')}</small>
        <h1>{t('What are we building today?', '今天想做点什么？')}</h1>
        <p>{t('Files stay in this browser. Each turn sends the chat and any reads you approve to your model.', '文件保存在浏览器。每次发送会把对话和经你批准读取的文件交给模型。')}</p>
        <button onClick={() => setPanel(files)}><FileCode2 />{t('Import a text file', '导入文本文件')}</button>
      </section>}
      {data?.messages.map((message, i) => <article key={i} className={message.role}>{message.content}</article>)}
      {busy && <><article className="user">{draft}</article><p role="status">{pending ? t('Approval needed', '需要授权') : t('Working…', '处理中…')}</p></>}
      {pending && <section className="approval">
        <strong>{pending.name === 'read_file' ? t('Send file to model', '发送文件至模型') : data?.files.has(pending.path) ? t('Replace file', '覆盖文件') : t('Create file', '创建文件')} · {pending.path}</strong>
        <p>{new URL(provider!.endpoint).host}</p>
        <pre>{pending.name === 'write_file' ? pending.content : data?.files.get(pending.path) ?? 'File not found'}</pre>
        <button disabled={saving} onClick={() => decide(false)}>{t('Deny', '拒绝')}</button>
        <button disabled={saving} className="primary" onClick={() => decide(true)}>{t('Allow once', '仅允许一次')}</button>
      </section>}
      {!panel && problem}<div ref={end} />
    </main>
    <footer>
      <textarea rows={2} disabled={locked} placeholder={t('Ask about a file by name…', '输入文件名和你的问题…')} value={draft}
        onChange={e => setDraft(e.target.value)} onKeyDown={e => {
          if ((e.metaKey || e.ctrlKey) && e.key === 'Enter' && !e.nativeEvent.isComposing) send();
        }} />
      <div className="row">
        <button disabled={locked} onClick={() => setPanel(settings)}><Settings2 /><span>{provider?.model || t('Connect a model', '连接模型')}</span></button>
        {busy ? <button className="primary" aria-label={t('Stop', '停止')} onClick={stop}><Square /></button>
          : <button className="primary" aria-label={t('Send', '发送')} disabled={!draft.trim() || locked} onClick={send}><ArrowUp /></button>}
      </div>
    </footer>
    <dialog ref={dialog} onClose={() => setPanel('')}>
      <div className="row"><strong>{panel}</strong><button aria-label={t('Close', '关闭')} onClick={() => dialog.current?.close()}><X /></button></div>
      {panel === settings && <>
        <form onSubmit={e => {
          e.preventDefault(); const form = new FormData(e.currentTarget);
          try {
            const endpoint = safeUrl(String(form.get('endpoint')));
            const model = String(form.get('model')).trim();
            if (!model) throw new Error('Missing model');
            setProvider({ endpoint, model, key: String(form.get('key')).trim() });
            setError(''); dialog.current?.close();
          } catch (e) { setError(String(e)); }
        }}>
          <p>{t('OpenAI-compatible, CORS enabled. Key stays in memory until reload.', '使用允许跨域的 OpenAI 兼容接口。密钥只留在内存，刷新即清除。')}</p>
          <label>Chat Completions URL<input name="endpoint" type="url" required placeholder="https://…/v1/chat/completions" defaultValue={provider?.endpoint} onChange={e => { e.currentTarget.form!.querySelector<HTMLInputElement>('[name=key]')!.value = ''; }} /></label>
          <label>{t('Model', '模型')}<input name="model" required defaultValue={provider?.model} /></label>
          <label>API Key<input name="key" type="password" autoComplete="off" defaultValue={provider?.key} /></label>
          <button className="primary">{t('Use model', '使用模型')}</button>
        </form>
        <form onSubmit={e => {
          e.preventDefault();
          try { location.assign(safeUrl(String(new FormData(e.currentTarget).get('server')))); }
          catch (e) { setError(String(e)); }
        }}>
          <label>{t('Or leave this workspace for dc-server', '或离开本地工作区，前往 dc-server')}<input type="url" name="server" required placeholder="https://…" /></label>
          <button>{t('Open server', '打开服务器')}</button>
        </form>
        {!!data?.messages.length && <button disabled={locked} onClick={() => {
          if (confirm(t('Clear this chat? Files will remain.', '清空对话？保留文件。'))) save({ ...data, messages: [] }).catch(fail);
        }}>{t('Clear chat', '清空对话')}</button>}
      </>}
      {panel === files && <>
        <p>{t('UTF-8 text · 256 KiB per file. Import copies the file, never edits the original.', 'UTF-8 文本 · 每个文件最多 256 KiB。只导入副本，不修改原件。')}</p>
        <label><Plus />{t('Import', '导入')}<input type="file" disabled={locked} onChange={e => {
          const file = e.target.files?.[0]; e.target.value = ''; if (file) void importFile(file);
        }} /></label>
        {data && Array.from(data.files, ([name, text]) => <details key={name}>
          <summary>{name}</summary><pre>{text}</pre>
          <button onClick={() => {
            const a = document.createElement('a'); a.download = name.split('/').pop()!;
            a.href = URL.createObjectURL(new Blob([text], { type: 'text/plain' })); a.click();
            setTimeout(() => URL.revokeObjectURL(a.href), 1000);
          }}><Download />{t('Download', '下载')}</button>
          <button disabled={locked} onClick={() => {
            if (!confirm(`${t('Delete', '删除')} ${name}?`)) return;
            const files = new Map(data.files); files.delete(name); save({ ...data, files }).catch(fail);
          }}>{t('Delete', '删除')}</button>
        </details>)}
      </>}
      {panel && problem}
    </dialog>
  </>;
}

createRoot(document.getElementById('root')!).render(<App />);
