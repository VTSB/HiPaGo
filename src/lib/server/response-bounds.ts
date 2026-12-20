/**
 * Shared response-size bounds for server-side proxy and bypass fetch paths.
 *
 * Aligned with `crates/bypass-core/src/lib.rs` (`MAX_RESPONSE_BYTES = 64 MiB`)
 * to prevent unbounded memory growth / OOM DoS from malicious or broken
 * upstreams while allowing legitimate large gallery assets and indices.
 */

export const MAX_BYPASS_RESPONSE_BYTES = 64 * 1024 * 1024;

export class ResponseSizeLimitError extends Error {
  readonly maxBytes: number;

  constructor(maxBytes: number) {
    super(`Response body exceeded maximum allowed size of ${maxBytes} bytes`);
    this.name = 'ResponseSizeLimitError';
    this.maxBytes = maxBytes;
  }
}

export function normalizeMaxBytes(maxBytes?: number): number {
  if (maxBytes === undefined) return MAX_BYPASS_RESPONSE_BYTES;
  if (!Number.isSafeInteger(maxBytes) || maxBytes <= 0) {
    throw new RangeError('maxBytes must be a positive safe integer');
  }
  return maxBytes;
}

export function parseContentLength(headers: Headers | Record<string, string>): number | null {
  let raw: string | null = null;
  if (headers instanceof Headers) {
    raw = headers.get('content-length');
  } else {
    for (const [key, value] of Object.entries(headers)) {
      if (key.toLowerCase() === 'content-length') {
        raw = value;
        break;
      }
    }
  }
  if (raw === null) return null;
  const trimmed = raw.trim();
  if (!/^\d+$/.test(trimmed)) return null;
  const parsed = Number(trimmed);
  return Number.isFinite(parsed) ? parsed : Number.POSITIVE_INFINITY;
}

/**
 * Read a `Response` body into an `ArrayBuffer` while enforcing an upper byte cap.
 * Cancels the underlying stream immediately when `Content-Length` or streamed
 * bytes exceed `maxBytes`.
 */
export async function readBoundedArrayBuffer(
  response: Response,
  maxBytes: number = MAX_BYPASS_RESPONSE_BYTES,
): Promise<ArrayBuffer> {
  const limit = normalizeMaxBytes(maxBytes);

  const declaredLength = parseContentLength(response.headers);
  if (declaredLength !== null && declaredLength > limit) {
    await response.body?.cancel().catch(() => {});
    throw new ResponseSizeLimitError(limit);
  }

  if (!response.body || typeof response.body.getReader !== 'function') {
    const buf = await response.arrayBuffer();
    if (buf.byteLength > limit) {
      throw new ResponseSizeLimitError(limit);
    }
    return buf;
  }

  const reader = response.body.getReader();
  const chunks: Uint8Array[] = [];
  let totalBytes = 0;

  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      if (!value || value.byteLength === 0) continue;
      if (value.byteLength > limit - totalBytes) {
        await reader.cancel().catch(() => {});
        throw new ResponseSizeLimitError(limit);
      }
      chunks.push(value);
      totalBytes += value.byteLength;
    }
  } finally {
    reader.releaseLock();
  }

  if (chunks.length === 0) {
    return new ArrayBuffer(0);
  }
  if (chunks.length === 1) {
    const only = chunks[0];
    if (
      only.byteOffset === 0 &&
      only.byteLength === only.buffer.byteLength &&
      only.buffer instanceof ArrayBuffer
    ) {
      return only.buffer;
    }
    return only.slice().buffer as ArrayBuffer;
  }

  const combined = new Uint8Array(totalBytes);
  let offset = 0;
  for (const chunk of chunks) {
    combined.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return combined.buffer;
}
