import { useState } from 'react';
import { createPortal } from 'react-dom';
import { useI18n } from '../../hooks/useI18n';
import { X } from 'lucide-react';
import { createProject, Project } from '../../api';
import { hasNativeDesktop } from '../../services/bridgeConnection';
import FolderFields from './FolderFields';
import TrustProjectDialog from './TrustProjectDialog';

export default function CreateProjectDialog({ onCreated, onClose }: {
  onCreated: (project: Project) => void | Promise<void>; onClose: () => void;
}) {
  const { t } = useI18n();
  const [name, setName] = useState('');
  const [folders, setFolders] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [created, setCreated] = useState<Project | null>(null);
  // Only Desktop shares its folders with the user; elsewhere the engine makes one.
  const needsFolder = hasNativeDesktop();
  const incomplete = needsFolder && !folders.length;
  const defaultName = folders[0]?.split(/[\\/]/).filter(Boolean).pop() || folders[0] || '';
  const projectName = name.trim() || defaultName;
  const create = async () => {
    if (!projectName || incomplete || busy) return;
    setBusy(true); setError('');
    try {
      const project = await createProject(projectName, '', folders);
      window.dispatchEvent(new Event('projectsChanged'));
      if (project.folders.length && project.folders.every(folder => folder.trusted)) { await onCreated(project); onClose(); }
      else setCreated(project);
    } catch (error) { setError(error instanceof Error ? error.message : String(error)); }
    finally { setBusy(false); }
  };
  if (created) return <TrustProjectDialog project={created} onClose={onClose} onTrusted={onCreated} />;
  // The page may scroll or be offset; the dialog covers the whole window.
  return createPortal(<div className="fixed inset-0 z-[220] flex items-center justify-center bg-[var(--bg-overlay)] p-4" onKeyDown={e => { if (e.key === 'Escape' && !busy) { e.stopPropagation(); onClose(); } }}>
    <form role="dialog" aria-modal="true" aria-labelledby="create-project-title" onSubmit={e => { e.preventDefault(); create(); }} className="w-[520px] max-w-full max-h-[85vh] overflow-y-auto rounded-2xl border border-deepseek-border bg-deepseek-input p-6 shadow-elev-xl">
      <div className="flex items-center justify-between mb-4">
        <h2 id="create-project-title" className="text-[17px] font-semibold tracking-[-0.01em] text-deepseek-text">{t('sidebar.createProject')}</h2>
        <button type="button" disabled={busy} aria-label={t('projectDialogs.closeCreate')} onClick={onClose} className="btn-icon -mr-1.5"><X size={18} /></button>
      </div>
      <input autoFocus aria-label={t('projectDialogs.name')} placeholder={defaultName || t('projectDialogs.name')} value={name} disabled={busy} onChange={e => setName(e.target.value)} className="field-control mb-5" />
      {needsFolder && <FolderFields folders={folders} onChange={setFolders} disabled={busy} />}
      {error && <p role="alert" className="mt-3 text-[13px] text-danger">{error}</p>}
      <div className="flex justify-end gap-2 mt-6">
        <button type="button" disabled={busy} onClick={onClose} className="btn btn-secondary">{t('common.cancel')}</button>
        <button type="submit" disabled={busy || !projectName || incomplete} className="btn btn-primary">{busy ? t('projectDialogs.creating') : t('sidebar.createProject')}</button>
      </div>
    </form>
  </div>, document.body);
}
