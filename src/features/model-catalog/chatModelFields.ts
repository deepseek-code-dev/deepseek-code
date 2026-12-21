import { useChatStore } from '../../stores/useChatStore';
import { splitModelKey } from '../../utils/modelConfig';
import { effortLevels, effectiveEffort } from './effort';

/** Resolve against the submitted model, not whichever conversation is now visible. */
export function chatModelFields(key: string, preference?: string | null) {
  const { modelId, providerId } = splitModelKey(key);
  const model = useChatStore.getState().modelCatalog?.all.find(entry => entry.id === key);
  const levels = effortLevels(model ?? { id: key }, preference);
  return { model: modelId, provider_id: providerId, effort: effectiveEffort(levels, preference) };
}
