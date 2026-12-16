import { render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import ToolCallDisplay from './ToolCallDisplay';
import ToolDiffView, { shouldUseDiffView } from './ToolDiffView';
import AssistantMessage from './chat/AssistantMessage';

vi.mock('./MarkdownRenderer', () => ({ default: () => null }));

const code = 'const fs = require("fs");\nconsole.log(fs.existsSync("package.json"));\n';
const structured = {
  stdout: 'true\n',
  stderr: 'deprecated api\n',
  exit_code: 1,
  signal: null,
  interpreter: '/usr/bin/node',
  interpreter_source: 'parameter',
  interpreter_changed: false,
  script_saved: true,
  script_path: '/repo/temp/node/demo.cjs',
  success: false,
};
const input = {
  code,
  description: 'Inspect package',
  interpreter: '/usr/bin/node',
  cwd: 'src',
  env: { DCL_TEST: 'visible' },
  save_name: 'node/demo.cjs',
  timeout: 30000,
  run_in_background: true,
};

describe('Node tool display', () => {
  it.each(['object', 'json'] as const)('renders the JavaScript code view and structured %s results', format => {
    const result = format === 'json' ? JSON.stringify(structured) : structured;
    render(<ToolDiffView toolName="Node" input={input} result={result} />);
    expect(screen.getByText('javascript')).toBeInTheDocument();
    expect(screen.getByText('Inspect package | node/demo.cjs')).toBeInTheDocument();
    expect(screen.getByText((_text, element) => element?.tagName === 'PRE' && element.textContent === code)).toBeInTheDocument();
    for (const line of ['interpreter: /usr/bin/node', 'cwd: src', 'DCL_TEST=visible', 'saved: /repo/temp/node/demo.cjs', 'timeout: 30000 ms', 'background: yes']) {
      expect(screen.getByText(line)).toBeInTheDocument();
    }
    expect(screen.getByLabelText('stdout')).toHaveTextContent('true');
    expect(screen.getByLabelText('stderr')).toHaveTextContent('deprecated api');
    expect(screen.getByText('exit code: 1')).toBeInTheDocument();
    expect(screen.queryByText(/"stdout"/)).not.toBeInTheDocument();
  });

  it('keeps historical plain-string results as raw output', () => {
    const { container } = render(<ToolDiffView toolName="Node" input={{ code }} result={'legacy output\nsecond line'} />);
    expect(container.textContent).toContain('legacy output');
    expect(container.textContent).not.toContain('exit code');
  });

  it('shows an error result without stringifying the whole document', () => {
    render(<ToolDiffView toolName="Node" input={{ code }} result={JSON.stringify({ is_error: true, error: 'node: command not found' })} />);
    expect(screen.getByLabelText('error')).toHaveTextContent('node: command not found');
    expect(screen.queryByText(/"is_error"/)).not.toBeInTheDocument();
  });

  it('preserves the Python code view for structured results', () => {
    render(<ToolDiffView toolName="Python" input={{ code: 'import os\nprint(os.getcwd())', interpreter: '/usr/bin/python', conda: 'dev' }}
      result={JSON.stringify({ stdout: '/repo\n', stderr: '', exit_code: 0 })} />);
    expect(screen.getByText('python')).toBeInTheDocument();
    expect(screen.getByText((_text, element) => element?.tagName === 'PRE' && element.textContent === 'import os\nprint(os.getcwd())')).toBeInTheDocument();
    expect(screen.getByText('interpreter: /usr/bin/python')).toBeInTheDocument();
    expect(screen.getByText('conda: dev')).toBeInTheDocument();
    expect(screen.getByLabelText('stdout')).toHaveTextContent('/repo');
    expect(screen.getByText('exit code: 0')).toBeInTheDocument();
  });

  it('only routes the exact Node name to the interpreter view', () => {
    expect(shouldUseDiffView('Node', { code })).toBe(true);
    expect(shouldUseDiffView('NodeRepl', { code })).toBe(false);
  });

  it('shows Run Node in the grouped tool summary and opens the interpreter view', () => {
    const tool = { id: 'n1', name: 'Node', input, result: structured, status: 'done', isExpanded: true };
    render(<ToolCallDisplay toolCalls={[{ isToolCallsExpanded: true, toolCalls: [tool] }]} msgIdx={0} messagesLength={1} loading={false}
      visibleToolCalls={[tool]} isToolCallsExpanded onSetMessages={vi.fn()} />);
    expect(screen.getByText('Run Node')).toBeInTheDocument();
    expect(screen.getByText('javascript')).toBeInTheDocument();
    expect(screen.getByText((_text, element) => element?.tagName === 'PRE' && element.textContent === code)).toBeInTheDocument();
    expect(screen.getByLabelText('stdout')).toHaveTextContent('true');
  });

  it('shows Run Node in the assistant tool-call summary with the bounded title', () => {
    const tool = { id: 'n2', name: 'Node', input, result: structured, status: 'done', isExpanded: true };
    render(<AssistantMessage msg={{ content: '', toolCalls: [tool], isToolCallsExpanded: true }} idx={0} messagesLength={1}
      loading={false} isExpanded={false} compactStatus={{ state: 'idle' }} onSetMessages={vi.fn()} onToggleExpand={vi.fn()} />);
    expect(screen.getByText('Run Node')).toBeInTheDocument();
    expect(screen.getAllByText('Inspect package | node/demo.cjs').length).toBeGreaterThan(0);
    expect(screen.getByText('javascript')).toBeInTheDocument();
  });
});
