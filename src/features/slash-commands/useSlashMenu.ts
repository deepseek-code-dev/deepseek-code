import { useEffect, useMemo, useState, type KeyboardEvent } from 'react';
import type { MenuSkill } from '../plus-menu/skillMenu';

export interface SlashItem { name: string; description: string; kind: 'command' | 'skill'; skill?: MenuSkill }

/** Commands before skills, names that start with the text before names that contain it. */
export function slashItems(text: string, commands: { name: string; description: string }[], skills: MenuSkill[]): SlashItem[] {
  const typed = text.match(/^\/([\w-]*)$/)?.[1].toLowerCase();
  if (typed === undefined) return [];
  const taken = new Set(commands.map(command => command.name));
  const all: SlashItem[] = [
    ...commands.map(command => ({ ...command, kind: 'command' as const })),
    ...skills.filter(skill => !taken.has(`/${skill.slug}`))
      .map(skill => ({ name: `/${skill.slug}`, description: skill.description || '', kind: 'skill' as const, skill })),
  ];
  const rank = (item: SlashItem) => {
    const at = item.name.slice(1).toLowerCase().indexOf(typed);
    return at < 0 ? -1 : at === 0 ? 0 : 1;
  };
  const kinds = ['command', 'skill'];
  return all.map(item => ({ item, rank: rank(item) })).filter(entry => entry.rank >= 0)
    .sort((a, b) => kinds.indexOf(a.item.kind) - kinds.indexOf(b.item.kind) || a.rank - b.rank).map(entry => entry.item);
}

/** The menu under "/" while the text box keeps the focus. */
export function useSlashMenu(text: string, commands: { name: string; description: string }[], skills: MenuSkill[], onPick: (item: SlashItem) => void) {
  const [selected, setSelected] = useState(0);
  const [closedFor, setClosedFor] = useState<string | null>(null);
  const found = useMemo(() => slashItems(text, commands, skills), [text, commands, skills]);
  useEffect(() => { setSelected(0); setClosedFor(null); }, [text]);
  const items = closedFor === text ? [] : found;
  const index = Math.min(selected, items.length - 1);

  /** True when the key belonged to the menu. */
  const handleKey = (event: KeyboardEvent): boolean => {
    if (!items.length || event.nativeEvent.isComposing || event.ctrlKey || event.metaKey || event.altKey || event.shiftKey) return false;
    if (event.key === 'ArrowDown') setSelected((index + 1) % items.length);
    else if (event.key === 'ArrowUp') setSelected((index + items.length - 1) % items.length);
    else if (event.key === 'Escape') setClosedFor(text);
    else if (event.key === 'Tab' || event.key === 'Enter') {
      // A name typed in full is ready to send.
      if (event.key === 'Enter' && items.some(item => item.name === text.toLowerCase())) return false;
      onPick(items[index]);
    } else return false;
    event.preventDefault();
    return true;
  };
  return { items, index, setSelected, handleKey };
}
