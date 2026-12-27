import { notifyReadiness, readinessGeneration } from "./readiness-generation";
/**
 * The internet of a browser machine.
 *
 * A guest's connection ends in this Worker. The gateway module speaks HTTP
 * with the program and answers its requests with fetch() (web-gateway.ts). On
 * port 443 the program speaks TLS around that: this class takes it off with
 * the vendored WordPress Playground TLS 1.2 library, as a server whose
 * certificate the machine's own CA has signed.
 *
 * TLS processing is asynchronous (Web Crypto). It meets the kernel's calls
 * through EAGAIN and a later retry.
 */

import type { NetworkAddress, NetworkIO, UdpReceiveTarget } from "../types";
import { EgressLink, SyntheticHostAddresses } from "./egress-link";
import { ERRNO, NET_READINESS } from "../generated/abi";
import { EagainError } from "./eagain-error";
import {
  parseNumericIpv4Hostname,
  validateSyntheticDnsHostname,
} from "./hostname";
import { TLS_1_2_Connection } from "./tls/1_2/connection";
import {
  generateCertificate,
  certificateToPEM,
  type GeneratedCertificate,
} from "./tls/certificates";
import { WebGateway, type WebGatewayOptions } from "./web-gateway";

const MSG_PEEK = 0x0002;
const TLS_RECEIVE_HIGH_WATER_MARK = 128 * 1024;
const TLS_RECEIVE_LOW_WATER_MARK = TLS_RECEIVE_HIGH_WATER_MARK / 2;

interface TlsConnectionState {
  hostname: string;
  tls: TlsMitmConnection;
  /** Writer for clientEnd.upstream.writable — feeds encrypted data from program */
  clientUpstreamWriter: WritableStreamDefaultWriter<Uint8Array>;
  /** Writer for serverEnd.downstream.writable — sends plaintext responses */
  serverDownstreamWriter: WritableStreamDefaultWriter<Uint8Array>;
  /** Encrypted data from TLS engine, waiting to be returned to program via recv() */
  clientDownstreamBuf: Uint8Array;
  resumeClientDownstream?: () => void;
  /** The gateway's answer is being written to the TLS engine. */
  answering: boolean;
  /** Whether the TLS connection has been closed */
  closed: boolean;
  /** Error from the handshake or the request */
  error: Error | null;
}

/** A guest connection; `tls` is absent where the program speaks plain HTTP. */
interface ConnectionState {
  tls?: TlsConnectionState;
}

// ------------------------------------------------------------------ helpers

function resumeTlsDownstream(conn: TlsConnectionState): void {
  const resume = conn.resumeClientDownstream;
  conn.resumeClientDownstream = undefined;
  resume?.();
}

function concatBuffers(a: Uint8Array, b: Uint8Array): Uint8Array {
  const result = new Uint8Array(a.length + b.length);
  result.set(a);
  result.set(b, a.length);
  return result;
}

// ------------------------------------------------------------------ backend

/** The slice of the TLS 1.2 server engine the MITM path drives. Kept as an
 *  injection seam so tests can exercise the connect → request → response →
 *  recv loop deterministically without a real handshake. */
export interface TlsMitmConnection {
  clientEnd: {
    upstream: { writable: WritableStream<Uint8Array> };
    downstream: { readable: ReadableStream<Uint8Array> };
  };
  serverEnd: {
    upstream: { readable: ReadableStream<Uint8Array> };
    downstream: { writable: WritableStream<Uint8Array> };
  };
  TLSHandshake(certificatePrivateKey: CryptoKey, certificatesDER: Uint8Array[]): Promise<void>;
  close(): Promise<void>;
}

export interface TlsNetworkBackendOptions extends WebGatewayOptions {
  /** Factory for the MITM TLS engine. Defaults to a real TLS 1.2 server
   *  connection; tests override it to drive the loop deterministically. */
  createTlsConnection?: () => TlsMitmConnection;
}

export class TlsNetworkBackend implements NetworkIO {
  private connections = new Map<number, ConnectionState>();
  // The guest sees fetch as a NAT gateway on its own link (egress-link.ts).
  private readonly egress = new EgressLink();
  private readonly addresses = new SyntheticHostAddresses();
  private gateway!: WebGateway;

  // MITM CA state
  private caKeyPair: CryptoKeyPair | null = null;
  private caCert: GeneratedCertificate | null = null;
  private caCertPEM = "";
  private initialized = false;

  constructor(private readonly options: TlsNetworkBackendOptions = {}) {}

  /**
   * Set up the gateway, from the module that the kernel carries, and the CA.
   * No connection can be made before.
   */
  async init(gateway: WebAssembly.Module): Promise<void> {
    if (this.initialized) return;
    this.gateway = new WebGateway(gateway, this.options, (handle) => {
      const conn = this.connections.get(handle);
      if (conn?.tls) void this.answerTls(handle, conn.tls);
      else if (conn) notifyReadiness(conn, 0);
    });
    this.caCert = await generateCertificate({
      subject: {
        commonName: "WASM POSIX MITM CA",
        organizationName: "WASM POSIX Kernel",
      },
      basicConstraints: { ca: true },
      keyUsage: { keyCertSign: true, cRLSign: true },
    });
    this.caKeyPair = this.caCert.keyPair;
    this.caCertPEM = certificateToPEM(this.caCert.certificate);
    this.initialized = true;
  }

  /**
   * Returns the PEM-encoded CA certificate for installing in the VFS.
   * Programs' OpenSSL will trust certificates signed by this CA.
   */
  getCACertPEM(): string {
    return this.caCertPEM;
  }

  // ---- NetworkIO implementation ----

  get localAddress(): Uint8Array { return this.egress.localAddress; }
  get localNetmask(): Uint8Array { return this.egress.localNetmask; }
  udpSourceAddress(destination: Uint8Array): Uint8Array { return this.egress.udpSourceAddress(destination); }
  bindUdp(id: string, addr: Uint8Array, port: number, target: UdpReceiveTarget): number { return this.egress.bindUdp(id, addr, port, target); }
  unbindUdp(id: string): void { this.egress.unbindUdp(id); }
  sendDatagram(): number { return this.egress.sendDatagram(); }

  /** The NAT side of a stream: this machine's address and the port it holds. */
  localEndpoint(handle: number): NetworkAddress {
    if (!this.connections.has(handle)) throw Object.assign(new Error("ENOTCONN"), { errno: 107 });
    return this.egress.streamEndpoint(handle);
  }

  getaddrinfo(hostname: string): Uint8Array {
    const literalIp = parseNumericIpv4Hostname(hostname);
    if (literalIp) return literalIp;
    validateSyntheticDnsHostname(hostname, this.options.dnsAliases);
    return this.addresses.resolve(hostname);
  }

  connect(handle: number, addr: Uint8Array, port: number, source?: NetworkAddress): void {
    this.egress.openStream(handle, source);
    const hostname = this.addresses.hostname(addr) ?? Array.from(addr).join(".");

    this.gateway.connect(handle, hostname, port);
    const conn: ConnectionState = {};
    this.connections.set(handle, conn);
    if (port === 443) conn.tls = this.connectTls(handle, conn, hostname);
  }

  connectStatus(handle: number): number {
    return this.connections.has(handle) ? 0 : 107; // 107 = ENOTCONN
  }

  send(handle: number, data: Uint8Array, _flags: number): number {
    const conn = this.connection(handle);
    return conn.tls ? this.tlsSend(conn, conn.tls, data) : this.gateway.send(handle, data);
  }

  recv(handle: number, maxLen: number, flags: number): Uint8Array {
    const { tls } = this.connection(handle);
    const peek = (flags & MSG_PEEK) !== 0;
    return tls ? this.tlsRecv(tls, maxLen, peek) : this.gateway.receive(handle, maxLen, peek);
  }

  close(handle: number, reset = false): void {
    this.egress.closeStream(handle);
    const conn = this.connections.get(handle);
    if (!conn) return;
    this.connections.delete(handle);
    this.gateway.close(handle, reset);
    if (conn.tls) {
      this.markTlsClosed(conn, conn.tls);
      conn.tls.tls.close().catch(() => {});
    }
  }

  private connection(handle: number): ConnectionState {
    const conn = this.connections.get(handle);
    if (!conn) throw Object.assign(new Error("ENOTCONN"), { errno: ERRNO.ENOTCONN });
    return conn;
  }

  // ---- TLS MITM ----

  private markTlsClosed(conn: ConnectionState, tls: TlsConnectionState): void {
    tls.closed = true;
    resumeTlsDownstream(tls);
    notifyReadiness(conn);
  }

  private connectTls(handle: number, owner: ConnectionState, hostname: string): TlsConnectionState {
    const tls = this.options.createTlsConnection?.() ?? new TLS_1_2_Connection();
    const conn: TlsConnectionState = {
      hostname,
      tls,
      clientUpstreamWriter: tls.clientEnd.upstream.writable.getWriter(),
      serverDownstreamWriter: tls.serverEnd.downstream.writable.getWriter(),
      clientDownstreamBuf: new Uint8Array(0),
      answering: false,
      closed: false,
      error: null,
    };

    // Background reader: encrypted data FROM TLS engine → buffer for recv()
    const downstreamReader = tls.clientEnd.downstream.readable.getReader();
    (async () => {
      try {
        while (!conn.closed) {
          if (conn.clientDownstreamBuf.length >= TLS_RECEIVE_HIGH_WATER_MARK) {
            // Let the TLS writer and fetch body reader feel the guest's
            // backpressure instead of accumulating the whole response here.
            await new Promise<void>(resolve => { conn.resumeClientDownstream = resolve; });
            continue;
          }
          const { value, done } = await downstreamReader.read();
          if (done || conn.closed) break;
          if (value && value.length > 0) {
            conn.clientDownstreamBuf = concatBuffers(conn.clientDownstreamBuf, value);
            notifyReadiness(owner, 0);
          }
        }
      } catch {
        // Stream closed or errored — normal during teardown
      } finally {
        // Reported as EOF only here, once the last ciphertext record has been
        // buffered. Closing the connection right after the response is written
        // races the async encryption pump: recv() could observe conn.closed
        // with an empty buffer and return a premature 0-byte EOF.
        if (conn.closed) await downstreamReader.cancel().catch(() => {});
        downstreamReader.releaseLock();
        this.markTlsClosed(owner, conn);
      }
    })();

    // Background reader: decrypted plaintext FROM TLS engine → the gateway
    const upstreamReader = tls.serverEnd.upstream.readable.getReader();
    (async () => {
      try {
        for (;;) {
          const { value, done } = await upstreamReader.read();
          if (done || !this.connections.has(handle)) return;
          try {
            this.gateway.send(handle, value);
          } catch (error) {
            conn.error = error as Error;
            this.markTlsClosed(owner, conn);
            tls.close().catch(() => {});
            return;
          }
        }
      } catch {
        // Stream closed or errored — normal during teardown
      }
    })();

    // Generate server cert and start TLS handshake (async, fire-and-forget)
    this.startHandshake(conn).catch((err) => {
      if (!conn.closed) conn.error = err;
      this.markTlsClosed(owner, conn);
    });
    return conn;
  }

  /** Writes what the gateway answers to the TLS engine, which encrypts it. */
  private async answerTls(handle: number, conn: TlsConnectionState): Promise<void> {
    if (conn.answering) return;
    conn.answering = true;
    try {
      // The gateway is still running when it says that something changed.
      await undefined;
      while (this.connections.has(handle)) {
        const bytes = this.gateway.receive(handle, TLS_RECEIVE_HIGH_WATER_MARK, false);
        if (bytes.length === 0) {
          await conn.serverDownstreamWriter.close();
          return;
        }
        await conn.serverDownstreamWriter.write(bytes);
      }
    } catch (error) {
      // EAGAIN: the rest of the answer is still to come. Otherwise the
      // connection is ending, and its readers report that.
      if (!(error instanceof EagainError)) return;
    }
    conn.answering = false;
  }

  private async startHandshake(conn: TlsConnectionState): Promise<void> {
    if (!this.caKeyPair || !this.caCert) {
      throw new Error("CA not initialized — call init() first");
    }

    // Generate a server certificate for this hostname, signed by our CA
    const serverCert = await generateCertificate(
      {
        subject: { commonName: conn.hostname },
        issuer: this.caCert.tbsDescription.subject,
        subjectAltNames: { dnsNames: [conn.hostname] },
        keyUsage: { digitalSignature: true, keyEncipherment: true },
        extKeyUsage: { serverAuth: true },
        basicConstraints: { ca: false },
      },
      this.caKeyPair,
    );

    // Start TLS handshake — this awaits ClientHello from the program
    await conn.tls.TLSHandshake(
      serverCert.keyPair.privateKey,
      [serverCert.certificate, this.caCert.certificate],
    );
  }

  private tlsSend(owner: ConnectionState, conn: TlsConnectionState, data: Uint8Array): number {
    if (conn.closed && !conn.error) {
      // Connection closed cleanly (e.g. SSL_shutdown) — silently accept
      return data.length;
    }
    if (conn.error) {
      throw conn.error;
    }

    // Write encrypted data from program into TLS engine's client upstream.
    // The write is queued in the stream's internal buffer and processed
    // asynchronously by the TLS engine (microtasks + Web Crypto).
    conn.clientUpstreamWriter.write(new Uint8Array(data)).catch(() => {
      // Ignore write errors on closed connections (e.g. SSL_shutdown close_notify)
      if (!conn.closed) this.markTlsClosed(owner, conn);
    });

    return data.length;
  }

  private tlsRecv(conn: TlsConnectionState, maxLen: number, peek: boolean): Uint8Array {
    if (conn.error) throw conn.error;

    // Check if we have encrypted data buffered from the TLS engine
    if (conn.clientDownstreamBuf.length > 0) {
      const n = Math.min(maxLen, conn.clientDownstreamBuf.length);
      const result = conn.clientDownstreamBuf.slice(0, n);
      if (!peek) {
        conn.clientDownstreamBuf = conn.clientDownstreamBuf.subarray(n);
        if (conn.clientDownstreamBuf.length <= TLS_RECEIVE_LOW_WATER_MARK) {
          resumeTlsDownstream(conn);
        }
      }
      return result;
    }

    // No data yet — if connection is closed, return EOF
    if (conn.closed) {
      return new Uint8Array(0);
    }

    // Otherwise, throw EAGAIN so the kernel retries after yielding the event
    // loop (allowing TLS stream processing and Web Crypto to run).
    throw new EagainError();
  }

  /**
   * Report what each transport makes observable. No POSIX readiness decision
   * is made here — `runtime_core::net_readiness` makes it.
   */
  readinessGeneration(handle: number, direction: number): bigint {
    const conn = this.connections.get(handle);
    return conn ? readinessGeneration(conn, direction) : -1n;
  }

  readiness(handle: number): number {
    const { tls: conn } = this.connection(handle);
    if (!conn) return this.gateway.readiness(handle);
    let facts = 0;
    if (conn.error) facts |= NET_READINESS.ERROR;
    if (conn.clientDownstreamBuf.length > 0) facts |= NET_READINESS.RECV_READY;
    if (conn.closed && conn.clientDownstreamBuf.length === 0) {
      facts |= NET_READINESS.RECV_EOF | NET_READINESS.HANGUP;
    }
    return facts | (conn.closed ? NET_READINESS.SEND_CLOSED : NET_READINESS.SEND_READY);
  }
}
