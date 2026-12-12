import { ERRNO } from "../generated/abi";
import type { HttpHeaderOccurrence } from "./browser-cors-proxy";

interface HttpRequestHead {
  method: string;
  path: string;
  version: string;
  headers: HttpHeaderOccurrence[];
  bodyStart: number;
  contentLength: number;
  chunked: boolean;
}

const LF = 0x0a;
const CR = 0x0d;

function invalidRequest(message: string): Error {
  return Object.assign(new Error(message), { errno: ERRNO.EPROTO });
}

/**
 * Parse the request head before converting it into a Fetch request.
 * RFC 9112 §2.2 permits accepting a bare LF as a line ending. Admit either
 * convention for a complete head and reject mixed endings and bare CR.
 */
export function readHttpRequestHead(buffer: Uint8Array): HttpRequestHead | null {
  const firstLineEnd = buffer.indexOf(LF);
  if (firstLineEnd < 0) return null;
  const crlf = buffer[firstLineEnd - 1] === CR;
  let lineStart = 0;
  for (let lf = firstLineEnd; lf >= 0; lf = buffer.indexOf(LF, lineStart)) {
    const precededByCr = buffer[lf - 1] === CR;
    const lineEnd = precededByCr ? lf - 1 : lf;
    if (precededByCr !== crlf || buffer.subarray(lineStart, lineEnd).includes(CR)) {
      throw invalidRequest("Invalid HTTP request line ending");
    }
    if (lineEnd === lineStart) {
      const separator = crlf ? "\r\n" : "\n";
      const headerBytes = buffer.subarray(0, lineStart - separator.length);
      const [requestLine, ...lines] = new TextDecoder().decode(headerBytes).split(separator);
      const [method, path, version] = requestLine.split(" ");
      if (!method || !path || !version) {
        throw invalidRequest("Incomplete HTTP request line");
      }
      const headers: HttpHeaderOccurrence[] = [];
      for (const line of lines) {
        const colon = line.indexOf(":");
        if (colon > 0) {
          headers.push([line.slice(0, colon).trim(), line.slice(colon + 1).trim()]);
        }
      }
      const lengths = headers
        .filter(([name]) => name.toLowerCase() === "content-length")
        .flatMap(([, value]) => value.split(",").map((length) => length.trim()));
      const contentLength = lengths.length === 0 ? 0 : Number(lengths[0]);
      const chunked = headers.some(([name, value]) =>
        name.toLowerCase() === "transfer-encoding"
        && value.split(",").some((coding) => coding.trim().toLowerCase() === "chunked")
      );
      if (!Number.isSafeInteger(contentLength)
        || lengths.some((value) => !/^\d+$/.test(value) || Number(value) !== contentLength)
        || (chunked && lengths.length !== 0)) {
        throw invalidRequest("Conflicting or invalid HTTP request body length");
      }
      return { method, path, version, headers, bodyStart: lf + 1, contentLength, chunked };
    }
    lineStart = lf + 1;
  }
  return null;
}
