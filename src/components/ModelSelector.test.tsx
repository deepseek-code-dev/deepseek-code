import type { ComponentProps } from 'react';
import { fireEvent, render, screen, within } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import ModelSelector from './ModelSelector';
import { useUIStore } from '../stores/useUIStore';
import en from '../locales/en.json';

it('shows the closest logical effort on switch and hides the picker if reasoning is disabled', () => {
  useUIStore.getState().setLanguage('en');
  const models: ComponentProps<typeof ModelSelector>['models'] = [
    { id: 'provider::a', name: 'A', enabled: 1, thinkingLevelMap: { xhigh: 'xhigh' } },
    { id: 'provider::b', name: 'B', enabled: 1, thinkingLevelMap: { minimal: 'MINIMAL', high: 'HIGH', xhigh: null, max: 'MAX' } },
    { id: 'provider::c', name: 'C', enabled: 1, reasoning: false },
  ];
  const onEffortChange = vi.fn();
  const selector = (index: number) => <ModelSelector models={models} currentModelString={models[index].id}
    onModelChange={vi.fn()} effort="xhigh" onEffortChange={onEffortChange} />;
  const { rerender } = render(selector(0));
  rerender(selector(1));
  expect(screen.getByRole('status')).toHaveTextContent('B · Effort: xhigh → high');
  expect(onEffortChange).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole('button', { name: en.models.modelAndEffort }));
  const menu = within(screen.getByRole('dialog'));
  fireEvent.click(menu.getByRole('button', { name: /Effort high/i }));
  expect(menu.getAllByRole('button').slice(1).map(b => b.textContent)).toEqual(['minimal', 'high', 'max']);
  fireEvent.click(menu.getByRole('button', { name: 'minimal' }));
  expect(onEffortChange).toHaveBeenCalledWith('minimal');
  rerender(selector(2));
  fireEvent.click(screen.getByRole('button', { name: en.models.selectModel }));
  expect(within(screen.getByRole('dialog')).queryByText(en.chatChrome.effort)).toBeNull();
});

it('fits the model list and search inside the taller side of the landing pane', () => {
  useUIStore.getState().setLanguage('en');
  const view = render(<div className="chat-landing-column"><ModelSelector models={[]} currentModelString="example" onModelChange={vi.fn()} /></div>);
  const button = screen.getByRole('button', { name: en.models.modelAndEffort });
  vi.spyOn(view.container.firstElementChild!, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 76, 700, 593));
  vi.spyOn(button, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 317, 100, 32));
  fireEvent.click(button);
  const menu = screen.getByRole('dialog');
  fireEvent.click(within(menu).getByRole('button', { name: /^Model / }));
  expect(menu.classList.contains('top-full')).toBe(true);
  expect(menu.style.maxHeight).toBe('304px');
  expect(within(menu).getByRole('textbox')).toBeVisible();
});

it('orders models by name ascending within each provider without changing the source list', () => {
  const names = ['gpt-10', 'claude-sonnet-4-6', 'gpt-2', 'Gemini-3'];
  const models = names.map(name => ({ id: `provider::${name}`, name, enabled: 1, providerId: 'provider', providerName: 'Provider' }));
  const onChange = vi.fn();
  useUIStore.getState().setLanguage('en');
  render(<ModelSelector models={models} currentModelString={models[0].id} onModelChange={onChange} />);
  fireEvent.click(screen.getByRole('button', { name: en.models.modelAndEffort }));
  const menu = within(screen.getByRole('dialog', { name: en.providerSettings.selectorTitle }));
  fireEvent.click(menu.getByRole('button', { name: /^Model / }));
  const rows = menu.getAllByRole('button').filter(button => names.includes(button.textContent || ''));
  expect(rows.map(button => button.textContent)).toEqual(['claude-sonnet-4-6', 'Gemini-3', 'gpt-2', 'gpt-10']);
  expect(models.map(model => model.name)).toEqual(names);
  fireEvent.click(rows[2]);
  expect(onChange).toHaveBeenCalledWith('provider::gpt-2');
});
