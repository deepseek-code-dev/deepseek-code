import { render, screen } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import AppStudioPanel from './AppStudioPanel';

it('does not offer simulated deployment or export', () => {
  render(<AppStudioPanel onClose={vi.fn()} />);
  expect(screen.queryByRole('button', { name: /部署|导出/ })).toBeNull();
  expect(screen.getByText(/暂不支持部署和导出/)).toBeInTheDocument();
});
