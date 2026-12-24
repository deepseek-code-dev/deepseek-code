import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { expect, it, vi } from 'vitest';
import { getProviders, type Provider } from '../api';
import ModelSettings from '../components/ModelSettings';
import { useUIStore } from '../stores/useUIStore';

vi.mock('../api', () => ({ getProviders: vi.fn() }));

it('lists the enabled models of all providers and opens the chosen one', async () => {
  useUIStore.setState({ language: 'en' });
  const provider = (id: string, enabled: boolean): Provider => ({ id, name: id.toUpperCase(), baseUrl: '', apiKey: '', format: 'openai', enabled,
    models: [{ id: `${id}-1`, name: `${id} one`, api: 'openai-responses', contextWindow: 128000 }, { id: `${id}-2`, name: `${id} two`, enabled: false }] });
  vi.mocked(getProviders).mockResolvedValue([provider('a', true), provider('b', true), provider('off', false)]);
  const onOpen = vi.fn();
  const user = userEvent.setup();
  render(<ModelSettings onOpen={onOpen} />);
  expect(await screen.findByRole('button', { name: /A · a one.*OpenAI Responses · 128K/ })).toBeVisible();
  expect(screen.getAllByRole('listitem')).toHaveLength(2);
  await user.type(screen.getByRole('textbox'), 'b-1');
  expect(screen.getAllByRole('listitem')).toHaveLength(1);
  await user.click(screen.getByRole('button', { name: /b one/ }));
  expect(onOpen).toHaveBeenCalledWith({ providerId: 'b', modelId: 'b-1' });
});
