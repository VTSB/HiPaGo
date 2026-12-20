import { NextRequest, NextResponse } from 'next/server';
import { bypassFetch } from '@/lib/server/bypass-fetch';
import {
  applyProxySecurityHeaders,
  buildProxyUpstreamHeaders,
} from '@/lib/server/proxy-headers';
import {
  MAX_BYPASS_RESPONSE_BYTES,
  readBoundedArrayBuffer,
} from '@/lib/server/response-bounds';

const LTN_BASE = 'https://ltn.gold-usergeneratedcontent.net';
const NULL_BODY_STATUSES = new Set([204, 205, 304]);

export async function GET(
  request: NextRequest,
  { params }: { params: Promise<{ path: string[] }> },
) {
  const { path } = await params;
  const targetPath = path.join('/');

  // Validate path to prevent traversal and unexpected requests
  // Allow spaces and common characters found in tag names (e.g. "blue archive")
  if (/\.\.|\/\/|\x00/.test(targetPath) || !/^[\w.\-/ ()':]+$/.test(targetPath)) {
    return NextResponse.json({ error: 'Invalid path' }, { status: 400 });
  }

  const url = new URL(request.url);
  // Re-encode path segments for upstream (Next.js decodes %20 → space in params)
  const encodedPath = targetPath.split('/').map(encodeURIComponent).join('/');
  const targetUrl = `${LTN_BASE}/${encodedPath}${url.search}`;

  const headers = buildProxyUpstreamHeaders(request.headers);

  try {
    const response = await bypassFetch(targetUrl, {
      headers,
      signal: AbortSignal.timeout(15000),
      maxBytes: MAX_BYPASS_RESPONSE_BYTES,
    });

    const isNullBody = NULL_BODY_STATUSES.has(response.status);
    // Read full body with an upper byte cap to avoid Content-Length mismatch
    // from gzip decompression and prevent OOM from oversized upstream responses.
    const body = isNullBody
      ? null
      : await readBoundedArrayBuffer(response, MAX_BYPASS_RESPONSE_BYTES);

    const responseHeaders = new Headers();
    const contentType = response.headers.get('Content-Type');
    if (contentType) responseHeaders.set('Content-Type', contentType);

    const contentRange = response.headers.get('Content-Range');
    if (contentRange) responseHeaders.set('Content-Range', contentRange);

    if (body !== null) {
      responseHeaders.set('Content-Length', String(body.byteLength));
    }
    responseHeaders.set('Access-Control-Allow-Origin', '*');
    responseHeaders.set('Cache-Control', 'public, max-age=3600');
    applyProxySecurityHeaders(responseHeaders);

    return new NextResponse(body, {
      status: response.status,
      headers: responseHeaders,
    });
  } catch {
    return NextResponse.json(
      { error: 'Proxy fetch failed' },
      { status: 502 },
    );
  }
}
