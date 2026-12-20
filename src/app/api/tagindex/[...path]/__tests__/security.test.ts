// @vitest-environment node
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { NextRequest } from 'next/server';

const mockBypassFetch = vi.fn();
vi.mock('@/lib/server/bypass-fetch', () => ({
  bypassFetch: (...args: unknown[]) => mockBypassFetch(...args),
}));

import { GET } from '../route';

describe('/api/tagindex/[...path] security', () => {
  beforeEach(() => {
    mockBypassFetch.mockReset();
  });

  it('sets sandbox CSP and nosniff security headers on proxied responses', async () => {
    mockBypassFetch.mockResolvedValue(
      new Response('[]', {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      }),
    );

    const res = await GET(new NextRequest('http://localhost/api/tagindex/global/t/e.json'), {
      params: Promise.resolve({ path: ['global', 't', 'e.json'] }),
    });

    expect(res.status).toBe(200);
    expect(res.headers.get('X-Content-Type-Options')).toBe('nosniff');
    expect(res.headers.get('Content-Security-Policy')).toBe("default-src 'none'; sandbox");
  });

  it('rejects dot and empty path segments with 400', async () => {
    for (const invalidPath of [[], ['.'], ['global', '.', 'a.json'], ['global', '..', 'a.json']]) {
      mockBypassFetch.mockClear();
      const res = await GET(new NextRequest('http://localhost/api/tagindex/invalid'), {
        params: Promise.resolve({ path: invalidPath }),
      });
      expect(res.status).toBe(400);
      expect(mockBypassFetch).not.toHaveBeenCalled();
    }
  });

  it('rejects oversized upstream responses with 502 and cancels upstream stream', async () => {
    const cancelSpy = vi.fn();
    const hugeStream = new ReadableStream<Uint8Array>({
      pull() {},
      cancel() {
        cancelSpy();
      },
    });
    mockBypassFetch.mockResolvedValueOnce(
      new Response(hugeStream, {
        status: 200,
        headers: { 'Content-Length': String(64 * 1024 * 1024 + 1) },
      }),
    );

    const res = await GET(new NextRequest('http://localhost/api/tagindex/global/t/a.json'), {
      params: Promise.resolve({ path: ['global', 't', 'a.json'] }),
    });

    expect(res.status).toBe(502);
    expect(cancelSpy).toHaveBeenCalledTimes(1);
  });
});
