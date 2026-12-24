import { useEffect, useState } from 'react';
import { listImChannels, type ImChannelStatus } from '../api/im';
import { useI18n } from '../hooks/useI18n';
import { PlatformIcon } from './BrandIcons';

/** Every channel the app can talk through, with the accounts saved by the app or by `dcl im login`. */
export function ImChannelList() {
  const { t } = useI18n();
  const [data, setData] = useState<Awaited<ReturnType<typeof listImChannels>> | null>(null);
  const [error, setError] = useState('');
  useEffect(() => {
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const load = async () => {
      try {
        const value = await listImChannels();
        if (!cancelled) { setData(value); setError(''); }
      } catch (e) {
        if (!cancelled) setError(e instanceof Error ? e.message : String(e));
      }
      if (!cancelled) timer = setTimeout(load, 5000);
    };
    void load();
    return () => { cancelled = true; clearTimeout(timer); };
  }, []);

  const describe = (channel: ImChannelStatus) => {
    const accounts = channel.accounts ?? [];
    const names = accounts.map(account => account.display_name || account.account_id).join(', ');
    const { state } = channel;
    if (channel.connected) return { tone: 'bg-green-500', text: names ? t('imIntegration.connectedAccount', { name: names }) : t('customize.connected') };
    if (state.state === 'token_expired' || state.state === 'error') return { tone: 'bg-red-500', text: `${t('imIntegration.connectionError')}: ${state.message}` };
    if (state.state === 'connecting') return { tone: 'bg-amber-500', text: t('imIntegration.connecting') };
    if (accounts.length) return { tone: 'bg-amber-500', text: `${names} (${t('imIntegration.saved')})` };
    return { tone: 'bg-deepseek-border', text: t('imIntegration.notSetUp', { command: `dcl im login ${channel.channel_id}` }) };
  };

  return <section aria-label={t('imIntegration.channels')} className="space-y-2">
    <h3 className="text-[13px] font-semibold text-deepseek-text">{t('imIntegration.channels')}</h3>
    {error && <p role="alert" className="alert-danger">{t('imIntegration.channelsFailed', { message: error })}</p>}
    {data?.service_running && <p className="text-[12px] text-deepseek-textSecondary">{t('imIntegration.service', { command: 'dcl im run' })}</p>}
    {data && <ul className="surface-card divide-y divide-deepseek-border overflow-hidden">
      {data.channels.map(channel => {
        const { tone, text } = describe(channel);
        return <li key={channel.channel_id} className="flex items-center gap-3 px-4 py-2.5">
          <PlatformIcon platform={channel.channel_id} size={24} />
          <div className="min-w-0 flex-1">
            <div className="text-[13px] font-medium text-deepseek-text">{channel.display_name}</div>
            <div className="flex items-center gap-1.5 text-[12px] text-deepseek-textSecondary">
              <span className={`h-1.5 w-1.5 shrink-0 rounded-full ${tone}`} /><span className="min-w-0 break-words">{text}</span>
            </div>
          </div>
        </li>;
      })}
    </ul>}
  </section>;
}
