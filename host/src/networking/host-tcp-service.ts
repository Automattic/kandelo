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
 * A service has one MessagePort to the kernel's Worker. Its connections share
 * it: each end has a `ServiceStream`, which says how much it still takes, so
 * neither side queues more than a window for a slow reader.
 */
import type { GuestTcpPeer, NetworkAddress, NetworkStreams } from "../types";
import { ERRNO } from "../generated/abi";
import { EagainError } from "./eagain-error";
import type { SegmentPort } from "./remote-segment-port";

/**
 * The guest side of every service link, as getsockname() reports it. A
 * TEST-NET-1 address (RFC 5737): it never routes anywhere, so it cannot be
 * mistaken for a real interface.
 */
export const HOST_TCP_SERVICE_CLIENT_ADDRESS = Object.freeze([192, 0, 2, 2]);

/** How much one side may send before the other has read it. */
const WINDOW_BYTES = 256 * 1024;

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
    fail(ERRNO.EINVAL, `invalid host TCP service address: ${String(address)}`);
  }
  if (octets[0] === 0 || octets[0] === 127 || octets[0] >= 224) {
    fail(ERRNO.EINVAL, `a host TCP service cannot use ${octets.join(".")}`);
  }
  return new Uint8Array(octets);
}

export function validHostTcpServicePort(port: unknown): port is number {
  return Number.isInteger(port) && Number(port) >= 1 && Number(port) <= 65535;
}

const sameAddress = (a: ArrayLike<number>, b: ArrayLike<number>) =>
  a.length === b.length && Array.from(a).every((value, index) => value === b[index]);

type StreamMessage =
  | { type: "data"; id: number; bytes: Uint8Array }
  /** The reader took this much; there is room for as much again. */
  | { type: "taken"; id: number; count: number }
  /** The sender is done; the reader is; the connection is broken. */
  | { type: "end" | "stop" | "reset"; id: number };
type ServiceMessage =
  | StreamMessage
  | { type: "open"; id: number; port: number; peer: GuestTcpPeer }
  | { type: "close"; reason: string };

/** One end of a connection to a service. */
class ServiceStream {
  #unread: Uint8Array[] = [];
  #room = WINDOW_BYTES;
  /** A send found no room. */
  #full = false;
  /** Read here, and not yet reported to the other side. */
  #taken = 0;
  /** What the other side did. */
  #ended = false;
  #stopped = false;
  /** What this side did. */
  #finished = false;
  #done = false;
  #broken = false;

  constructor(
    readonly id: number,
    private readonly post: (message: StreamMessage) => void,
    readonly changed: () => void,
  ) {}

  /** Both sides are done, or one broke it. */
  get over(): boolean {
    return this.#broken || (this.#finished && this.#done && this.#ended && this.#stopped);
  }

  take(message: StreamMessage): void {
    switch (message.type) {
      case "data": if (!this.#done) this.#unread.push(message.bytes); break;
      case "taken":
        this.#room += message.count;
        if (!this.#full) return;
        this.#full = false;
        break;
      case "end": this.#ended = true; break;
      case "stop": this.#stopped = true; break;
      case "reset": this.#broken = true; break;
    }
    this.changed();
  }

  send(data: Uint8Array): number {
    if (this.#broken) return fail(ERRNO.ECONNRESET);
    if (this.#finished || this.#stopped) return fail(ERRNO.EPIPE);
    const count = Math.min(data.length, this.#room);
    this.#full = count < data.length;
    if (count === 0) throw new EagainError();
    this.#room -= count;
    this.post({ type: "data", id: this.id, bytes: data.slice(0, count) });
    return count;
  }

  recv(maxLen: number): Uint8Array {
    const next = this.#unread[0];
    if (next === undefined || this.#done) {
      if (this.#broken) return fail(ERRNO.ECONNRESET);
      if (this.#ended || this.#done) return new Uint8Array(0);
      throw new EagainError();
    }
    if (next.length <= maxLen) this.#unread.shift();
    else this.#unread[0] = next.subarray(maxLen);
    const given = next.subarray(0, maxLen);
    this.#taken += given.length;
    // A sender out of room has sent a whole window, so this is always reached.
    if (this.#taken >= WINDOW_BYTES / 2 && !this.#broken) {
      this.post({ type: "taken", id: this.id, count: this.#taken });
      this.#taken = 0;
    }
    return given;
  }

  shutdown(how: number): void {
    if (how !== 0 && !this.#finished) {
      this.#finished = true;
      if (!this.#broken) this.post({ type: "end", id: this.id });
    }
    if (how !== 1 && !this.#done) {
      this.#done = true;
      this.#unread = [];
      if (!this.#broken) this.post({ type: "stop", id: this.id });
    }
  }

  reset(): void {
    if (this.over) return;
    this.#broken = true;
    this.#unread = [];
    this.post({ type: "reset", id: this.id });
  }

  /** The port is gone. */
  lose(): void {
    this.#broken = true;
    this.changed();
  }
}

/** The connections of a service at one end of its port. */
class ServicePort {
  readonly streams = new Map<number, ServiceStream>();
  readonly closed: Promise<string>;
  #open = true;
  #closed!: (reason: string) => void;

  constructor(
    private readonly port: SegmentPort,
    private readonly onOpen?: (id: number, port: number, peer: GuestTcpPeer) => void,
  ) {
    this.closed = new Promise((resolve) => { this.#closed = resolve; });
    port.addEventListener("message", this.#take);
    // Node says when the other end is gone; a browser says so with a message.
    port.addEventListener("close", this.#gone);
    port.start();
  }

  get isOpen(): boolean { return this.#open; }

  readonly #gone = () => this.close("the service's port closed");
  readonly #take = ({ data }: { data: ServiceMessage }) => {
    if (data.type === "close") return this.close(data.reason);
    if (data.type === "open") return this.onOpen?.(data.id, data.port, data.peer);
    const stream = this.streams.get(data.id);
    stream?.take(data);
    this.settle(stream);
  };

  /** Forget a connection once both sides are done with it. */
  settle(stream: ServiceStream | undefined): void {
    if (stream?.over) this.streams.delete(stream.id);
  }

  post(message: ServiceMessage): void {
    if (this.#open) this.port.postMessage(message, message.type === "data" ? [message.bytes.buffer as ArrayBuffer] : []);
  }

  stream(id: number, changed: () => void): ServiceStream {
    const stream = new ServiceStream(id, (message) => this.post(message), changed);
    this.streams.set(id, stream);
    return stream;
  }

  close(reason: string): void {
    if (!this.#open) return;
    this.post({ type: "close", reason });
    this.#open = false;
    this.port.removeEventListener("message", this.#take);
    this.port.removeEventListener("close", this.#gone);
    this.port.close();
    const lost = [...this.streams.values()];
    this.streams.clear();
    for (const stream of lost) stream.lose();
    this.#closed(reason);
  }
}

/**
 * The kernel Worker's end of one service. `ServiceNetwork` sends guest
 * connections to `address`:`port` here.
 */
export class HostTcpServiceLink implements NetworkStreams {
  readonly #port: ServicePort;
  readonly #streams = new Map<number, { stream: ServiceStream; local: NetworkAddress }>();
  static #nextClientPort = 49152;

  constructor(
    readonly address: Uint8Array,
    readonly port: number,
    servicePort: SegmentPort,
    private readonly changed: (handle: number) => void,
  ) {
    this.#port = new ServicePort(servicePort);
  }

  get closed(): Promise<string> { return this.#port.closed; }
  matches(addr: Uint8Array, port: number): boolean {
    return this.#port.isOpen && port === this.port && sameAddress(addr, this.address);
  }

  connect(handle: number, peer: GuestTcpPeer, source?: NetworkAddress): void {
    if (source && !sameAddress(source.addr, [0, 0, 0, 0]) && !sameAddress(source.addr, HOST_TCP_SERVICE_CLIENT_ADDRESS)) {
      fail(ERRNO.EADDRNOTAVAIL);
    }
    let port = source?.port ?? 0;
    if (port === 0) {
      port = HostTcpServiceLink.#nextClientPort;
      HostTcpServiceLink.#nextClientPort = port === 65535 ? 49152 : port + 1;
    }
    this.#port.post({ type: "open", id: handle, port, peer });
    const local = { addr: new Uint8Array(HOST_TCP_SERVICE_CLIENT_ADDRESS), port };
    this.#streams.set(handle, { stream: this.#port.stream(handle, () => this.changed(handle)), local });
  }

  #get(handle: number) { return this.#streams.get(handle) ?? fail(ERRNO.ENOTCONN); }

  connectStatus(handle: number): number { return this.#streams.has(handle) ? 0 : ERRNO.ENOTCONN; }
  send(handle: number, data: Uint8Array): number { return this.#get(handle).stream.send(data); }
  recv(handle: number, maxLen: number): Uint8Array { return this.#get(handle).stream.recv(maxLen); }
  localEndpoint(handle: number): NetworkAddress { return this.#get(handle).local; }
  shutdown(handle: number, how: number): void { this.#get(handle).stream.shutdown(how); }
  close(handle: number, reset = false): void {
    const stream = this.#streams.get(handle)?.stream;
    if (stream === undefined) return;
    this.#streams.delete(handle);
    if (reset) stream.reset();
    else stream.shutdown(2);
    this.#port.settle(stream);
  }

  /** Close the service from the kernel's side (the machine is going away). */
  dispose(): void { this.#port.close("the machine closed the host TCP service"); }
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

/** The embedder's end of one service. It owns `servicePort`. */
export class HostTcpServiceEndpoint implements HostTcpService {
  readonly address: string;
  readonly #port: ServicePort;

  constructor(
    address: Uint8Array,
    readonly port: number,
    servicePort: SegmentPort,
    onConnection: (connection: HostTcpConnection) => void,
  ) {
    this.address = Array.from(address).join(".");
    this.#port = new ServicePort(servicePort, (id, clientPort, peer) => onConnection(this.#expose(id, clientPort, peer)));
  }

  get closed(): Promise<string> { return this.#port.closed; }
  close(): void { this.#port.close("the host closed the TCP service"); }

  #expose(id: number, clientPort: number, peer: GuestTcpPeer): HostTcpConnection {
    let waiters: (() => void)[] = [];
    const wake = () => {
      const woken = waiters;
      waiters = [];
      for (const resolve of woken) resolve();
    };
    const stream = this.#port.stream(id, wake);
    /** Do something with the stream as soon as it does not have to wait. */
    const when = async <T>(act: () => T): Promise<T> => {
      for (;;) {
        try {
          return act();
        } catch (error) {
          if (errnoOf(error) !== ERRNO.EAGAIN) throw error;
          await new Promise<void>((resolve) => waiters.push(resolve));
        }
      }
    };
    const finish = (how: number) => {
      stream.shutdown(how);
      this.#port.settle(stream);
    };
    const abort = () => {
      stream.reset();
      this.#port.settle(stream);
      wake();
    };
    return {
      remote: { address: HOST_TCP_SERVICE_CLIENT_ADDRESS.join("."), port: clientPort },
      peer,
      readable: new ReadableStream<Uint8Array>({
        pull: async (controller) => {
          const data = await when(() => stream.recv(WINDOW_BYTES));
          if (data.length > 0) return controller.enqueue(data);
          controller.close();
          finish(0);
        },
        cancel: () => finish(0),
      }, { highWaterMark: 0 }),
      writable: new WritableStream<Uint8Array>({
        write: async (chunk) => {
          for (let sent = 0; sent < chunk.length;) sent += await when(() => stream.send(chunk.subarray(sent)));
        },
        close: () => finish(1),
        abort,
      }),
      abort,
    };
  }
}
