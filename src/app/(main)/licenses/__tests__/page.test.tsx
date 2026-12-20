// @vitest-environment jsdom
import { describe, it, expect, vi } from 'vitest';
import { render, screen } from '@testing-library/react';
import React from 'react';

vi.mock('next/navigation', () => ({
  useRouter: () => ({
    back: vi.fn(),
    replace: vi.fn(),
  }),
}));

vi.mock('next/link', () => ({
  default: ({
    href,
    children,
    ...props
  }: {
    href: string;
    children: React.ReactNode;
  }) => (
    <a href={href} {...props}>
      {children}
    </a>
  ),
}));

vi.mock('@/lib/i18n/useT', () => ({
  useT: () => (key: string) => key,
}));

vi.mock('@/lib/licenses.json', () => ({
  default: {
    npm: [
      {
        name: 'safe-https-pkg',
        version: '1.0.0',
        license: 'MIT',
        repository: 'https://github.com/example/safe',
      },
      {
        name: 'xss-js-pkg',
        version: '1.0.0',
        license: 'MIT',
        repository: 'javascript:alert(1)',
      },
      {
        name: 'ssh-url-pkg',
        version: '1.0.0',
        license: 'MIT',
        repository: 'ssh://git@github.com/example/ssh',
      },
      {
        name: 'scp-git-pkg',
        version: '1.0.0',
        license: 'MIT',
        repository: 'git@github.com:example/scp',
      },
    ],
    cargo: [],
  },
}));

import LicensesPage from '../page';

describe('LicensesPage', () => {
  it('renders external repository links only for http/https URLs', () => {
    render(<LicensesPage />);

    const links = screen.getAllByRole('link', { name: /licenses\.viewRepo/ });
    expect(links).toHaveLength(1);
    expect(links[0]).toHaveAttribute('href', 'https://github.com/example/safe');
    expect(links[0]).toHaveAttribute('rel', 'noopener noreferrer');

    expect(screen.getByText('xss-js-pkg')).toBeInTheDocument();
    expect(screen.getByText('ssh-url-pkg')).toBeInTheDocument();
    expect(screen.getByText('scp-git-pkg')).toBeInTheDocument();
  });
});
