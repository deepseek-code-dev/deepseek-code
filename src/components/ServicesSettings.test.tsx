import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { invoke } from '@tauri-apps/api/core';
import ServicesSettings from './ServicesSettings';
import { useUIStore } from '../stores/useUIStore';
const snapshot = {voice:null,team:{endpoint:'http://127.0.0.1:5000',team:'alpha',credential:'TEAM_SYNC_TOKEN'},services:[],memories:[],conflicts:[]};
const action = (args: unknown) => (args as {request?: {action: string}})?.request?.action;
beforeEach(() => {vi.unstubAllGlobals();vi.stubGlobal('__TAURI_INTERNALS__', {});vi.resetAllMocks();vi.mocked(invoke).mockImplementation(async (cmd,args) => cmd === 'peripheral_command' && action(args) === 'status' ? snapshot : {});});
describe('shared service controls', () => {
  it('defaults new local settings to TinyASR and installs only on save', async () => {
    render(<ServicesSettings />);
    const toggle = screen.getByRole('checkbox', {name: /Whisper Small/});
    await waitFor(() => expect(toggle).toBeEnabled());
    fireEvent.click(toggle);
    expect(screen.queryByLabelText('Voice credential')).toBeNull();
    const language = screen.getByRole('combobox', {name: 'Language'});
    expect(language).toHaveValue('auto');
    expect(screen.getByRole('combobox', {name: 'Transcription model'})).toHaveValue('tinyasr');
    fireEvent.change(language, {target:{value:'zh'}});
    expect(vi.mocked(invoke).mock.calls.some(([cmd]) => cmd === 'voice_setup_local')).toBe(false);
    fireEvent.click(screen.getByText(/Download .*75 MB/));
    await waitFor(() => expect(invoke).toHaveBeenCalledWith('voice_setup_local', {model:'tinyasr',language:'zh'}));
    expect(vi.mocked(invoke).mock.calls.some(([cmd]) => cmd === 'peripheral_credential')).toBe(false);
  });
  it('preserves Whisper, reports a failed switch and lets the user retry', async () => {
    const old = {endpoint:'local', model:'ggml-small-q5_1.bin', credential:'', language:'en'};
    vi.mocked(invoke).mockImplementation(async (cmd, args) => {
      if (cmd === 'voice_setup_local' && (args as {model:string}).model === 'tinyasr') throw new Error('disk full');
      return {...snapshot, voice:old};
    });
    render(<ServicesSettings />);
    const model = await screen.findByRole('combobox', {name:'Transcription model'});
    expect(model).toHaveValue(old.model);
    expect(screen.getByRole('combobox', {name:'Language'})).toHaveValue('en');
    fireEvent.change(model, {target:{value:'tinyasr'}});
    fireEvent.click(screen.getByText(/Download .*75 MB/));
    expect(await screen.findByRole('alert')).toHaveTextContent('disk full');
    expect(screen.queryByText('Saved')).toBeNull();
    fireEvent.change(model, {target:{value:old.model}});
    fireEvent.click(screen.getByText(/Download .*190 MB/));
    await waitFor(() => expect(invoke).toHaveBeenCalledWith('voice_setup_local', {model:old.model,language:'en'}));
  });
  it('offers Qwen3-ASR with its download size', async () => {
    render(<ServicesSettings />);
    const toggle = screen.getByRole('checkbox', {name: /Qwen3-ASR/});
    await waitFor(() => expect(toggle).toBeEnabled());
    fireEvent.click(toggle);
    fireEvent.change(screen.getByRole('combobox', {name: 'Transcription model'}), {target:{value:'qwen3-asr'}});
    fireEvent.click(screen.getByText(/Download .*925 MB/));
    await waitFor(() => expect(invoke).toHaveBeenCalledWith('voice_setup_local', {model:'qwen3-asr',language:'auto'}));
  });
  it('labels team memory storage as saving an entry in Japanese', async () => {
    const { language } = useUIStore.getState();
    useUIStore.setState({language:'ja-JP'});
    const view = render(<ServicesSettings />);
    try {
      expect(await screen.findByRole('button', {name:'この記憶を保存'})).toBeInTheDocument();
    } finally {
      view.unmount();
      useUIStore.setState({language});
    }
  });
  it('creates an explicit team memory and starts the real host command', async () => {
    render(<ServicesSettings />);await screen.findByText('Save memory');
    fireEvent.change(screen.getByLabelText('Memory title'), {target:{value:'Decision'}});
    fireEvent.change(screen.getByLabelText('Memory content'), {target:{value:'Use Rust'}});
    fireEvent.click(screen.getByText('Save memory'));
    await waitFor(() => expect(invoke).toHaveBeenCalledWith('peripheral_command', {request:{action:'team_put',id:null,title:'Decision',content:'Use Rust',tags:[]}}));
    await screen.findByText('Saved locally. Waiting for the next sync.');fireEvent.click(screen.getByText('Start'));
    await waitFor(() => expect(invoke).toHaveBeenCalledWith('peripheral_command', {request:{action:'start',interval:60}}));
  });
  it('reports failed authentication without showing success', async () => {
    vi.mocked(invoke).mockImplementation(async (_cmd,args) => {
      if (action(args) === 'team_auth') throw new Error('HTTP 401');return snapshot;
    });
    render(<ServicesSettings />);await screen.findByText('Save memory');
    fireEvent.click(screen.getByText('Authenticate and save'));
    expect(await screen.findByRole('alert')).toHaveTextContent('HTTP 401');expect(screen.queryByText('Team authentication passed')).not.toBeInTheDocument();
  });
  it('keeps the active credential intact when a new token fails authentication', async () => {
    vi.mocked(invoke).mockImplementation(async (cmd,args) => {
      if (cmd === 'peripheral_command' && action(args) === 'team_auth') throw new Error('HTTP 401');
      return cmd === 'peripheral_command' && action(args) === 'status' ? snapshot : undefined;
    });
    render(<ServicesSettings />);await screen.findByText('Save memory');
    fireEvent.change(screen.getByLabelText('Team credential (leave empty to keep)'), {target:{value:'bad-new-token'}});
    fireEvent.click(screen.getByText('Authenticate and save'));
    await screen.findByRole('alert');
    const args = vi.mocked(invoke).mock.calls.find(([cmd]) => cmd === 'peripheral_credential')![1] as {name:string;value:string};
    expect(args.name).toMatch(/^STAGED_/);expect(args.name).not.toBe('TEAM_SYNC_TOKEN');
    expect(invoke).toHaveBeenCalledWith('peripheral_credential_delete', {name:args.name});
  });
  it.each([true, false])('describes only the available voice credential control (desktop: %s)', async desktop => {
    vi.stubGlobal('__TAURI_INTERNALS__', desktop ? {} : undefined);
    render(<ServicesSettings />);await screen.findByText('Save memory');
    expect(!!screen.queryByText(/Leave the credential empty to keep the saved one/)).toBe(desktop);
    expect(!!screen.queryByLabelText('Voice credential')).toBe(desktop);
    expect(!!screen.queryByText(/recording.*Desktop/i)).toBe(!desktop);
    expect(!!screen.queryByText(/server reads this credential from its VOICE_API_KEY/)).toBe(!desktop);
  });
  it('on the web, names the server environment variable instead of storing a credential', async () => {
    vi.stubGlobal('__TAURI_INTERNALS__', undefined);
    render(<ServicesSettings />);await screen.findByText('Save memory');
    expect(screen.queryByLabelText('Team credential (leave empty to keep)')).not.toBeInTheDocument();
    expect(screen.getByText('The server reads this credential from its TEAM_SYNC_TOKEN environment variable.')).toBeInTheDocument();
    fireEvent.click(screen.getByText('Authenticate and save'));
    await waitFor(() => expect(invoke).toHaveBeenCalledWith('peripheral_command', {request:{action:'team_auth',config:{endpoint:'http://127.0.0.1:5000',team:'alpha',credential:'TEAM_SYNC_TOKEN'}}}));
    expect(vi.mocked(invoke).mock.calls.some(([cmd]) => cmd === 'peripheral_credential')).toBe(false);
  });
});
