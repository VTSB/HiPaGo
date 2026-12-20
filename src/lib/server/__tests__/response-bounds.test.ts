// @vitest-environment node
import { describe, it, expect, vi } from 'vitest';
import {
  MAX_BYPASS_RESPONSE_BYTES,
  ResponseSizeLimitError,
  readBoundedArrayBuffer,
} from '../response-bounds';

describe('readBoundedArrayBuffer', () => {
  it('aligns default cap with bypass-core MAX_RESPONSE_BYTES (64 MiB)', () => {
    expect(MAX_BYPASS_RESPONSE_BYTES).toBe(64 * 1024 * 1024);
  });

  it('reads multi-chunk streams within maxBytes into a single ArrayBuffer', async () => {
    const stream = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(new Uint8Array([1, 2, 3]));
        controller.enqueue(new Uint8Array([4, 5]));
        controller.close();
      },
    });
    const buf = await readBoundedArrayBuffer(new Response(stream), 5);
    expect(new Uint8Array(buf)).toEqual(new Uint8Array([1, 2, 3, 4, 5]));
  });

  it('rejects streamed bodies exceeding maxBytes without reading further chunks and cancels reader', async () => {
    const cancelSpy = vi.fn();
    let pulls = 0;
    const stream = new ReadableStream<Uint8Array>(
      {
        pull(controller) {
          pulls += 1;
          controller.enqueue(new Uint8Array([1, 2, 3, 4]));
        },
        cancel() {
          cancelSpy();
        },
      },
      new CountQueuingStrategy({ highWaterMark: 0 }),
    );

    await expect(readBoundedArrayBuffer(new Response(stream), 6)).rejects.toThrow(
      ResponseSizeLimitError,
    );
    expect(pulls).toBe(2);
    expect(cancelSpy).toHaveBeenCalledTimes(1);
  });

  it('rejects responses with oversized Content-Length before pulling any body bytes', async () => {
    const pullSpy = vi.fn();
    const cancelSpy = vi.fn();
    const stream = new ReadableStream<Uint8Array>({
      pull: pullSpy,
      cancel: cancelSpy,
    });

    await expect(
      readBoundedArrayBuffer(new Response(stream, { headers: { 'Content-Length': '100' } }), 50),
    ).rejects.toThrow(ResponseSizeLimitError);
    expect(pullSpy).not.toHaveBeenCalled();
    expect(cancelSpy).toHaveBeenCalledTimes(1);
  });
});
