/**
 * HTTP requests from the host to a server in the machine or its session.
 *
 * The kernel speaks HTTP with the server
 * (`crates/runtime-core/src/host_request.rs`): here is what the host exchanges
 * with it. Bodies are held whole, and each request has a connection of its own.
 */

import { ERRNO, HOST_REQUEST_WIRE } from "../generated/abi";

export interface HttpRequest {
  /** HTTP method, e.g. "GET", "POST". */
  method: string;
  /** Request-target — what goes after the method on the request line, e.g.
   * `/foo?x=1`. Typically a path; absolute URLs work for proxy-style requests
   * but the in-kernel server determines the routing. */
  url: string;
  /** Header name → value. Header names are sent verbatim. If
   *  `Content-Length` is missing and `body` is non-empty, it's added
   *  automatically. If `Connection` is missing, `Connection: close` is
   *  added so the server closes the response cleanly. */
  headers: Record<string, string>;
  /** Optional request body. */
  body: Uint8Array | null;
}

export interface HttpResponse {
  /** Numeric HTTP status code, e.g. 200. */
  status: number;
  /** Response headers, with `Transfer-Encoding: chunked` stripped if the
   *  body was already de-chunked here. */
  headers: Record<string, string>;
  /** Decoded response body. */
  body: Uint8Array;
}

/** Options for {@link CentralizedKernelWorker.sendHttpRequest}. */
export interface SendHttpRequestOptions {
  /** Time to wait for a complete response before bailing with status 504.
   *  Defaults to 60 seconds. */
  timeoutMs?: number;
  /** A member of the session, by name or address. Without it, this machine. */
  hostname?: string;
  /** The largest response to accept, with its headers. */
  maxResponseBytes?: number;
}

const encoder = new TextEncoder();
const decoder = new TextDecoder();

/** A request without its body, as `wasm_posix_shared::host_request_wire` has it. */
export function describeHttpRequest(request: HttpRequest): Uint8Array {
  const parts = [request.method, request.url, ...Object.entries(request.headers).flat()];
  if (parts.some((part) => part.includes("\0"))) throw new Error("HTTP request holds a zero byte");
  return encoder.encode(parts.map((part) => `${part}\0`).join(""));
}

/** The response that the kernel gave in `pieces`. */
export function readHttpResponse(pieces: Uint8Array[]): HttpResponse {
  const bytes = concatChunks(pieces);
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const { status, fieldsLength, fields } = HOST_REQUEST_WIRE;
  const bodyAt = fields + view.getUint32(fieldsLength, true);
  const words = decoder.decode(bytes.subarray(fields, bodyAt)).split("\0");
  const headers: [string, string][] = [];
  for (let at = 0; at + 1 < words.length; at += 2) headers.push([words[at]!, words[at + 1]!]);
  return {
    status: view.getUint32(status, true),
    headers: Object.fromEntries(headers),
    body: bytes.slice(bodyAt),
  };
}

export function httpRequestFailure(port: number, errno: number, hostname?: string): Error {
  switch (errno) {
    case ERRNO.ECONNREFUSED: return new Error(hostname === undefined
      ? `No in-kernel listener for port ${port}` : `No server on port ${port} of ${hostname}`);
    case ERRNO.ENOBUFS: return new Error("in-kernel HTTP admission queue is full");
    case ERRNO.EPROTO: return new Error(`the server on port ${port} sent no valid HTTP response`);
    case ERRNO.EINVAL: return new Error("the HTTP request is malformed");
    default: return new Error(`HTTP request to port ${port} failed with errno ${errno}`);
  }
}

function concatChunks(chunks: Uint8Array[]): Uint8Array {
  const out = new Uint8Array(chunks.reduce((total, chunk) => total + chunk.length, 0));
  let at = 0;
  for (const chunk of chunks) {
    out.set(chunk, at);
    at += chunk.length;
  }
  return out;
}
