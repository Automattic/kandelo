import type { NetworkAddress, NetworkIO, UdpReceiveTarget } from "../types";
import { corsProxyFetchUrl } from "./cors-proxy-url";
import { fetchWithProxySession } from "./cors-proxy-session";
import { EagainError } from "./eagain-error";
import { EgressLink, SyntheticHostAddresses } from "./egress-link";
import { parseNumericIpv4Hostname, validateSyntheticDnsHostname } from "./hostname";
import {
  ERRNO,
  NET_GATEWAY_FETCH_BODY,
  NET_GATEWAY_FETCH_PROXIED,
  NET_GATEWAY_FETCH_UNCACHED,
  NET_GATEWAY_INITIAL_PAGES,
  NET_GATEWAY_MAX_PAGES,
} from "../generated/abi";

/** The CORS proxy of a browser machine; crates/kandelo-net/src/proxy.rs has the rules. */
export interface BrowserCorsProxyConfig {
  /** The address that a request's own address is appended to. */
  readonly url: string;
  readonly allowedRequestHeaderNames: readonly string[];
  /** Whether a plain GET without credentials may lose other headers. */
  readonly allowAnonymousGetHeaderOmission: boolean;
  /** A second request field this proxy reads a byte range from: a workaround
   *  for WP Cloud, which strips `Range` (`Config::range_alias` there). */
  readonly rangeRequestHeaderAlias?: string;
}

export interface WebGatewayOptions {
  corsProxy?: BrowserCorsProxyConfig;
  onCorsProxyDiagnostic?: (message: string) => void;
  /** Names that stand for a web address. */
  dnsAliases?: Record<string, string>;
  /** Maximum unprocessed HTTP request bytes per connection. */
  maxRequestBytes?: number;
}

interface GatewayExports {
  gn_input(length: number): number;
  gn_output(): number;
  gn_configure(length: number): number;
  gn_certificate(): number;
  gn_connect(connection: number, port: number, length: number): number;
  gn_send(connection: number, length: number): number;
  gn_receive(connection: number, room: number, peek: number): number;
  gn_readiness(connection: number): number;
  gn_close(connection: number, reset: number): number;
  gn_response(id: number, status: number, hasBody: number, length: number): number;
  gn_body(id: number, length: number): number;
  gn_end(id: number): number;
  gn_failed(id: number, length: number): number;
}

interface WebRequest {
  readonly abort: AbortController;
  reader?: ReadableStreamDefaultReader<Uint8Array>;
}

const DEFAULT_MAX_REQUEST_BYTES = 256 * 1024 * 1024;
const MSG_PEEK = 0x0002;
const encoder = new TextEncoder();
const decoder = new TextDecoder();

/** A record of the gateway module (crates/kandelo-net/src/fields.rs). */
function record(fields: readonly (number | string | Uint8Array)[]): Uint8Array {
  const parts = fields.map((field) => typeof field === "string" ? encoder.encode(field) : field);
  const out = new Uint8Array(parts.reduce<number>(
    (total, part) => total + 4 + (typeof part === "number" ? 0 : part.length), 0));
  const view = new DataView(out.buffer);
  let at = 0;
  for (const part of parts) {
    view.setUint32(at, typeof part === "number" ? part : part.length, true);
    at += 4;
    if (typeof part !== "number") {
      out.set(part, at);
      at += part.length;
    }
  }
  return out;
}

/**
 * The internet of a browser machine. The gateway module (crates/kandelo-net)
 * is the far end of every guest connection: it speaks TLS and HTTP with the
 * program and decides which web requests to make. This class makes them.
 */
export class WebGateway implements NetworkIO {
  // The guest sees fetch as a NAT gateway on its own link (egress-link.ts).
  readonly #egress = new EgressLink();
  readonly #addresses = new SyntheticHostAddresses();
  readonly #requests = new Map<number, WebRequest>();
  /** How often each open connection got something new to read. */
  readonly #changes = new Map<number, bigint>();
  #memory!: WebAssembly.Memory;
  #module!: GatewayExports;

  constructor(private readonly options: WebGatewayOptions = {}) {}

  /**
   * Start the module, which the kernel carries, with certificates of its own.
   * Returns the one that programs have to trust. No connection can be made
   * before.
   */
  start(module: WebAssembly.Module): string {
    const { corsProxy: proxy, dnsAliases, maxRequestBytes, onCorsProxyDiagnostic } = this.options;
    const memory = this.#memory = new WebAssembly.Memory({
      initial: NET_GATEWAY_INITIAL_PAGES, maximum: NET_GATEWAY_MAX_PAGES,
    });
    const env = {
      memory,
      gn_fetch: (id: number, flags: number, pointer: number, length: number) => {
        void this.#fetch(id, flags, this.#copy(pointer, length));
        return 0;
      },
      gn_read: (id: number) => { void this.#read(id); return 0; },
      gn_cancel: (id: number) => { this.#cancel(id); return 0; },
      gn_changed: (handle: number) => {
        // A closed connection may still have requests on their way.
        const changes = this.#changes.get(handle);
        if (changes !== undefined) this.#changes.set(handle, changes + 1n);
        return 0;
      },
      gn_diagnostic: (pointer: number, length: number) => {
        onCorsProxyDiagnostic?.(decoder.decode(this.#copy(pointer, length)));
        return 0;
      },
      gn_random: (pointer: number, length: number) => {
        crypto.getRandomValues(new Uint8Array(memory.buffer, pointer, length));
        return 0;
      },
    };
    this.#module = new WebAssembly.Instance(module, { env }).exports as unknown as GatewayExports;
    const aliases = Object.entries(dnsAliases ?? {});
    const wrong = this.#module.gn_configure(this.#give(record([
      maxRequestBytes ?? DEFAULT_MAX_REQUEST_BYTES,
      aliases.length, ...aliases.flat(),
      ...(proxy === undefined ? [] : [
        proxy.url, Number(proxy.allowAnonymousGetHeaderOmission), proxy.rangeRequestHeaderAlias ?? "",
        proxy.allowedRequestHeaderNames.length, ...proxy.allowedRequestHeaderNames,
      ]),
    ])));
    if (wrong !== 0) throw new TypeError(decoder.decode(this.#output(wrong)));
    return decoder.decode(this.#output(this.#module.gn_certificate()));
  }

  get localAddress(): Uint8Array { return this.#egress.localAddress; }
  get localNetmask(): Uint8Array { return this.#egress.localNetmask; }
  udpSourceAddress(destination: Uint8Array): Uint8Array { return this.#egress.udpSourceAddress(destination); }
  bindUdp(id: string, addr: Uint8Array, port: number, target: UdpReceiveTarget): number {
    return this.#egress.bindUdp(id, addr, port, target);
  }
  unbindUdp(id: string): void { this.#egress.unbindUdp(id); }
  sendDatagram(): number { return this.#egress.sendDatagram(); }

  /** The NAT side of a stream: this machine's address and the port it holds. */
  localEndpoint(handle: number): NetworkAddress { return this.#egress.streamEndpoint(handle); }

  getaddrinfo(hostname: string): Uint8Array {
    const literal = parseNumericIpv4Hostname(hostname);
    if (literal) return literal;
    validateSyntheticDnsHostname(hostname, this.options.dnsAliases);
    return this.#addresses.resolve(hostname);
  }

  connect(handle: number, addr: Uint8Array, port: number, source?: NetworkAddress): void {
    this.#egress.openStream(handle, source);
    const hostname = this.#addresses.hostname(addr) ?? addr.join(".");
    this.#changes.set(handle, 1n);
    this.#result(this.#module.gn_connect(handle, port, this.#give(encoder.encode(hostname))));
  }

  connectStatus(handle: number): number { return this.#changes.has(handle) ? 0 : ERRNO.ENOTCONN; }

  send(handle: number, data: Uint8Array): number {
    return this.#result(this.#module.gn_send(handle, this.#give(data)));
  }

  recv(handle: number, room: number, flags: number): Uint8Array {
    return this.#output(this.#result(this.#module.gn_receive(handle, room, flags & MSG_PEEK)));
  }

  readiness(handle: number): number { return this.#result(this.#module.gn_readiness(handle)); }

  /** Sending never waits, so only what can be read changes. */
  readinessGeneration(handle: number, direction: number): bigint {
    const changes = this.#changes.get(handle);
    return changes === undefined ? -1n : direction === 0 ? changes : 1n;
  }

  close(handle: number, reset = false): void {
    if (!this.#changes.delete(handle)) return;
    this.#egress.closeStream(handle);
    this.#module.gn_close(handle, Number(reset));
  }

  async #fetch(id: number, flags: number, fields: Uint8Array): Promise<void> {
    const request: WebRequest = { abort: new AbortController() };
    this.#requests.set(id, request);
    try {
      // The module is still running; whatever happens is reported afterwards.
      await undefined;
      if (!this.#requests.has(id)) return;
      const view = new DataView(fields.buffer);
      let at = 0;
      const number = () => { at += 4; return view.getUint32(at - 4, true); };
      const bytes = () => { const length = number(); at += length; return fields.slice(at - length, at); };
      const text = () => decoder.decode(bytes());
      const method = text();
      const url = text();
      const headers = new Headers();
      for (let left = number(); left > 0; left--) headers.append(text(), text());
      const init: RequestInit = { method, headers, signal: request.abort.signal };
      if (flags & NET_GATEWAY_FETCH_BODY) init.body = bytes() as Uint8Array<ArrayBuffer>;
      if (flags & NET_GATEWAY_FETCH_UNCACHED) init.cache = "no-store";
      const response = await (flags & NET_GATEWAY_FETCH_PROXIED
        ? fetchWithProxySession(corsProxyFetchUrl(this.options.corsProxy!.url, url), init, (input, sent) => fetch(input, sent))
        : fetch(url, init));
      if (!this.#requests.has(id)) {
        void response.body?.cancel().catch(() => {});
        return;
      }
      request.reader = response.body?.getReader();
      const received = [...response.headers];
      this.#module.gn_response(id, response.status, Number(request.reader !== undefined),
        this.#give(record([response.statusText, received.length, ...received.flat()])));
    } catch (error) {
      this.#fail(id, error);
    }
  }

  async #read(id: number): Promise<void> {
    try {
      const { done, value } = await this.#requests.get(id)!.reader!.read();
      if (!this.#requests.has(id)) return;
      if (!done) {
        this.#module.gn_body(id, this.#give(value));
      } else {
        this.#requests.delete(id);
        this.#module.gn_end(id);
      }
    } catch (error) {
      this.#fail(id, error);
    }
  }

  #cancel(id: number): void {
    const request = this.#requests.get(id);
    this.#requests.delete(id);
    request?.abort.abort();
    void request?.reader?.cancel().catch(() => {});
  }

  #fail(id: number, error: unknown): void {
    if (this.#requests.delete(id)) this.#module.gn_failed(id, this.#give(encoder.encode(String(error))));
  }

  /** Writes what the next call reads, and returns its length. */
  #give(data: Uint8Array): number {
    const pointer = this.#module.gn_input(data.length);
    if (pointer === 0) throw Object.assign(new Error("ENOBUFS"), { errno: 105 });
    new Uint8Array(this.#memory.buffer, pointer, data.length).set(data);
    return data.length;
  }

  #copy(pointer: number, length: number): Uint8Array {
    return new Uint8Array(this.#memory.buffer, pointer, length).slice();
  }

  #output(length: number): Uint8Array { return this.#copy(this.#module.gn_output(), length); }

  #result(value: number): number {
    if (value === -11) throw new EagainError();
    if (value < 0) throw Object.assign(new Error(`network gateway: errno ${-value}`), { errno: -value });
    return value;
  }
}
