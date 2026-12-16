import { render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import ToolDiffView, { shouldUseDiffView } from './ToolDiffView';
import AssistantResponse from '../features/trajectory/AssistantResponse';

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

  it('shows the bounded Node title and full code in the assistant response', () => {
    const view = render(<AssistantResponse blocks={[{ type: 'tool_call', id: 'n2', name: 'Node', input }]} />);
    expect(screen.getByText('Node(Inspect package | node/demo.cjs)')).toBeInTheDocument();
    expect(screen.getByText('Tool call · n2')).toBeInTheDocument();
    expect(view.container.textContent).toContain('console.log(fs.existsSync');
  });
});
