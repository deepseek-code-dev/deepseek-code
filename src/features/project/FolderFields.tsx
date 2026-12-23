import { useEffect, useState } from 'react';
import { useI18n } from '../../hooks/useI18n';
import { Folder, FolderPlus, Server, X } from 'lucide-react';
import { hasNativeDesktop } from '../../services/bridgeConnection';
import { getRemoteFolders } from '../../api/remoteFolders';
import FolderPicker from './FolderPicker';
import RemoteFolderPicker from './RemoteFolderPicker';

/** The local directory that stands for a remote folder. */
const standsForRemote = (path: string) => /[\\/]remote[\\/][0-9a-f]{16}[\\/]/.test(path);

export default function FolderFields({ folders, onChange, disabled = false, compact = false }: {
  folders: string[]; onChange: (paths: string[]) => void; disabled?: boolean; compact?: boolean;
}) {
  const { t } = useI18n();
  const [path, setPath] = useState('');
  const [error, setError] = useState('');
  const [adding, setAdding] = useState(false);
  const [picking, setPicking] = useState(false);
  const [remote, setRemote] = useState(false);
  const [labels, setLabels] = useState<Record<string, string>>({});
  const unnamed = folders.some(folder => standsForRemote(folder) && !labels[folder]);
  useEffect(() => {
    if (!unnamed) return;
    let current = true;
    getRemoteFolders()
      .then(known => { if (current) setLabels(labels => ({ ...known.folders, ...labels })); })
      .catch(() => { /* The local path is shown instead. */ });
    return () => { current = false; };
  }, [unnamed]);
  const add = (paths: string[]) => {
    onChange([...new Set([...folders, ...paths.map(p => p.trim()).filter(Boolean)])]);
    setPath('');
    setError('');
  };
  const browse = async () => {
    // Browsers and the mobile app browse the engine's machine through the server.
    if (!hasNativeDesktop()) { setPicking(true); return; }
    try {
      const { open } = await import('@tauri-apps/plugin-dialog');
      const selected = await open({ directory: true, multiple: true, title: t('projectDialogs.addSourceFolders') });
      if (selected) add(Array.isArray(selected) ? selected : [selected]);
    } catch (error) { setError(String(error)); }
  };
  return <div className="space-y-3">
    <label className="block text-sm font-medium text-deepseek-text">{t('projectDialogs.sourceFolders')}</label>
    <div className="rounded-xl border border-deepseek-border bg-deepseek-input p-3 space-y-2">
      {folders.map(folder => <div key={folder} className="flex items-center gap-2 text-sm text-deepseek-text">
        <Folder size={15} className="shrink-0" />
        <span title={labels[folder] || folder} className="flex-1 min-w-0 truncate">{labels[folder] || (compact ? folder.split(/[\\/]/).filter(Boolean).pop() || folder : folder)}</span>
        <button type="button" disabled={disabled} aria-label={t('projectDialogs.removeFolder', { path: folder })} onClick={() => onChange(folders.filter(p => p !== folder))} className="p-1 rounded hover:bg-deepseek-hover disabled:opacity-40"><X size={14} /></button>
      </div>)}
      {!folders.length && <p className="py-3 text-center text-sm text-deepseek-textSecondary">{t('projectDialogs.needFolder')}</p>}
      {compact ? <button type="button" disabled={disabled} onClick={browse} className="flex w-full items-center gap-2 border-t border-deepseek-border pt-3 text-sm text-deepseek-text"><FolderPlus size={15} /> {t('projectDialogs.addFolder')}</button> : <button type="button" disabled={disabled} onClick={browse} className="mx-auto flex items-center gap-2 rounded-lg bg-deepseek-hover px-3 py-1.5 text-sm text-deepseek-text"><FolderPlus size={15} /> {t('projectDialogs.browseFolders')}</button>}
      <button type="button" disabled={disabled} onClick={() => setRemote(true)} className={compact ? 'flex w-full items-center gap-2 pt-2 text-sm text-deepseek-text' : 'mx-auto flex items-center gap-2 rounded-lg bg-deepseek-hover px-3 py-1.5 text-sm text-deepseek-text'}><Server size={15} /> {t('remoteFolder.add')}</button>
      {(!compact || adding) && <div className="flex gap-2 pt-2">
        <input aria-label={t('projectDialogs.folderPath')} placeholder={t('projectDialogs.absolutePath')} value={path} disabled={disabled} onChange={e => setPath(e.target.value)} onKeyDown={e => { if (e.key === 'Enter') { e.preventDefault(); if (path.trim()) add([path]); } }} className="min-w-0 flex-1 rounded-lg border border-deepseek-border bg-transparent px-3 py-2 text-sm text-deepseek-text outline-none focus:border-blue-500" />
        <button type="button" disabled={disabled || !path.trim()} onClick={() => add([path])} className="rounded-lg bg-deepseek-hover px-3 text-sm text-deepseek-text disabled:opacity-40">{t('projectDialogs.add')}</button>
      </div>}
    </div>
    {error && <p role="alert" className="text-sm text-red-500">{error}</p>}
    <FolderPicker isOpen={picking} onClose={() => setPicking(false)} onSelect={selected => add([selected])} initialPath={folders.filter(folder => !standsForRemote(folder)).pop()} />
    <RemoteFolderPicker isOpen={remote} onClose={() => setRemote(false)} onOpened={opened => {
      setLabels(labels => ({ ...labels, [opened.path]: opened.label }));
      add([opened.path]);
    }} />
  </div>;
}
