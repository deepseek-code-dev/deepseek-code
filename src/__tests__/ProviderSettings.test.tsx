import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import ProviderSettings from '../components/ProviderSettings';
import { fetchProviderModels, getProviders, updateProvider, type Provider } from '../api';
import { useUIStore } from '../stores/useUIStore';

vi.mock('../api', () => ({
  getProviders: vi.fn(), createProvider: vi.fn(), updateProvider: vi.fn(),
  deleteProvider: vi.fn(), fetchProviderModels: vi.fn(),
}));

const provider: Provider = {
  id: 'gateway', name: 'Gateway', baseUrl: 'https://gateway.example/v1',
  apiKey: '', format: 'openai', category: 'custom', enabled: true, models: [],
};

describe('provider web search settings', () => {
  beforeEach(() => {
    useUIStore.setState({ language: 'zh' });
    vi.clearAllMocks();
    vi.mocked(getProviders).mockResolvedValue([provider]);
    vi.mocked(updateProvider).mockImplementation(async (_id, updates) => ({ ...provider, ...updates }));
  });

  it('defaults existing providers to native auto and persists a gateway override', async () => {
    const user = userEvent.setup();
    render(<ProviderSettings />);
    const search = await screen.findByLabelText('联网搜索');
    expect(search).toHaveValue('auto');
    await user.selectOptions(search, 'deepseek_native');
    await user.click(screen.getAllByRole('button', { name: '保存' })[0]);
    await waitFor(() => expect(updateProvider).toHaveBeenCalledWith('gateway', expect.objectContaining({
      webSearchStrategy: 'deepseek_native', baseUrl: provider.baseUrl,
    })));
    expect(await screen.findByText('已保存到本地配置文件')).toBeInTheDocument();
    expect(search).toHaveValue('deepseek_native');
  });

  it('brings the reason of a refused save into view', async () => {
    const user = userEvent.setup();
    const shown = vi.fn();
    const original = Element.prototype.scrollIntoView;
    Element.prototype.scrollIntoView = function () { shown(this.textContent); };
    try {
      vi.mocked(updateProvider).mockRejectedValue(new Error('Provider ID already exists'));
      render(<ProviderSettings />);
      await screen.findByLabelText('联网搜索');
      await user.click(screen.getAllByRole('button', { name: '保存' })[0]);
      expect(await screen.findByRole('alert')).toHaveTextContent('Provider ID already exists');
      expect(shown).toHaveBeenCalledWith('Provider ID already exists');
    } finally { Element.prototype.scrollIntoView = original; }
  });

  it('preserves an explicit public search choice when loading settings', async () => {
    vi.mocked(getProviders).mockResolvedValue([{ ...provider, webSearchStrategy: 'public' }]);
    render(<ProviderSettings />);
    expect(await screen.findByLabelText('联网搜索')).toHaveValue('public');
  });

  it('keeps manual effort mappings and saves newly discovered reasoning capabilities', async () => {
    const user = userEvent.setup();
    const model = { id: 'custom', name: 'Custom', thinkingLevelMap: { high: 'HIGH', xhigh: null } };
    vi.mocked(getProviders).mockResolvedValue([{ ...provider, models: [model] }]);
    const discovered = { id: 'new', name: 'New', reasoning: true, thinkingLevelMap: { minimal: 'low' } };
    vi.mocked(fetchProviderModels).mockResolvedValue([{ ...model, reasoning: false, thinkingLevelMap: {} }, discovered]);
    render(<ProviderSettings />);
    await user.click(await screen.findByRole('button', { name: '获取模型列表' }));
    await user.click(screen.getAllByRole('button', { name: '保存' })[0]);
    const saved = vi.mocked(updateProvider).mock.calls[0][1].models!;
    expect(saved[0]).toMatchObject(model);
    expect(saved[0].reasoning).toBeUndefined();
    expect(saved[1]).toMatchObject(discovered);
  });

  it('identifies an edited model and saves a subsequent manual override', async () => {
    const user = userEvent.setup();
    render(<ProviderSettings />);
    await screen.findByLabelText('联网搜索');
    await user.click(screen.getByRole('button', { name: '添加模型' }));
    const id = screen.getByLabelText('模型 ID');
    await user.clear(id);
    await user.type(id, 'gpt-4o');
    expect(screen.getByLabelText('上下文窗口')).toHaveValue('128K');
    expect(screen.getByLabelText('图片')).toBeChecked();
    const context = screen.getByLabelText('上下文窗口');
    await user.clear(context);
    await user.type(context, '64K');
    await user.click(screen.getByLabelText('图片'));
    await user.click(screen.getAllByRole('button', { name: '保存' })[0]);
    await waitFor(() => expect(updateProvider).toHaveBeenCalledWith('gateway', expect.objectContaining({
      models: [expect.objectContaining({ id: 'gpt-4o', contextWindow: 64000, input: ['text'] })],
    })));
  });

  it('keeps explicit media types through discovery and can return to automatic', async () => {
    const user = userEvent.setup();
    const model = { id: 'private', name: 'Test' };
    vi.mocked(getProviders).mockResolvedValue([{ ...provider, models: [model] }]);
    vi.mocked(fetchProviderModels).mockResolvedValue([{ ...model, inputTypes: ['text'] }]);
    render(<ProviderSettings />);
    expect(await screen.findByLabelText('视频')).toBePartiallyChecked();
    for (const label of ['PDF', '音频', '视频', 'PDF 仅发送文本']) await user.click(screen.getByLabelText(label));
    await user.click(screen.getByRole('button', { name: '获取模型列表' }));
    await user.click(screen.getAllByRole('button', { name: '保存' })[0]);
    expect(updateProvider).toHaveBeenCalledWith('gateway', expect.objectContaining({
      models: [expect.objectContaining({ input: ['text', 'pdf', 'audio', 'video'], pdfTextOnly: true })],
    }));
    await user.click(screen.getByLabelText('自动（模型目录）'));
    expect(screen.getByLabelText('视频')).not.toBeChecked();
  });

  it('keeps a known text-only model out of images and saves an explicit OCR mode', async () => {
    const user = userEvent.setup();
    render(<ProviderSettings />);
    await screen.findByLabelText('联网搜索');
    await user.click(screen.getByRole('button', { name: '添加模型' }));
    const id = screen.getByLabelText('模型 ID');
    await user.clear(id);
    await user.type(id, 'deepseek-v4-pro');
    expect(screen.getByLabelText('图片')).not.toBeChecked();
    await user.selectOptions(screen.getByLabelText(/图片处理/), 'ocr_text');
    await user.click(screen.getAllByRole('button', { name: '保存' })[0]);
    await waitFor(() => expect(updateProvider).toHaveBeenCalledWith('gateway', expect.objectContaining({
      models: [expect.objectContaining({ id: 'deepseek-v4-pro', inputTypes: ['text'], imageMode: 'ocr_text' })],
    })));
  });

  it('uses fetched capabilities instead of the old text-only default', async () => {    vi.mocked(getProviders).mockResolvedValue([{ ...provider, models: [{ id: 'gpt-4o', name: 'Custom label', enabled: false, inputTypes: ['text'], contextWindow: 8192 }] }]);
    vi.mocked(fetchProviderModels).mockResolvedValue([{ id: 'gpt-4o', name: 'GPT-4o', enabled: true, contextWindow: 256000, inputTypes: ['text', 'image'] }]);
    const user = userEvent.setup();
    render(<ProviderSettings />);
    await user.click(await screen.findByRole('button', { name: '获取模型列表' }));
    await waitFor(() => expect(screen.getByLabelText('上下文窗口')).toHaveValue('256K'));
    expect(screen.getByLabelText('图片')).toBeChecked();
    expect(screen.getByLabelText('模型名称')).toHaveValue('Custom label');
    expect(screen.getByLabelText('启用 Custom label')).not.toBeChecked();
    await user.click(screen.getAllByRole('button', { name: '保存' })[0]);
    await waitFor(() => expect(updateProvider).toHaveBeenCalledWith('gateway', expect.objectContaining({
      models: [expect.objectContaining({ contextWindow: 256000, inputTypes: ['text', 'image'] })],
    })));
  });

  it.each([
    ['en', 'Web search', 'Fetch models', 'Providers'],
    ['zh-TW', '連網搜尋', '取得模型清單', '供應商'],
  ])('renders provider labels in %s', async (language, search, fetchLabel, heading) => {
    useUIStore.setState({ language });
    render(<ProviderSettings />);
    expect(await screen.findByLabelText(search)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: fetchLabel })).toBeInTheDocument();
    expect(screen.getAllByText(heading).length).toBeGreaterThan(0);
  });
});

describe('protocol choice', () => {
  beforeEach(() => {
    useUIStore.setState({ language: 'en' });
    vi.clearAllMocks();
    vi.mocked(updateProvider).mockImplementation(async (_id, updates) => ({ ...provider, ...updates }));
  });
  const model = (id: string, api: string) => ({ id, name: id, api });

  it('lets a built-in provider and each of its models use another protocol', async () => {
    const user = userEvent.setup();
    vi.mocked(getProviders).mockResolvedValue([{ ...provider, id: 'deepseek', category: 'builtin', builtinId: 'deepseek', format: 'harness',
      models: [model('one', 'openai-responses'), model('two', 'openai-responses')] }]);
    render(<ProviderSettings />);
    expect(await screen.findByLabelText('Protocol')).toHaveValue('openai-responses');
    await user.selectOptions(screen.getByLabelText('API two'), 'openai-completions');
    expect(screen.getByLabelText('Protocol two')).toHaveValue('openai-completions');
    expect(screen.getByLabelText('Protocol one')).toHaveValue('openai-responses');
    // The models differ now, so the provider shows no single protocol.
    expect(screen.getByLabelText('API')).toHaveValue('');
    expect(screen.getByLabelText('Protocol')).toBeDisabled();
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(updateProvider).toHaveBeenCalledWith('deepseek', expect.objectContaining({
      format: 'harness', models: [expect.objectContaining({ api: 'openai-responses' }), expect.objectContaining({ api: 'openai-completions' })],
    })));
    await user.selectOptions(screen.getByLabelText('API'), 'anthropic-messages');
    expect(screen.getByLabelText('Protocol one')).toHaveValue('anthropic-messages');
    expect(screen.getByLabelText('Protocol two')).toHaveValue('anthropic-messages');
  });

  it('changes one model of a custom provider and updates the provider once they agree', async () => {
    const user = userEvent.setup();
    vi.mocked(getProviders).mockResolvedValue([{ ...provider, api: 'openai-responses', protocol: 'openai-responses',
      models: [model('one', 'openai-responses'), model('two', 'openai-codex-responses')] }]);
    render(<ProviderSettings />);
    expect(await screen.findByLabelText('Protocol two')).toHaveValue('openai-codex-responses');
    await user.selectOptions(screen.getByLabelText('API one'), 'anthropic-messages');
    await user.selectOptions(screen.getByLabelText('API two'), 'anthropic-messages');
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(updateProvider).toHaveBeenCalledWith('gateway', expect.objectContaining({
      format: 'anthropic', protocol: 'anthropic-messages',
    })));
  });
});

it('shows the providers and the open one as separate pages on a phone', async () => {
  useUIStore.setState({ language: 'en' });
  vi.mocked(getProviders).mockResolvedValue([provider, { ...provider, id: 'second', name: 'Second' }]);
  const onOpen = vi.fn();
  const user = userEvent.setup();
  const view = render(<ProviderSettings split={{ open: null, onOpen }} />);
  const second = await screen.findByRole('button', { name: /Second/ });
  expect(screen.getByLabelText('API URL').closest('.hidden')).not.toBeNull();
  await user.click(second);
  expect(onOpen).toHaveBeenCalledWith('second');
  view.rerender(<ProviderSettings split={{ open: 'second', onOpen }} />);
  expect(screen.getByLabelText('API URL').closest('.hidden')).toBeNull();
  expect(screen.getByLabelText('Provider name')).toHaveValue('Second');
  expect(second.closest('.hidden')).not.toBeNull();
});
