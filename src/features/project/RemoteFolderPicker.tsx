import { useCallback, useEffect, useRef, useState } from 'react';
import { Loader2 } from 'lucide-react';
import Modal from '../../components/ui/Modal';
import { useI18n } from '../../hooks/useI18n';
import type { DirectoryListing } from '../../api/directories';
import { getRemoteFolders, listRemoteDirectories, openRemoteFolder } from '../../api/remoteFolders';
import { describeError } from '../../utils/networkError';
import FolderPicker from './FolderPicker';

/** Chooses a folder on an SSH host: the host, its key on the first login, then the folder. */
export default function RemoteFolderPicker({ isOpen, onClose, onOpened }: {
  isOpen: boolean;
  onClose: () => void;
  onOpened: (folder: { path: string; label: string }) => void;
}) {
  const { t } = useI18n();
  const [hosts, setHosts] = useState<string[]>([]);
  const [host, setHost] = useState('');
  const [key, setKey] = useState('');
  const [first, setFirst] = useState<DirectoryListing | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const opening = useRef(false);
  const input = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (!isOpen) return;
    setKey(''); setFirst(null); setError('');
    // The dialog takes the focus when it opens; typing belongs in the field.
    input.current?.focus();
    getRemoteFolders().then(known => setHosts(known.hosts)).catch(failure => setError(describeError(failure)));
  }, [isOpen]);

  const target = host.trim();
  const connect = async (accept: boolean) => {
    if (!target || busy) return;
    setBusy(true); setError('');
    try {
      const answer = await listRemoteDirectories(target, undefined, false, accept);
      if ('unknown_key' in answer) setKey(answer.unknown_key);
      else { setKey(''); setFirst(answer); }
    } catch (failure) {
      setError(describeError(failure));
    } finally {
      setBusy(false);
    }
  };

  const list = useCallback(async (path?: string, hidden?: boolean) => {
    const answer = await listRemoteDirectories(target, path, hidden);
    if ('unknown_key' in answer) throw new Error(answer.unknown_key);
    return answer;
  }, [target]);

  const open = async (path: string) => {
    opening.current = true;
    setFirst(null); setBusy(true); setError('');
    try {
      onOpened(await openRemoteFolder(target, path));
      onClose();
    } catch (failure) {
      setError(describeError(failure));
    } finally {
      opening.current = false;
      setBusy(false);
    }
  };

  if (first) return <FolderPicker isOpen={isOpen} list={list} initialPath={first.path} onSelect={path => void open(path)} onClose={() => { if (!opening.current) onClose(); }} />;
  return (
    <Modal isOpen={isOpen} onClose={onClose} title={t('remoteFolder.title')} size="md" className="max-w-[94vw]" layerClassName="z-[300]">
      <form className="flex flex-col gap-3 text-sm text-deepseek-text" onSubmit={event => { event.preventDefault(); event.stopPropagation(); void connect(!!key); }}>
        <p className="text-deepseek-textSecondary">{t('remoteFolder.hint')}</p>
        <input
          ref={input}
          list="remote-folder-hosts"
          aria-label={t('remoteFolder.host')}
          placeholder={t('remoteFolder.host')}
          value={host}
          disabled={busy}
          onChange={event => { setHost(event.target.value); setKey(''); }}
          className="rounded-lg border border-deepseek-border bg-transparent px-3 py-2 outline-none focus:border-blue-500"
        />
        <datalist id="remote-folder-hosts">{hosts.map(name => <option key={name} value={name} />)}</datalist>
        {key && <div className="rounded-lg border border-deepseek-border p-3">
          <p className="mb-2">{t('remoteFolder.unknownKey')}</p>
          <pre className="whitespace-pre-wrap break-all text-xs">{key}</pre>
        </div>}
        {error && <p role="alert" className="whitespace-pre-wrap text-red-500">{error}</p>}
        <button type="submit" disabled={busy || !target} className="flex items-center gap-2 self-end rounded-lg bg-deepseek-accent px-4 py-2 text-white disabled:opacity-40">
          {busy && <Loader2 size={14} className="animate-spin" />}
          {busy ? t('remoteFolder.connecting') : key ? t('remoteFolder.acceptKey') : t('remoteFolder.connect')}
        </button>
      </form>
    </Modal>
  );
}
