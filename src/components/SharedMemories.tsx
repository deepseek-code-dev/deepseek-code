import { useEffect, useState } from 'react';
import { fileMemoryApi, type SharedMemoryGroup } from '../api/fileMemory';
import { useI18n } from '../hooks/useI18n';

/** What every project remembers: the profile, global and deployment memories. */
export function SharedMemories() {
  const { t } = useI18n();
  const [groups, setGroups] = useState<SharedMemoryGroup[] | null>(null);
  const [error, setError] = useState('');
  useEffect(() => {
    let cancelled = false;
    fileMemoryApi.shared().then(value => { if (!cancelled) setGroups(value.groups); })
      .catch(e => { if (!cancelled) setError(String(e?.message || e)); });
    return () => { cancelled = true; };
  }, []);
  const titles = { profile: t('memoryPage.profile'), global: t('memoryPage.global'), deploy: t('memoryPage.deploy') };
  return <>
    <p className="text-[13px] text-deepseek-textSecondary">{t('memoryPage.sharedHint')}</p>
    {error && <p role="alert" className="alert-danger">{error}</p>}
    {groups?.map(group => <section key={group.kind} aria-label={titles[group.kind]} className="space-y-2">
      <h2 className="flex items-baseline gap-2 px-1 text-[14px] font-semibold">{titles[group.kind]}
        <span className="text-[12px] font-normal text-deepseek-textSecondary">{group.enabled ? group.items.length : t('memoryPage.off')}</span></h2>
      {group.error && <p role="alert" className="alert-warning">{group.error}</p>}
      <ul className="surface-card divide-y divide-deepseek-border overflow-hidden">
        {group.items.length === 0 && <li className="px-4 py-4 text-[13px] text-deepseek-textSecondary">{t('memoryPage.empty')}</li>}
        {group.items.map(item => <li key={item.id}><details>
          <summary className="cursor-pointer px-4 py-2.5 hover:bg-deepseek-hover">
            <span className="text-[14px] font-medium">{item.name}</span>
            {item.description && <p className="mt-0.5 line-clamp-2 text-[12px] text-deepseek-textSecondary">{item.description}</p>}
          </summary>
          <pre className="max-h-80 overflow-auto whitespace-pre-wrap break-words px-4 pb-3 font-mono text-[12px] leading-5">{item.content}</pre>
        </details></li>)}
      </ul>
      <p className="break-all px-1 text-[11px] text-deepseek-textTertiary">{group.directory}</p>
    </section>)}
  </>;
}
