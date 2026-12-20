// @vitest-environment node
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { NextRequest } from 'next/server';

const mockBypassFetch = vi.fn();
vi.mock('@/lib/server/bypass-fetch', () => ({
  bypassFetch: (...args: unknown[]) => mockBypassFetch(...args),
}));

import { GET } from '../route';

describe('/api/img/[...path] security headers', () => {
  beforeEach(() => {
    mockBypassFetch.mockReset();
  });

  it('preserves safe raster image Content-Types and attaches sandbox CSP and nosniff', async () => {
    mockBypassFetch.mockResolvedValue(
      new Response(new Uint8Array([1, 2, 3]), {
        status: 200,
        headers: { 'Content-Type': 'image/webp; charset=binary' },
      }),
    );

    const res = await GET(new NextRequest('http://localhost/api/img/a1/123.webp'), {
      params: Promise.resolve({ path: ['a1', '123.webp'] }),
    });

    expect(res.status).toBe(200);
    expect(res.headers.get('Content-Type')).toBe('image/webp');
    expect(res.headers.get('X-Content-Type-Options')).toBe('nosniff');
    expect(res.headers.get('Content-Security-Policy')).toBe("default-src 'none'; sandbox");
  });

  it('downgrades active or non-raster Content-Types to application/octet-stream', async () => {
    for (const unsafeType of ['text/html', 'image/svg+xml', 'application/javascript']) {
      mockBypassFetch.mockResolvedValueOnce(
        new Response('<svg onload="alert(1)"/>', {
          status: 200,
          headers: { 'Content-Type': unsafeType },
        }),
      );

      const res = await GET(new NextRequest('http://localhost/api/img/a1/123.webp'), {
        params: Promise.resolve({ path: ['a1', '123.webp'] }),
      });

      expect(res.status).toBe(200);
      expect(res.headers.get('Content-Type')).toBe('application/octet-stream');
      expect(res.headers.get('X-Content-Type-Options')).toBe('nosniff');
      expect(res.headers.get('Content-Security-Policy')).toBe("default-src 'none'; sandbox");
    }
  });
});
