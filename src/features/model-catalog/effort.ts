import type { ProviderModel } from '../../api';
import catalog from '../../data/providerCatalog.json';
import { EFFORTS, type Effort, splitModelKey } from '../../utils/modelConfig';

export interface EffortModel extends Pick<ProviderModel, 'reasoning' | 'thinkingLevelMap'> {
  id: string;
  builtinId?: string;
  providerId?: string;
  modelId?: string;
}

function catalogModel(model: EffortModel): EffortModel | undefined {
  const key = splitModelKey(model.id);
  const vendor = model.builtinId ?? model.providerId ?? key.providerId;
  const models = catalog.providers.find(p => p.id === vendor)?.models as EffortModel[] | undefined;
  const id = model.modelId ?? key.modelId;
  const bare = id.split('/').pop()!.replace(/:batch$/, '').replace(/\[1m\]$/i, '');
  return models?.find(m => m.id === id) ?? models?.find(m => m.id === bare)
    // A version the catalog does not list yet has the levels of its family, as in effort.rs.
    ?? (/^gpt-6(\.\d+)?-(.+-)?(astra|sol|luna)$/.test(bare)
      ? (catalog.providers.find(p => p.id === 'openai')?.models as EffortModel[] | undefined)?.find(m => m.id === 'gpt-6-astra')
      : undefined);
}

/** The picker uses logical names only. Rust translates them to protocol-specific values. */
export function effortLevels(model: EffortModel, preference?: string | null): Effort[] {
  const preset = catalogModel(model);
  if (model.reasoning === false || (model.reasoning == null && !model.thinkingLevelMap && preset?.reasoning === false)) return [];
  const map = model.thinkingLevelMap ?? preset?.thinkingLevelMap;
  if (!map) return EFFORTS.filter(level => (level === preference && level !== 'minimal') || ['off', 'low', 'high', 'max'].includes(level));
  const mapped = (key: string) => typeof map[key] === 'string' && !!map[key].trim();
  // Some builtins only override the extremes. A configured map is always a whitelist.
  const partial = !model.thinkingLevelMap && Object.keys(map).length < EFFORTS.length && !['low', 'medium', 'high'].some(mapped);
  return EFFORTS.filter(level => mapped(level) ||
    (partial && map[level] === undefined && ['off', 'low', 'medium', 'high'].includes(level)));
}

export function effectiveEffort(levels: Effort[], preference?: string | null): Effort | undefined {
  if (!levels.length) return undefined;
  const rank = Math.max(0, EFFORTS.findIndex(level => level === preference));
  const distance = (level: Effort) => Math.abs(EFFORTS.indexOf(level) - rank);
  return levels.reduce((best, level) => distance(level) < distance(best) ? level : best);
}
