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

const TAG_INDEX_BASE = 'https://tagindex.hitomi.la';
const NULL_BODY_STATUSES = new Set([204, 205, 304]);

export async function GET(
  request: NextRequest,
  { params }: { params: Promise<{ path: string[] }> },
) {
  const { path } = await params;
  if (
    !Array.isArray(path) ||
    path.length === 0 ||
    path.some((seg) => !seg || seg === '.' || seg === '..')
  ) {
    return NextResponse.json({ error: 'Invalid path' }, { status: 400 });
  }
  const targetPath = path.join('/');

  // Validate path to prevent traversal and unexpected requests
  if (/\.\.|\/\/|\x00/.test(targetPath) || !/^[\w.\-/]+$/.test(targetPath)) {
    return NextResponse.json({ error: 'Invalid path' }, { status: 400 });
  }

  const targetUrl = `${TAG_INDEX_BASE}/${targetPath}`;

  const headers = buildProxyUpstreamHeaders(request.headers);

  try {
    const response = await bypassFetch(targetUrl, {
      headers,
      signal: AbortSignal.timeout(15000),
      maxBytes: MAX_BYPASS_RESPONSE_BYTES,
    });
    const isNullBody = NULL_BODY_STATUSES.has(response.status);
    const body = isNullBody
      ? null
      : await readBoundedArrayBuffer(response, MAX_BYPASS_RESPONSE_BYTES);

    const responseHeaders = new Headers();
    const contentType = response.headers.get('Content-Type');
    if (contentType) responseHeaders.set('Content-Type', contentType);
    if (body !== null) {
      responseHeaders.set('Content-Length', String(body.byteLength));
    }
    responseHeaders.set('Access-Control-Allow-Origin', '*');
    responseHeaders.set('Cache-Control', 'public, max-age=300');
    applyProxySecurityHeaders(responseHeaders);

    return new NextResponse(body, {
      status: response.status,
      headers: responseHeaders,
    });
  } catch {
    return NextResponse.json(
      { error: 'Tag index proxy fetch failed' },
      { status: 502 },
    );
  }
}
