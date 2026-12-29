import React, { useState, useEffect, useRef } from 'react';
import { createPortal } from 'react-dom';
import { ChevronDown, Check, ChevronRight, ArrowLeft } from 'lucide-react';
import { compareModelNames, Effort, splitModelKey } from '../utils/modelConfig';
import { effortLevels, effectiveEffort, type EffortModel } from '../features/model-catalog/effort';
import { useI18n } from '../hooks/useI18n';
import { useNarrowScreen } from '../hooks/useNarrowScreen';
import Modal from './ui/Modal';

export interface SelectableModel extends EffortModel {
  name: string; enabled: number; providerName?: string;
  contextWindow?: number; maxTokens?: number; inputTypes?: string[];
  description?: string; tier?: 'opus' | 'sonnet' | 'haiku' | 'extra';
}
interface Props {
  currentModelString: string; models: SelectableModel[]; onModelChange: (id: string) => void;
  effort?: string | null; onEffortChange?: (effort: Effort) => void;
  isNewChat?: boolean; dropdownPosition?: 'top' | 'bottom';
}
export default function ModelSelector({ currentModelString, models, onModelChange, effort, onEffortChange, dropdownPosition }: Props) {
  const { t } = useI18n();
  const narrow = useNarrowScreen();
  const [open, setOpen] = useState(false);
  const [panel, setPanel] = useState<'main' | 'model' | 'effort'>('main');
  const [up, setUp] = useState(false);
  const [menuHeight, setMenuHeight] = useState<number>();
  const [search, setSearch] = useState('');
  const ref = useRef<HTMLDivElement>(null);
  const selected = models.find(m => m.id === currentModelString);
  const label = selected?.name || splitModelKey(currentModelString).modelId || t('models.selectModel');
  const levels = effortLevels(selected ?? { id: currentModelString }, effort);
  const currentEffort = effectiveEffort(levels, effort);
  // Adapt the displayed level, but keep the user's preference when switching back.
  const [showAdjustment, setShowAdjustment] = useState(false);
  useEffect(() => {
    if (!currentEffort) setPanel(previous => previous === 'effort' ? 'main' : previous);
    const adjusted = !!selected && !!effort && effort !== currentEffort && (currentEffort !== undefined || effort !== 'off');
    setShowAdjustment(adjusted);
    if (!adjusted) return;
    const timer = setTimeout(() => setShowAdjustment(false), 4000);
    return () => clearTimeout(timer);
  }, [selected?.id, currentEffort, effort]);
  const toggleMenu = (event: React.MouseEvent<HTMLButtonElement>) => {
    const button = event.currentTarget;
    const bounds = button.getBoundingClientRect();
    const landing = button.closest('.chat-landing-column')?.getBoundingClientRect();
    const above = bounds.top - (landing?.top ?? 0);
    const below = (landing?.bottom ?? window.innerHeight) - bounds.bottom;
    const showAbove = dropdownPosition ? dropdownPosition === 'top' : below < 390 && above > below;
    setUp(showAbove);
    setMenuHeight(landing ? Math.max(0, (showAbove ? above : below) - 16) : undefined);
    setOpen(!open);
    setPanel('main');
    setSearch('');
  };
  useEffect(() => {
    if (!open || narrow) return;
    const close = (e: MouseEvent) => { if (!ref.current?.contains(e.target as Node)) setOpen(false); };
    document.addEventListener('mousedown', close);
    return () => document.removeEventListener('mousedown', close);
  }, [open, narrow]);
  const groups = new Map<string, SelectableModel[]>();
  for (const model of models) {
    if (!`${model.name} ${model.providerName || ''} ${model.modelId || ''}`.toLowerCase().includes(search.toLowerCase())) continue;
    const group = model.providerId || model.providerName || 'Models';
    groups.set(group, [...(groups.get(group) || []), model]);
  }
  for (const items of groups.values()) items.sort(compareModelNames);
  const row = 'w-full flex items-center justify-between gap-4 px-3 py-2 text-sm rounded-lg hover:bg-deepseek-hover text-left';
  return <div ref={ref} className="composer-model-selector relative inline-block min-w-0">
    {showAdjustment && createPortal(<div role="status" className="fixed top-12 left-1/2 -translate-x-1/2 pointer-events-none z-[110] rounded-lg bg-deepseek-input text-deepseek-text shadow-elev-lg border border-deepseek-border px-3 py-2 text-sm">
      {label} · {t('chatChrome.effort')}: {effort} → {currentEffort ?? t('providerSettings.disabled')}
    </div>, document.body)}
    <button aria-label={t(currentEffort ? 'models.modelAndEffort' : 'models.selectModel')} aria-expanded={open} title={selected?.providerName} className="flex h-8 items-center gap-1.5 rounded-md px-2.5 text-[13px] text-deepseek-textSecondary transition-colors hover:bg-deepseek-hover hover:text-deepseek-text" onClick={toggleMenu}><span className="max-w-[200px] truncate">{label}</span><ChevronDown size={14} /></button>
    {open && renderMenu()}
  </div>;

  function renderMenu() {
    const content = <>
      {panel === 'main' ? <><button className={row} onClick={() => setPanel('model')}><span>{t('chatChrome.model')}</span><span className="flex gap-2 items-center text-deepseek-textSecondary truncate">{label}<ChevronRight size={14} /></span></button>{currentEffort && <button className={row} onClick={() => setPanel('effort')}><span>{t('chatChrome.effort')}</span><span className="flex gap-2 items-center text-deepseek-textSecondary capitalize">{currentEffort}<ChevronRight size={14} /></span></button>}</> : <>
        <button className={row} onClick={() => setPanel('main')}><span className="flex gap-2 items-center"><ArrowLeft size={13} />{panel === 'model' ? t('chatChrome.model') : t('chatChrome.effort')}</span></button>
        {panel === 'effort' ? levels.map(value => <button key={value} className={`${row} capitalize`} onClick={() => { onEffortChange?.(value); setOpen(false); }}>{value}{currentEffort === value && <Check size={14} />}</button>) : <>
          <input aria-label={t('providerSettings.selectorSearch')} className="w-full p-2 text-xs bg-transparent border-b border-deepseek-border outline-none" placeholder={t('providerSettings.selectorSearch')} value={search} onChange={e => setSearch(e.target.value)} />
          <div className="max-h-[300px] overflow-y-auto">{[...groups].map(([name, items]) => <div key={name}><div className="px-3 pt-3 pb-1 text-xs text-deepseek-textSecondary">{items[0]?.providerName || name}</div>{items.map(m => <button key={m.id} disabled={Number(m.enabled) !== 1} className={row} onClick={() => { onModelChange(m.id); setOpen(false); }}><span className="truncate">{m.name}</span>{m.id === currentModelString && <Check size={14} className="shrink-0" />}</button>)}</div>)}{!groups.size && <p className="p-3 text-xs text-deepseek-textSecondary">{t('providerSettings.selectorEmpty')}</p>}</div>
        </>}
      </>}
    </>;
    const title = t('providerSettings.selectorTitle');
    if (narrow) return <Modal isOpen title={title} layerClassName="phone-sheet z-[120]" onClose={() => setOpen(false)}>{content}</Modal>;
    return <div role="dialog" aria-label={title} style={{ maxHeight: menuHeight }} className={`absolute right-0 ${up ? 'bottom-full mb-2' : 'top-full mt-2'} flex flex-col overflow-y-auto w-[290px] max-w-[85vw] bg-deepseek-input text-deepseek-text rounded-lg border border-deepseek-border shadow-elev-lg p-1 z-[100]`}>{content}</div>;
  }
}
