import { useState } from 'react';
import { createPortal } from 'react-dom';
import { useI18n } from '../../hooks/useI18n';
import { X } from 'lucide-react';
import { Project, trustProjectFolders } from '../../api';
import { useRemoteFolderLabels } from './useRemoteFolderLabels';

export default function TrustProjectDialog({ project, onTrusted, onClose }: {
  project: Project; onTrusted: (project: Project) => void | Promise<void>; onClose: () => void;
}) {
  const { t } = useI18n();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const folders = (project.folders || []).filter(f => !f.trusted);
  const [labels] = useRemoteFolderLabels(folders.map(f => f.path));
  const trust = async () => {
    setBusy(true); setError('');
    try { await onTrusted(await trustProjectFolders(project.id, folders.map(f => f.path))); }
    catch (error) { setError(error instanceof Error ? error.message : String(error)); }
    finally { setBusy(false); }
  };
  // The page may scroll or be offset; the dialog covers the whole window.
  return createPortal(<div className="fixed inset-0 z-[250] flex items-center justify-center bg-[var(--bg-overlay)] p-4" onKeyDown={e => { if (e.key === 'Escape' && !busy) { e.stopPropagation(); onClose(); } }}>
    <div role="dialog" aria-modal="true" aria-labelledby="trust-project-title" className="relative w-[460px] max-w-full rounded-2xl border border-deepseek-border bg-deepseek-input p-6 shadow-elev-xl">
      <button type="button" disabled={busy} aria-label={t('projectDialogs.closeTrust')} onClick={onClose} className="btn-icon absolute right-4 top-4"><X size={16} /></button>
      <h2 id="trust-project-title" className="pr-8 text-[17px] font-semibold tracking-[-0.01em] text-deepseek-text">{t(folders.length === 1 ? 'projectDialogs.trustOneTitle' : 'projectDialogs.trustManyTitle')}</h2>
      <div className="my-4 max-h-40 space-y-1.5 overflow-y-auto rounded-lg bg-deepseek-subtle px-3 py-2.5 font-mono text-[12.5px] text-deepseek-text">{folders.map(f => <p key={f.path} className="break-all">{labels[f.path] || f.path}</p>)}</div>
      <p className="mb-6 text-[13.5px] leading-relaxed text-deepseek-textSecondary">{t('projectDialogs.trustDescription')}</p>
      {error && <p role="alert" className="mb-3 text-[13px] text-danger">{error}</p>}
      <div className="flex justify-end gap-2">
        <button type="button" autoFocus disabled={busy} onClick={onClose} className="btn btn-secondary">{t('common.cancel')}</button>
        <button type="button" disabled={busy || !folders.length} onClick={trust} className="btn btn-primary">{busy ? t('projectDialogs.saving') : t(folders.length === 1 ? 'projectDialogs.trustOne' : 'projectDialogs.trustMany')}</button>
      </div>
    </div>
  </div>, document.body);
}
