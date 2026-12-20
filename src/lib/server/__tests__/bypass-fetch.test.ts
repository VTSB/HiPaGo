// @vitest-environment node
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import type { StreamResponse } from '@hipago/bypass-napi';

// Mock the napi module
vi.mock('@hipago/bypass-napi', () => ({
  bypassFetch: vi.fn(),
}));

function mockStreamResponse(
  chunks: Uint8Array[],
  status = 200,
  headers: Record<string, string> = {},
): StreamResponse {
  let index = 0;
  return {
    status,
    headers,
    read: vi.fn(async () => {
      if (index < chunks.length) {
        return chunks[index++] as unknown as Buffer;
      }
      return null;
    }),
  };
}

describe('bypassFetch', () => {
  let bypassFetch: typeof import('../bypass-fetch').bypassFetch;

  beforeEach(async () => {
    vi.resetModules();
    vi.stubGlobal('fetch', vi.fn());
  });

  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  describe('when napi addon is available', () => {
    beforeEach(async () => {
      const mod = await import('../bypass-fetch');
      bypassFetch = mod.bypassFetch;
    });

    it('routes through napi addon and returns Response', async () => {
      const { bypassFetch: napiStreamFetch } = await import('@hipago/bypass-napi');
      const chunk = new Uint8Array([72, 101, 108, 108, 111]); // "Hello"
      vi.mocked(napiStreamFetch).mockResolvedValue(
        mockStreamResponse([chunk], 200, { 'content-type': 'text/html' }),
      );

      const resp = await bypassFetch('https://hitomi.la/');
      expect(resp).toBeInstanceOf(Response);
      expect(resp.status).toBe(200);
      expect(resp.headers.get('content-type')).toBe('text/html');
      const body = await resp.text();
      expect(body).toBe('Hello');
    });

    it('forwards headers to napi addon', async () => {
      const { bypassFetch: napiStreamFetch } = await import('@hipago/bypass-napi');
      vi.mocked(napiStreamFetch).mockResolvedValue(mockStreamResponse([], 200));

      await bypassFetch('https://hitomi.la/', {
        headers: { Referer: 'https://hitomi.la/', 'User-Agent': 'Mozilla/5.0' },
      });

      expect(napiStreamFetch).toHaveBeenCalledWith('https://hitomi.la/', {
        Referer: 'https://hitomi.la/',
        'User-Agent': 'Mozilla/5.0',
      });
    });

    it('converts URL object to string', async () => {
      const { bypassFetch: napiStreamFetch } = await import('@hipago/bypass-napi');
      vi.mocked(napiStreamFetch).mockResolvedValue(mockStreamResponse([], 200));

      await bypassFetch(new URL('https://hitomi.la/path'));
      expect(napiStreamFetch).toHaveBeenCalledWith('https://hitomi.la/path', undefined);
    });

    it('does not use global fetch when napi is available', async () => {
      const { bypassFetch: napiStreamFetch } = await import('@hipago/bypass-napi');
      vi.mocked(napiStreamFetch).mockResolvedValue(mockStreamResponse([], 200));

      await bypassFetch('https://hitomi.la/');
      expect(fetch).not.toHaveBeenCalled();
    });

    it('propagates napi errors', async () => {
      const { bypassFetch: napiStreamFetch } = await import('@hipago/bypass-napi');
      vi.mocked(napiStreamFetch).mockRejectedValue(new Error('connection refused'));

      await expect(bypassFetch('https://hitomi.la/')).rejects.toThrow('connection refused');
    });

    it('rejects with AbortError when signal is already aborted before call', async () => {
      const controller = new AbortController();
      controller.abort();

      await expect(
        bypassFetch('https://hitomi.la/', { signal: controller.signal }),
      ).rejects.toThrow(/abort/i);
    });

    it('rejects with AbortError when signal is aborted during napi call', async () => {
      const { bypassFetch: napiStreamFetch } = await import('@hipago/bypass-napi');
      // Make napi hang forever
      vi.mocked(napiStreamFetch).mockImplementation(() => new Promise(() => {}));

      const controller = new AbortController();
      const fetchPromise = bypassFetch('https://hitomi.la/', { signal: controller.signal });

      // Abort after a tick
      await Promise.resolve();
      controller.abort();

      await expect(fetchPromise).rejects.toThrow(/abort/i);
    });

    it('resolves normally when signal is provided but not aborted', async () => {
      const { bypassFetch: napiStreamFetch } = await import('@hipago/bypass-napi');
      vi.mocked(napiStreamFetch).mockResolvedValue(
        mockStreamResponse([], 200, { 'content-type': 'text/plain' }),
      );

      const controller = new AbortController();
      const resp = await bypassFetch('https://hitomi.la/', { signal: controller.signal });
      expect(resp.status).toBe(200);
    });

    it('streams body chunks correctly', async () => {
      const { bypassFetch: napiStreamFetch } = await import('@hipago/bypass-napi');
      const chunk1 = new Uint8Array([72, 101]); // "He"
      const chunk2 = new Uint8Array([108, 108, 111]); // "llo"
      vi.mocked(napiStreamFetch).mockResolvedValue(mockStreamResponse([chunk1, chunk2]));

      const resp = await bypassFetch('https://hitomi.la/');
      const text = await resp.text();
      expect(text).toBe('Hello');
    });

    it('rejects native streaming responses exceeding maxBytes and cancels upstream', async () => {
      const { bypassFetch: napiStreamFetch } = await import('@hipago/bypass-napi');
      const { ResponseSizeLimitError } = await import('../bypass-fetch');
      const cancel = vi.fn();
      vi.mocked(napiStreamFetch).mockResolvedValueOnce({
        ...mockStreamResponse([new Uint8Array([1, 2, 3])], 200, { 'Content-Length': '1024' }),
        cancel,
      } as unknown as StreamResponse);

      await expect(bypassFetch('https://hitomi.la/', { maxBytes: 16 })).rejects.toThrow(
        ResponseSizeLimitError,
      );
      expect(cancel).toHaveBeenCalledTimes(1);
    });

    it('errors native streaming responses when chunks exceed maxBytes and cancels upstream', async () => {
      const { bypassFetch: napiStreamFetch } = await import('@hipago/bypass-napi');
      const { ResponseSizeLimitError } = await import('../bypass-fetch');
      const cancel = vi.fn();
      const read = vi
        .fn()
        .mockResolvedValueOnce(Buffer.from('12345'))
        .mockResolvedValueOnce(Buffer.from('67890'))
        .mockResolvedValueOnce(Buffer.from('overflow'));
      vi.mocked(napiStreamFetch).mockResolvedValueOnce({
        status: 200,
        headers: { 'content-type': 'application/octet-stream' },
        read,
        cancel,
      } as unknown as StreamResponse);

      const resp = await bypassFetch('https://hitomi.la/', { maxBytes: 8 });
      await expect(resp.arrayBuffer()).rejects.toThrow(ResponseSizeLimitError);
      expect(read).toHaveBeenCalledTimes(2);
      expect(cancel).toHaveBeenCalledTimes(1);
    });

    it('enforces maxBytes on native buffered responses and validates maxBytes option', async () => {
      const { bypassFetch: napiStreamFetch } = await import('@hipago/bypass-napi');
      const { ResponseSizeLimitError } = await import('../bypass-fetch');
      vi.mocked(napiStreamFetch).mockResolvedValueOnce({
        status: 200,
        headers: {},
        body: Buffer.alloc(17),
      } as unknown as StreamResponse);

      await expect(bypassFetch('https://hitomi.la/', { maxBytes: 16 })).rejects.toThrow(
        ResponseSizeLimitError,
      );
      await expect(bypassFetch('https://hitomi.la/', { maxBytes: 0 })).rejects.toThrow(RangeError);
    });

    it('cleans up AbortSignal listeners and cancels late native streams on abort', async () => {
      const { bypassFetch: napiStreamFetch } = await import('@hipago/bypass-napi');

      const normalController = new AbortController();
      const addSpy = vi.spyOn(normalController.signal, 'addEventListener');
      const removeSpy = vi.spyOn(normalController.signal, 'removeEventListener');
      vi.mocked(napiStreamFetch).mockResolvedValueOnce(
        mockStreamResponse([new Uint8Array([65, 66])]),
      );
      const okResp = await bypassFetch('https://hitomi.la/', { signal: normalController.signal });
      expect(await okResp.text()).toBe('AB');
      expect(addSpy).toHaveBeenCalled();
      expect(removeSpy).toHaveBeenCalledTimes(addSpy.mock.calls.length);

      const lateController = new AbortController();
      const lateCancel = vi.fn();
      let resolveNative!: (value: StreamResponse) => void;
      vi.mocked(napiStreamFetch).mockImplementationOnce(
        () =>
          new Promise<StreamResponse>((resolve) => {
            resolveNative = resolve;
          }),
      );
      const latePromise = bypassFetch('https://hitomi.la/', { signal: lateController.signal });
      await Promise.resolve();
      lateController.abort();
      await expect(latePromise).rejects.toThrow(/abort/i);
      resolveNative({
        status: 200,
        headers: {},
        read: vi.fn(async () => null),
        cancel: lateCancel,
      } as unknown as StreamResponse);
      await Promise.resolve();
      expect(lateCancel).toHaveBeenCalledTimes(1);
    });
  });

  describe('when napi addon is unavailable', () => {
    beforeEach(async () => {
      vi.resetModules();
      // Make the napi import fail
      vi.doMock('@hipago/bypass-napi', () => {
        throw new Error('Cannot find module');
      });
      const mod = await import('../bypass-fetch');
      bypassFetch = mod.bypassFetch;
    });

    it('falls back to plain fetch', async () => {
      vi.mocked(fetch).mockResolvedValue(
        new Response('OK', { status: 200 }),
      );

      const resp = await bypassFetch('https://hitomi.la/');
      expect(fetch).toHaveBeenCalled();
      expect(resp.status).toBe(200);
    });

    it('passes headers and signal to plain fetch', async () => {
      const controller = new AbortController();
      vi.mocked(fetch).mockResolvedValue(new Response('OK'));

      await bypassFetch('https://hitomi.la/', {
        headers: { Referer: 'https://hitomi.la/' },
        signal: controller.signal,
      });

      expect(fetch).toHaveBeenCalledWith('https://hitomi.la/', {
        headers: { Referer: 'https://hitomi.la/' },
        signal: controller.signal,
        redirect: 'manual',
      });
    });

    it('rejects non-allowlisted, non-HTTPS, userinfo, fragment, or loopback URLs', async () => {
      for (const bad of [
        'http://hitomi.la/',
        'https://127.0.0.1/',
        'https://169.254.169.254/latest/meta-data/',
        'https://user@hitomi.la/',
        'https://hitomi.la:8443/',
        'https://hitomi.la/#frag',
        'https://.gold-usergeneratedcontent.net/',
      ]) {
        await expect(bypassFetch(bad)).rejects.toThrow();
      }
      expect(fetch).not.toHaveBeenCalled();
    });

    it('follows same-HTTPS-origin redirects and blocks cross-origin or downgrade redirects on fallback', async () => {
      vi.mocked(fetch)
        .mockResolvedValueOnce(
          new Response(null, {
            status: 302,
            headers: { location: 'https://hitomi.la/next.html' },
          }),
        )
        .mockResolvedValueOnce(new Response('OK', { status: 200 }));

      const okResp = await bypassFetch('https://hitomi.la/start.html');
      expect(okResp.status).toBe(200);
      expect(await okResp.text()).toBe('OK');

      for (const target of [
        'http://hitomi.la/downgrade.html',
        'https://127.0.0.1/ssrf',
        'https://evil.example/leak',
      ]) {
        vi.mocked(fetch).mockResolvedValueOnce(
          new Response(null, { status: 302, headers: { location: target } }),
        );
        const stopped = await bypassFetch('https://hitomi.la/redirect.html');
        expect(stopped.status).toBe(302);
      }
      expect(fetch).toHaveBeenCalledTimes(5);
    });

    it('enforces maxBytes on plain fetch fallback for Content-Length and chunked streams', async () => {
      const { ResponseSizeLimitError } = await import('../bypass-fetch');

      vi.mocked(fetch).mockResolvedValueOnce(
        new Response('1234567890', { status: 200, headers: { 'Content-Length': '10' } }),
      );
      await expect(bypassFetch('https://hitomi.la/', { maxBytes: 8 })).rejects.toThrow(
        ResponseSizeLimitError,
      );

      const cancelSpy = vi.fn();
      let chunkIndex = 0;
      const stream = new ReadableStream<Uint8Array>({
        pull(controller) {
          chunkIndex += 1;
          if (chunkIndex <= 3) {
            controller.enqueue(new Uint8Array([1, 2, 3, 4]));
          } else {
            controller.close();
          }
        },
        cancel() {
          cancelSpy();
        },
      });
      vi.mocked(fetch).mockResolvedValueOnce(new Response(stream, { status: 200 }));

      const resp = await bypassFetch('https://hitomi.la/', { maxBytes: 6 });
      await expect(resp.arrayBuffer()).rejects.toThrow(ResponseSizeLimitError);
      expect(cancelSpy).toHaveBeenCalledTimes(1);

      vi.mocked(fetch).mockResolvedValueOnce(new Response('hello', { status: 200 }));
      const okResp = await bypassFetch('https://hitomi.la/', { maxBytes: 5 });
      expect(await okResp.text()).toBe('hello');
    });

    it('logs warning when falling back', async () => {
      const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
      vi.mocked(fetch).mockResolvedValue(new Response('OK'));

      await bypassFetch('https://hitomi.la/');
      expect(warnSpy).toHaveBeenCalledWith(
        expect.stringContaining('napi addon unavailable'),
      );
    });
  });

  describe('napi module caching', () => {
    it('imports napi only once across multiple calls', async () => {
      vi.resetModules();
      let importCount = 0;
      vi.doMock('@hipago/bypass-napi', () => {
        importCount++;
        return {
          bypassFetch: vi.fn().mockResolvedValue(mockStreamResponse([])),
        };
      });
      const mod = await import('../bypass-fetch');

      await mod.bypassFetch('https://hitomi.la/');
      await mod.bypassFetch('https://hitomi.la/');
      await mod.bypassFetch('https://hitomi.la/');

      // Module should only be imported once (cached after first import)
      expect(importCount).toBe(1);
    });
  });

  // -------------------------------------------------------------------------
  // AC-002 — addon-availability surface. A failed napi import must be
  // exposed as readable state, not just a console.warn.
  // -------------------------------------------------------------------------
  describe('addon-availability surface', () => {
    it('reports the addon unavailable after an import failure', async () => {
      vi.resetModules();
      vi.doMock('@hipago/bypass-napi', () => {
        throw new Error('Cannot find module');
      });
      const mod = await import('../bypass-fetch');
      vi.mocked(fetch).mockResolvedValue(new Response('OK', { status: 200 }));

      // Not probed yet — must not pre-emptively report unavailable.
      expect(mod.isBypassAddonUnavailable()).toBe(false);
      expect(mod.getBypassAddonError()).toBeNull();

      await mod.bypassFetch('https://hitomi.la/');

      // The failure is surfaced as readable state with a non-empty message.
      expect(mod.isBypassAddonUnavailable()).toBe(true);
      expect(mod.getBypassAddonError()).toBeTruthy();
    });

    it('reports the addon available after a successful CJS-default import', async () => {
      vi.resetModules();
      // Mimic the CommonJS-via-dynamic-import shape: exports land on `.default`.
      vi.doMock('@hipago/bypass-napi', () => ({
        default: { bypassFetch: vi.fn().mockResolvedValue(mockStreamResponse([])) },
      }));
      const mod = await import('../bypass-fetch');

      const resp = await mod.bypassFetch('https://hitomi.la/');
      expect(resp.status).toBe(200);
      expect(mod.isBypassAddonUnavailable()).toBe(false);
      expect(mod.getBypassAddonError()).toBeNull();
    });

    it('treats an addon missing the bypassFetch export as unavailable', async () => {
      vi.resetModules();
      vi.doMock('@hipago/bypass-napi', () => ({ default: {} }));
      const mod = await import('../bypass-fetch');
      vi.mocked(fetch).mockResolvedValue(new Response('OK', { status: 200 }));

      await mod.bypassFetch('https://hitomi.la/');
      expect(mod.isBypassAddonUnavailable()).toBe(true);
      expect(fetch).toHaveBeenCalled();
    });
  });
});
