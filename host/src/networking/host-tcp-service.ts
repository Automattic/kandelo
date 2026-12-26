/**
 * Host TCP services: a program in the embedding host (the page, or the Node
 * process) answers the guest's TCP connections to one IPv4 address and
 * port. It is QEMU user networking's `guestfwd`: the guest dials an
 * ordinary address, and the connection ends in the host instead of on a
 * network.
 *
 * WHY a host service and not a member of a network session: a browser host
 * has no raw TCP, and a session member would turn the user's machine into
 * a session host (the Network panel would show it, and the machine could no
 * longer join someone else's session). A service is reachable only from
 * this machine's own guests, never from a session's other members.
 *
 * WHY the session's TCP engine on both ends: a service connection is a
 * flow-controlled byte stream with half-close and reset, which
 * `RemoteTcpEngine` already implements and the kernel already reads
 * readiness from. The kernel worker runs one engine per service as the
 * connecting side; the embedder runs one as the listening side; the two
 * exchange `remote-tcp-codec` frames over a MessagePort, bounded and
 * acknowledged by `SegmentPortBridge`. Neither side copies the protocol.
 *
 * Kernel-host contract: this is host platform I/O, as `NetworkIO` backends
 * are. The kernel still decides POSIX readiness from the facts the engine
 * reports (`runtime_core::net_readiness`).
 */
import { RemoteTcpEngine } from "./remote-tcp";
import {
  REMOTE_TCP_DATA_BYTES,
  REMOTE_TCP_HEADER_BYTES,
  TCP_FRAME,
  decodeRemoteTcp,
  encodeRemoteTcp,
} from "./remote-tcp-codec";
import { SegmentPortBridge, type SegmentPort } from "./remote-segment-port";
import type { GuestTcpPeer, NetworkAddress, TcpConnectionPeer } from "../types";

/** The largest frame on a service port: one full data frame. */
export const HOST_TCP_SERVICE_FRAME_BYTES = REMOTE_TCP_HEADER_BYTES + REMOTE_TCP_DATA_BYTES;

/**
 * The guest side of every service link, as getsockname() reports it. A
 * TEST-NET-1 address (RFC 5737): it never routes anywhere, so it cannot be
 * mistaken for a real interface.
 */
export const HOST_TCP_SERVICE_CLIENT_ADDRESS = Object.freeze([192, 0, 2, 2]);

const GUEST_TCP_PEER_BYTES = 3 * Uint32Array.BYTES_PER_ELEMENT;
const EAGAIN = 11;
const EACCES = 13;
const EINVAL = 22;
const ECONNREFUSED = 111;

const fail = (errno: number, message?: string): never => {
  throw Object.assign(new Error(message ?? `network errno ${errno}`), { errno });
};
const errnoOf = (error: unknown): number | undefined => {
  const errno = (error as { errno?: unknown })?.errno;
  return Number.isInteger(errno) ? errno as number : undefined;
};

/** Only a registered host service can answer TCP at this TEST-NET-1 address. */
export function isReservedHostTcpServiceAddress(address: Uint8Array): boolean {
  return address.length === 4 && address[0] === 192 && address[1] === 0
    && address[2] === 2 && address[3] === 1;
}

/** Parse a dotted IPv4 service address; reject wildcard, loopback, multicast and broadcast. */
export function parseHostTcpServiceAddress(address: string | ArrayLike<number>): Uint8Array {
  const octets = typeof address === "string"
    ? (/^(?:\d{1,3}\.){3}\d{1,3}$/.test(address) ? address.split(".").map(Number) : [])
    : Array.from(address);
  if (octets.length !== 4 || octets.some((octet) => !Number.isInteger(octet) || octet < 0 || octet > 255)) {
    fail(EINVAL, `invalid host TCP service address: ${String(address)}`);
  }
  if (octets[0] === 0 || octets[0] === 127 || octets[0] >= 224) {
    fail(EINVAL, `a host TCP service cannot use ${octets.join(".")}`);
  }
  return new Uint8Array(octets);
}

export function validHostTcpServicePort(port: unknown): port is number {
  return Number.isInteger(port) && Number(port) >= 1 && Number(port) <= 65535;
}

const sameAddress = (a: ArrayLike<number>, b: ArrayLike<number>) =>
  a.length === b.length && Array.from(a).every((value, index) => value === b[index]);

function openBridge(port: SegmentPort): SegmentPortBridge {
  return new SegmentPortBridge({ port, maxPayload: 0, maxControlBytes: HOST_TCP_SERVICE_FRAME_BYTES });
}

/**
 * The kernel worker's end of one service: the connecting engine. The
 * session network routes guest connects to `address`:`port` here and
 * forwards the handle's operations.
 */
export class HostTcpServiceLink {
  private readonly bridge: SegmentPortBridge;
  private readonly engine: RemoteTcpEngine;
  private open = true;
  private readonly closeListeners = new Set<() => void>();

  constructor(readonly id: number, readonly address: Uint8Array, readonly port: number, servicePort: SegmentPort) {
    this.bridge = openBridge(servicePort);
    this.engine = new RemoteTcpEngine(new Uint8Array(HOST_TCP_SERVICE_CLIENT_ADDRESS), {
      send: (frame) => this.bridge.send("tcp", encodeRemoteTcp(frame)),
      maxData: () => REMOTE_TCP_DATA_BYTES,
      canSend: () => this.bridge.canSend("tcp", HOST_TCP_SERVICE_FRAME_BYTES),
      failed: (reason) => this.bridge.close(reason),
    });
    this.bridge.onFrame((kind, frame, release) => {
      try {
        if (kind !== "tcp") throw new Error("a host TCP service sent a non-TCP frame");
        this.engine.receive(decodeRemoteTcp(frame));
      } finally { release(); }
    });
    this.bridge.onWritable(() => this.engine.writable());
    this.bridge.onClose(() => {
      // The embedder closed the service, or broke its protocol: its streams
      // reset, and the address stops answering.
      this.open = false;
      this.engine.dispose();
      for (const listener of [...this.closeListeners]) listener();
      this.closeListeners.clear();
    });
  }

  get isOpen(): boolean { return this.open; }
  matches(addr: Uint8Array, port: number): boolean { return this.open && port === this.port && sameAddress(addr, this.address); }
  onClosed(listener: () => void): void {
    if (!this.open) queueMicrotask(listener);
    else this.closeListeners.add(listener);
  }

  connect(handle: number, addr: Uint8Array, port: number, peer: GuestTcpPeer, source?: NetworkAddress): void {
    if (!this.open) fail(ECONNREFUSED);
    const { pid, uid, gid } = peer;
    // Only the private service port carries this opening envelope. Keep the
    // encoded TCP frame identical to the one the session network uses.
    this.engine.connect(handle, { addr: addr.slice(), port }, source, (frame) => {
      const tcp = encodeRemoteTcp(frame);
      const opening = new Uint8Array(GUEST_TCP_PEER_BYTES + tcp.byteLength);
      const header = new DataView(opening.buffer);
      header.setUint32(0, pid);
      header.setUint32(4, uid);
      header.setUint32(8, gid);
      opening.set(tcp, GUEST_TCP_PEER_BYTES);
      return this.bridge.send("control", opening);
    });
  }
  has(handle: number): boolean { return this.engine.has(handle); }
  connection(handle: number): TcpConnectionPeer & { status: number; local: NetworkAddress } {
    return this.engine.connection(handle);
  }
  close(handle: number, reset = false): void { this.engine.close(handle, reset); }
  /** Close the service from the kernel's side (the machine is going away). */
  dispose(): void { this.bridge.close("the machine closed the host TCP service"); }
}

/** One guest connection to a host service, as Web streams. */
export interface HostTcpConnection {
  /** The guest's end of the connection. */
  readonly remote: { address: string; port: number };
  /** Process ID and effective user and group IDs at connect() time. */
  readonly peer: GuestTcpPeer;
  /** What the guest sends; ends at the guest's shutdown(SHUT_WR) or close. */
  readonly readable: ReadableStream<Uint8Array>;
  /** Bytes for the guest. close() is a half-close (the guest reads EOF). */
  readonly writable: WritableStream<Uint8Array>;
  /** Reset the connection now: the guest sees ECONNRESET. */
  abort(): void;
}

/** What `serveHostTcp()` returns to the embedder. */
export interface HostTcpService {
  readonly address: string;
  readonly port: number;
  /** Settles with the reason once the service is closed, from either side. */
  readonly closed: Promise<string>;
  /** Unregister the service and reset its open connections. */
  close(): void;
}

/**
 * The embedder's end of one service: the listening engine, with each
 * accepted connection exposed as streams. It owns `servicePort`.
 */
export class HostTcpServiceEndpoint implements HostTcpService {
  readonly address: string;
  readonly closed: Promise<string>;
  private readonly bridge: SegmentPortBridge;
  private readonly engine: RemoteTcpEngine<GuestTcpPeer>;
  private waiters: (() => void)[] = [];

  constructor(
    address: Uint8Array,
    readonly port: number,
    servicePort: SegmentPort,
    onConnection: (connection: HostTcpConnection) => void,
  ) {
    this.address = Array.from(address).join(".");
    this.bridge = openBridge(servicePort);
    this.engine = new RemoteTcpEngine<GuestTcpPeer>(address.slice(), {
      send: (frame) => this.bridge.send("tcp", encodeRemoteTcp(frame)),
      maxData: () => REMOTE_TCP_DATA_BYTES,
      canSend: () => this.bridge.canSend("tcp", HOST_TCP_SERVICE_FRAME_BYTES),
      failed: (reason) => this.bridge.close(reason),
    });
    this.closed = new Promise((resolve) => this.bridge.onClose((reason) => {
      this.engine.dispose();
      this.wake();
      resolve(reason);
    }));
    this.bridge.onFrame((kind, message, release) => {
      try {
        if (kind === "control") {
          if (message.byteLength !== GUEST_TCP_PEER_BYTES + REMOTE_TCP_HEADER_BYTES) {
            throw new Error("invalid host TCP opening message length");
          }
          const frame = decodeRemoteTcp(message.subarray(GUEST_TCP_PEER_BYTES));
          const header = new DataView(message.buffer, message.byteOffset, GUEST_TCP_PEER_BYTES);
          const peer = { pid: header.getUint32(0), uid: header.getUint32(4), gid: header.getUint32(8) };
          if (frame.kind !== TCP_FRAME.open || peer.pid === 0) {
            throw new Error("invalid host TCP opening message");
          }
          this.engine.receive(frame, peer);
        } else {
          if (kind !== "tcp") throw new Error("the kernel sent a non-TCP frame to a host TCP service");
          const frame = decodeRemoteTcp(message);
          if (frame.kind === TCP_FRAME.open) throw new Error("host TCP opening message lacks peer identity");
          this.engine.receive(frame);
        }
      } finally { release(); this.wake(); }
    });
    this.bridge.onWritable(() => { this.engine.writable(); this.wake(); });
    const result = this.engine.listen("service", address, port, {
      accept: (peer, _local, remote, identity) => {
        if (identity === undefined) return EACCES;
        const connection = this.expose(peer, remote, identity);
        // After the engine admits the stream: the callback may start I/O.
        queueMicrotask(() => onConnection(connection));
        return 0;
      },
    });
    if (result !== 0) { this.bridge.close("the host TCP service could not listen"); fail(result); }
  }

  close(): void { this.bridge.close("the host closed the TCP service"); }

  /** Resolves at the next frame, link credit or close: when a peer's state may have changed. */
  private activity(): Promise<void> { return new Promise((resolve) => this.waiters.push(resolve)); }
  private wake(): void {
    const waiters = this.waiters;
    this.waiters = [];
    for (const resolve of waiters) resolve();
  }

  private expose(peer: TcpConnectionPeer, remote: NetworkAddress, identity: GuestTcpPeer): HostTcpConnection {
    let readDone = false;
    let writeDone = false;
    // Both directions finished: retire the stream with an orderly close.
    const settle = () => { if (readDone && writeDone) peer.close(); };
    const readable = new ReadableStream<Uint8Array>({
      pull: async (controller) => {
        for (;;) {
          try {
            const data = peer.recv(REMOTE_TCP_DATA_BYTES, 0);
            if (data.length) { controller.enqueue(data); return; }
            readDone = true; controller.close(); settle(); return;
          } catch (error) {
            if (errnoOf(error) === EAGAIN) { await this.activity(); continue; }
            readDone = true; controller.error(error); return;
          }
        }
      },
      cancel: () => {
        readDone = true;
        try { peer.shutdown(0); } catch { /* already reset */ }
        settle();
      },
    }, { highWaterMark: 0 });
    const writable = new WritableStream<Uint8Array>({
      write: async (chunk) => {
        let offset = 0;
        while (offset < chunk.length) {
          try { offset += peer.send(chunk.subarray(offset), 0); }
          catch (error) {
            if (errnoOf(error) === EAGAIN) { await this.activity(); continue; }
            throw error;
          }
        }
      },
      close: () => {
        writeDone = true;
        try { peer.shutdown(1); } catch { /* already reset */ }
        settle();
      },
      abort: () => { writeDone = readDone = true; peer.abort(); },
    });
    return {
      remote: { address: Array.from(remote.addr).join("."), port: remote.port },
      peer: identity,
      readable,
      writable,
      abort: () => { writeDone = readDone = true; peer.abort(); this.wake(); },
    };
  }
}
