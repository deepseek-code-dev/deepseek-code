import { useEffect, useState } from 'react';
import { getProviders, type Provider } from '../api';
import { useI18n } from '../hooks/useI18n';
import { formatTokenLimit } from '../utils/modelConfig';
import { protocolName } from '../utils/providerProtocol';
import { useGeneralSettingsStore } from '../stores/useGeneralSettingsStore';
import ModeModelDefaults from './ModeModelDefaults';

/** The default model of each Home mode, and the enabled models of all providers. */
export default function ModelSettings({ onOpen }: { onOpen: (target: { providerId: string; modelId: string }) => void }) {
  const { t } = useI18n();
  const [providers, setProviders] = useState<Provider[] | null>(null);
  const showHome = useGeneralSettingsStore(state => state.showHome);
  const [error, setError] = useState('');
  const [search, setSearch] = useState('');
  useEffect(() => { getProviders().then(setProviders).catch(e => setError(e.message)); }, []);
  const models = (providers ?? []).filter(p => p.enabled)
    .flatMap(provider => provider.models.filter(m => m.enabled !== false).map(model => ({ provider, model })))
    .filter(({ provider, model }) => `${provider.name} ${model.id} ${model.name}`.toLowerCase().includes(search.trim().toLowerCase()));
  return <>
    {error && <div role="alert" className="alert-danger mb-4">{error}</div>}
    {showHome && <ModeModelDefaults providers={providers ?? []} />}
    <input aria-label={t('providerSettings.selectorSearch')} placeholder={t('providerSettings.selectorSearch')} className="field-control mb-3" value={search} onChange={e => setSearch(e.target.value)} />
    {providers && !models.length && <p className="text-[13px] text-deepseek-textSecondary">{t(search ? 'search.noResults' : 'providerSettings.selectorEmpty')}</p>}
    <ul className="space-y-1">
      {models.map(({ provider, model }) => <li key={`${provider.id}::${model.id}`} className="[contain-intrinsic-size:auto_52px] [content-visibility:auto]">
        <button type="button" onClick={() => onOpen({ providerId: provider.id, modelId: model.id })} className="w-full rounded-lg px-2.5 py-2 text-left hover:bg-deepseek-hover">
          <span className="block truncate text-[13px]">{provider.name} · {model.name}</span>
          <span className="block truncate text-[11px] text-deepseek-textSecondary">{[model.id, protocolName(model.api || provider.protocol || ''), formatTokenLimit(model.contextWindow)].filter(Boolean).join(' · ')}</span>
        </button>
      </li>)}
    </ul>
  </>;
}
