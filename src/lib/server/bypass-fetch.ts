/**
 * Bypass fetch — routes through the Rust bypass-core native addon.
 * Combines DoH + TLS ClientHello fragmentation + Chrome TLS fingerprint.
 */

import {
  MAX_BYPASS_RESPONSE_BYTES,
  ResponseSizeLimitError,
  normalizeMaxBytes,
  parseContentLength,
  readBoundedArrayBuffer,
} from './response-bounds';

export { MAX_BYPASS_RESPONSE_BYTES, ResponseSizeLimitError, readBoundedArrayBuffer };

interface StreamResponse {
  status: number;
  headers: Record<string, string>;
  read(): Promise<Buffer | null>;
  cancel?(): void | Promise<void>;
  close?(): void | Promise<void>;
}

interface BufferedResponse {
  status: number;
  headers: Record<string, string>;
  body: Buffer;
}

interface NativeBypassModule {
  bypassFetch(url: string, headers?: Record<string, string> | null): Promise<StreamResponse | BufferedResponse>;
}

let nativeModule: NativeBypassModule | null = null;

/**
 * Whether the napi bypass addon failed to load. `null` until the first
 * `bypassFetch` call resolves the addon; `true`/`false` afterwards. When
 * `true`, `bypassFetch` is silently using the network-blocked plain `fetch`
 * fallback — the UI can surface this instead of failing invisibly.
 */
let addonLoadFailed: boolean | null = null;

/** Last addon-load error message, for diagnostics. */
let addonLoadError: string | null = null;

/**
 * Returns `true` when the napi bypass addon is known to be unavailable
 * (import failed). Returns `false` when it loaded or has not been probed yet.
 */
export function isBypassAddonUnavailable(): boolean {
  return addonLoadFailed === true;
}

/** The addon-load failure message, or `null` if the addon loaded / was not probed. */
export function getBypassAddonError(): string | null {
  return addonLoadError;
}

async function getNativeBypassFetch() {
  if (!nativeModule) {
    try {
      // Use a variable so Turbopack/webpack won't statically analyze the import
      const id = '@hipago/bypass-napi';
      const imported = await import(id);
      // The addon is a CommonJS module — when loaded via dynamic import its
      // exports land on the namespace's `.default`. Prefer a direct
      // `bypassFetch` export when present, otherwise unwrap `.default`.
      // `pick` reads a key defensively: a strict ESM-namespace proxy throws on
      // access to an undefined export, so missing keys resolve to `undefined`.
      const pick = (obj: unknown, key: string): unknown => {
        try {
          return (obj as Record<string, unknown>)?.[key];
        } catch {
          return undefined;
        }
      };
      const resolved = (typeof pick(imported, 'bypassFetch') === 'function'
        ? imported
        : pick(imported, 'default')) as NativeBypassModule | undefined;
      if (!resolved || typeof pick(resolved, 'bypassFetch') !== 'function') {
        throw new Error('addon loaded but bypassFetch export is missing');
      }
      nativeModule = resolved;
      addonLoadFailed = false;
      addonLoadError = null;
    } catch (err) {
      addonLoadFailed = true;
      addonLoadError = err instanceof Error ? err.message : String(err);
      console.warn(`[bypass-fetch] napi addon unavailable, falling back to plain fetch: ${addonLoadError}`);
      return null;
    }
  }
  return nativeModule;
}

interface BypassFetchInit {
  headers?: Record<string, string>;
  signal?: AbortSignal;
  /** Maximum response body size in bytes. Defaults to MAX_BYPASS_RESPONSE_BYTES (64 MiB). */
  maxBytes?: number;
}

const MAX_FALLBACK_REDIRECTS = 5;
const NULL_BODY_STATUSES = new Set([204, 205, 304]);

function isStreamResponse(resp: StreamResponse | BufferedResponse): resp is StreamResponse {
  return 'read' in resp && typeof resp.read === 'function';
}

function cancelUpstreamStream(resp: StreamResponse): void {
  try {
    if (typeof resp.cancel === 'function') {
      void Promise.resolve(resp.cancel()).catch(() => {});
    } else if (typeof resp.close === 'function') {
      void Promise.resolve(resp.close()).catch(() => {});
    }
  } catch {
    // Best-effort cleanup of optional native stream close/cancel hook
  }
}

function makeAbortError(signal?: AbortSignal): unknown {
  return signal?.reason ?? new DOMException('The operation was aborted.', 'AbortError');
}

function raceWithAbort<T>(promise: Promise<T>, signal?: AbortSignal): Promise<T> {
  if (!signal) return promise;
  if (signal.aborted) {
    return Promise.reject(makeAbortError(signal));
  }
  return new Promise<T>((resolve, reject) => {
    let done = false;
    const onAbort = () => {
      if (done) return;
      done = true;
      reject(makeAbortError(signal));
    };
    signal.addEventListener('abort', onAbort, { once: true });
    promise.then(
      (value) => {
        if (done) return;
        done = true;
        signal.removeEventListener('abort', onAbort);
        resolve(value);
      },
      (error) => {
        if (done) return;
        done = true;
        signal.removeEventListener('abort', onAbort);
        reject(error);
      },
    );
  });
}

function createBoundedWebStream(
  upstreamBody: ReadableStream<Uint8Array>,
  maxBytes: number,
  signal?: AbortSignal,
): ReadableStream<Uint8Array> {
  const reader = upstreamBody.getReader();
  let activeController: ReadableStreamDefaultController<Uint8Array> | null = null;
  let settled = false;
  let bytesRead = 0;

  const cleanup = (cancelReader: boolean) => {
    signal?.removeEventListener('abort', onAbort);
    if (cancelReader) {
      void reader.cancel().catch(() => {}).finally(() => {
        try {
          reader.releaseLock();
        } catch {
          // Lock already released
        }
      });
    } else {
      try {
        reader.releaseLock();
      } catch {
        // Lock already released
      }
    }
  };

  const failStream = (err: unknown, cancelReader: boolean) => {
    if (settled) return;
    settled = true;
    cleanup(cancelReader);
    if (activeController) {
      try {
        activeController.error(err);
      } catch {
        // Stream already closed or errored
      }
    }
  };

  const onAbort = () => {
    failStream(makeAbortError(signal), true);
  };

  signal?.addEventListener('abort', onAbort, { once: true });

  return new ReadableStream<Uint8Array>({
    start(controller) {
      activeController = controller;
      if (signal?.aborted) {
        failStream(makeAbortError(signal), true);
      }
    },
    async pull(controller) {
      if (settled) return;
      if (signal?.aborted) {
        failStream(makeAbortError(signal), true);
        return;
      }
      try {
        const { done, value } = await raceWithAbort(reader.read(), signal);
        if (settled) return;
        if (signal?.aborted) {
          failStream(makeAbortError(signal), true);
          return;
        }
        if (done) {
          settled = true;
          cleanup(false);
          controller.close();
          return;
        }
        if (!value || value.byteLength === 0) return;
        if (value.byteLength > maxBytes - bytesRead) {
          failStream(new ResponseSizeLimitError(maxBytes), true);
          return;
        }
        bytesRead += value.byteLength;
        controller.enqueue(value);
      } catch (err) {
        failStream(err, true);
      }
    },
    cancel() {
      if (settled) return;
      settled = true;
      cleanup(true);
    },
  });
}

function isAllowedBypassHost(host: string): boolean {
  if (host === 'hitomi.la' || host === 'tagindex.hitomi.la') return true;
  const suffix = '.gold-usergeneratedcontent.net';
  if (!host.endsWith(suffix)) return false;
  const sub = host.slice(0, -suffix.length);
  return sub.length > 0 && !sub.startsWith('.') && !sub.endsWith('.') && !sub.includes('..');
}

function assertAllowedBypassUrl(rawUrl: string): URL {
  let parsed: URL;
  try {
    parsed = new URL(rawUrl);
  } catch {
    throw new Error('Invalid bypass URL');
  }
  if (parsed.protocol !== 'https:') {
    throw new Error('Bypass URL must use HTTPS');
  }
  if (parsed.username !== '' || parsed.password !== '') {
    throw new Error('Bypass URL must not contain user information');
  }
  if (parsed.hash !== '') {
    throw new Error('Bypass URL must not contain a fragment');
  }
  if (parsed.port !== '' && parsed.port !== '443') {
    throw new Error('Bypass URL must use HTTPS port 443');
  }
  const host = parsed.hostname.toLowerCase();
  if (!isAllowedBypassHost(host)) {
    throw new Error(`Bypass URL host is not allowed: ${host}`);
  }
  return parsed;
}

function isSameHttpsOrigin(base: URL, next: URL): boolean {
  return (
    next.protocol === 'https:' &&
    next.username === '' &&
    next.password === '' &&
    (next.port === '' || next.port === '443') &&
    next.hostname.toLowerCase() === base.hostname.toLowerCase()
  );
}

/**
 * Fetch a URL with ISP bypass (DoH + TLS fragmentation + Chrome fingerprint).
 * Uses streaming napi addon (no full-body buffering), falls back to plain fetch.
 */
export async function bypassFetch(
  url: string | URL,
  init?: BypassFetchInit,
): Promise<Response> {
  const urlStr = url.toString();
  const parsedUrl = assertAllowedBypassUrl(urlStr);
  const maxBytes = normalizeMaxBytes(init?.maxBytes);
  const headers = init?.headers;
  const signal = init?.signal;

  if (signal?.aborted) {
    return Promise.reject(makeAbortError(signal));
  }

  const native = await getNativeBypassFetch();
  if (native) {
    if (signal?.aborted) {
      return Promise.reject(makeAbortError(signal));
    }

    const nativePromise = native.bypassFetch(urlStr, headers ?? undefined);
    // If abort wins the race, cancel any late-arriving native stream if supported.
    if (signal) {
      nativePromise.then(
        (lateResp) => {
          if (signal.aborted && isStreamResponse(lateResp)) {
            cancelUpstreamStream(lateResp);
          }
        },
        () => {},
      );
    }

    const resp = await raceWithAbort(nativePromise, signal);

    if (NULL_BODY_STATUSES.has(resp.status)) {
      if (isStreamResponse(resp)) {
        cancelUpstreamStream(resp);
      }
      return new Response(null, {
        status: resp.status,
        headers: new Headers(resp.headers),
      });
    }

    const declaredLength = parseContentLength(resp.headers);
    if (declaredLength !== null && declaredLength > maxBytes) {
      if (isStreamResponse(resp)) {
        cancelUpstreamStream(resp);
      }
      throw new ResponseSizeLimitError(maxBytes);
    }

    // Streaming response (new .node) vs buffered response (old .node)
    if (isStreamResponse(resp)) {
      if (signal?.aborted) {
        cancelUpstreamStream(resp);
        return Promise.reject(makeAbortError(signal));
      }

      let activeController: ReadableStreamDefaultController<Uint8Array> | null = null;
      let settled = false;
      let bytesRead = 0;

      const cleanupAbort = () => {
        signal?.removeEventListener('abort', onAbort);
      };

      const failStream = (err: unknown) => {
        if (settled) return;
        settled = true;
        cleanupAbort();
        cancelUpstreamStream(resp);
        if (activeController) {
          try {
            activeController.error(err);
          } catch {
            // Stream already closed or errored
          }
        }
      };

      const onAbort = () => {
        failStream(makeAbortError(signal));
      };

      signal?.addEventListener('abort', onAbort, { once: true });

      const readable = new ReadableStream<Uint8Array>({
        start(controller) {
          activeController = controller;
          if (signal?.aborted) {
            failStream(makeAbortError(signal));
          }
        },
        async pull(controller) {
          if (settled) return;
          if (signal?.aborted) {
            failStream(makeAbortError(signal));
            return;
          }
          try {
            const chunk = await raceWithAbort(resp.read(), signal);
            if (settled) return;
            if (signal?.aborted) {
              failStream(makeAbortError(signal));
              return;
            }
            if (chunk === null) {
              settled = true;
              cleanupAbort();
              controller.close();
              return;
            }
            const chunkBytes = new Uint8Array(chunk);
            if (chunkBytes.byteLength > maxBytes - bytesRead) {
              failStream(new ResponseSizeLimitError(maxBytes));
              return;
            }
            bytesRead += chunkBytes.byteLength;
            controller.enqueue(chunkBytes);
          } catch (err) {
            failStream(err);
          }
        },
        cancel() {
          if (settled) return;
          settled = true;
          cleanupAbort();
          cancelUpstreamStream(resp);
        },
      });

      return new Response(readable, {
        status: resp.status,
        headers: new Headers(resp.headers),
      });
    }

    if (signal?.aborted) {
      return Promise.reject(makeAbortError(signal));
    }

    // Wrap the Node Buffer in a Uint8Array — the WHATWG `Response` constructor
    // accepts a Uint8Array as BodyInit but not a Node Buffer. Buffer is already
    // a Uint8Array view, so this re-wraps the same bytes without copying. The
    // `as ArrayBuffer` cast is sound: a Node Buffer is always backed by a real
    // ArrayBuffer (never SharedArrayBuffer), and BodyInit requires the precise
    // `Uint8Array<ArrayBuffer>` type rather than `Uint8Array<ArrayBufferLike>`.
    const buf = (resp as BufferedResponse).body;
    if (buf.byteLength > maxBytes) {
      throw new ResponseSizeLimitError(maxBytes);
    }
    return new Response(
      new Uint8Array(buf.buffer as ArrayBuffer, buf.byteOffset, buf.byteLength),
      {
        status: resp.status,
        headers: new Headers(resp.headers),
      },
    );
  }

  // Fallback: plain fetch (no bypass), pinned to same-HTTPS-origin redirects
  let currentUrl = parsedUrl;
  for (let redirects = 0; redirects <= MAX_FALLBACK_REDIRECTS; redirects++) {
    const response = await fetch(currentUrl.href, {
      headers,
      signal,
      redirect: 'manual',
    });
    const isRedirect =
      response.status === 301 ||
      response.status === 302 ||
      response.status === 303 ||
      response.status === 307 ||
      response.status === 308;
    if (!isRedirect) {
      if (NULL_BODY_STATUSES.has(response.status)) {
        return response;
      }
      const declaredLength = parseContentLength(response.headers);
      if (declaredLength !== null && declaredLength > maxBytes) {
        await response.body?.cancel().catch(() => {});
        throw new ResponseSizeLimitError(maxBytes);
      }
      if (!response.body) {
        return response;
      }
      return new Response(createBoundedWebStream(response.body, maxBytes, signal), {
        status: response.status,
        statusText: response.statusText,
        headers: response.headers,
      });
    }

    const location = response.headers.get('location');
    if (!location) return response;
    let nextUrl: URL;
    try {
      nextUrl = new URL(location, currentUrl);
    } catch {
      return response;
    }
    if (!isSameHttpsOrigin(currentUrl, nextUrl)) {
      return response;
    }
    if (redirects === MAX_FALLBACK_REDIRECTS) {
      await response.body?.cancel().catch(() => {});
      throw new Error('Too many redirects');
    }
    await response.body?.cancel().catch(() => {});
    currentUrl = nextUrl;
  }
  throw new Error('Too many redirects');
}
