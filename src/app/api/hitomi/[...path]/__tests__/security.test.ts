// @vitest-environment node
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { NextRequest } from 'next/server';

const mockBypassFetch = vi.fn();
vi.mock('@/lib/server/bypass-fetch', () => ({
  bypassFetch: (...args: unknown[]) => mockBypassFetch(...args),
}));

import { GET } from '../route';

describe('/api/hitomi/[...path] security', () => {
  beforeEach(() => {
    mockBypassFetch.mockReset();
  });

  it('sets sandbox CSP and nosniff security headers on proxied responses', async () => {
    mockBypassFetch.mockResolvedValue(
      new Response('var g = {};', {
        status: 200,
        headers: { 'Content-Type': 'application/javascript' },
      }),
    );

    const res = await GET(new NextRequest('http://localhost/api/hitomi/gg.js'), {
      params: Promise.resolve({ path: ['gg.js'] }),
    });

    expect(res.status).toBe(200);
    expect(res.headers.get('X-Content-Type-Options')).toBe('nosniff');
    expect(res.headers.get('Content-Security-Policy')).toBe("default-src 'none'; sandbox");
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

    const res = await GET(new NextRequest('http://localhost/api/hitomi/index-all.nozomi'), {
      params: Promise.resolve({ path: ['index-all.nozomi'] }),
    });

    expect(res.status).toBe(502);
    expect(cancelSpy).toHaveBeenCalledTimes(1);
  });
});
