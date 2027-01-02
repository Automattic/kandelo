/**
 * Host TCP services: a program in the embedding host (the page, or the Node
 * process) answers the guest's TCP connections to one IPv4 address and
 * port. It is QEMU user networking's `guestfwd`: the guest dials an
 * ordinary address, and the connection ends in the host instead of on a
 * network.
 *
 * WHY a host service and not a member of a network session: a browser host
 * has no raw TCP, and a session member would turn the user's computer
 * into a session host (the Network panel would show it, and the computer could no
 * longer join someone else's session). A service is reachable only from
 * this computer's own guests, never from a session's other members.
 *
 * A service has one MessagePort to the kernel's Worker. Its connections share
 * it: each end has a `ServiceStream`, which says how much it still takes, so
 * neither side queues more than a window for a slow reader.
 */
import type { GuestTcpPeer, NetworkAddress, NetworkStreams } from "../shared/types";
import { ERRNO } from "../generated/abi";
import { EagainError } from "./eagain-error";
import type { SegmentPort } from "./remote-segment-port";

/**
 * The guest side of a service link whose program bound no address. A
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
  | { type: "open"; id: number; from: NetworkAddress; peer: GuestTcpPeer }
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

  /** The port is gone. The other side may have been done with it. */
  lose(): void {
    this.#broken ||= !(this.#ended && this.#stopped);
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
    private readonly onOpen?: (id: number, from: NetworkAddress, peer: GuestTcpPeer) => void,
  ) {
    this.closed = new Promise((resolve) => { this.#closed = resolve; });
    port.addEventListener("message", this.#take);
    // Node says when the other end is gone; a browser says so with a message.
    port.addEventListener("close", this.#gone);
  }

  /** Take messages, now that there is someone for them. */
  start(): void { this.port.start(); }

  get isOpen(): boolean { return this.#open; }

  readonly #gone = () => this.close("the service's port closed");
  readonly #take = ({ data }: { data: ServiceMessage }) => {
    if (data.type === "close") return this.close(data.reason);
    if (data.type === "open") return this.onOpen?.(data.id, data.from, data.peer);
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
    this.#port.start();
  }

  get closed(): Promise<string> { return this.#port.closed; }
  matches(addr: Uint8Array, port: number): boolean {
    return this.#port.isOpen && port === this.port && sameAddress(addr, this.address);
  }

  /** `source` is what the program bound. The kernel checked the address. */
  connect(handle: number, peer: GuestTcpPeer, source?: NetworkAddress): void {
    let port = source?.port ?? 0;
    if (port === 0) {
      port = HostTcpServiceLink.#nextClientPort;
      HostTcpServiceLink.#nextClientPort = port === 65535 ? 49152 : port + 1;
    }
    const chosen = source?.addr.some((byte) => byte !== 0) ? source.addr : HOST_TCP_SERVICE_CLIENT_ADDRESS;
    const local = { addr: new Uint8Array(chosen), port };
    this.#port.post({ type: "open", id: handle, from: local, peer });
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

  /** Close the service from the kernel's side (the computer is going away). */
  dispose(): void { this.#port.close("the computer closed the host TCP service"); }
}

/**
 * The kernel Worker's end of the connections that the embedder opens to
 * servers in the computer, each with a MessagePort of its own.
 */
export class EmbedderConnections implements NetworkStreams {
  readonly #connections = new Map<number, { port: ServicePort; stream: ServiceStream }>();

  constructor(private readonly changed: (handle: number) => void) {}

  has(handle: number): boolean { return this.#connections.has(handle); }
  add(handle: number, messages: SegmentPort): void {
    const port = new ServicePort(messages);
    this.#connections.set(handle, { port, stream: port.stream(1, () => this.changed(handle)) });
    port.start();
  }

  #stream(handle: number): ServiceStream {
    return (this.#connections.get(handle) ?? fail(ERRNO.ENOTCONN)).stream;
  }

  connectStatus(): number { return 0; }
  send(handle: number, data: Uint8Array): number { return this.#stream(handle).send(data); }
  recv(handle: number, maxLen: number): Uint8Array { return this.#stream(handle).recv(maxLen); }
  shutdown(handle: number, how: number): void { this.#stream(handle).shutdown(how); }
  close(handle: number, reset = false): void {
    const connection = this.#connections.get(handle);
    if (connection === undefined) return;
    this.#connections.delete(handle);
    if (reset) connection.stream.reset();
    else connection.stream.shutdown(2);
    connection.port.close("the program closed the connection");
  }
}

/** A message of one of the ports that share a Worker's own channel. */
export interface SharedPortMessage {
  type: "shared_port";
  port: number;
  data: unknown;
}

/**
 * Ports that share the channel between a Worker and its owner, one object at
 * each end. A message through a MessagePort of its own takes about four times
 * as long in WebKit and Firefox.
 */
export class SharedPorts {
  readonly #ports = new Map<number, (event: { data: unknown }) => void>();

  constructor(private readonly post: (message: SharedPortMessage, transfer: ArrayBuffer[]) => void) {}

  open(port: number): SegmentPort {
    return {
      postMessage: (data: unknown, transfer: ArrayBuffer[] = []) => this.post({ type: "shared_port", port, data }, transfer),
      addEventListener: (type, listener) => { if (type === "message") this.#ports.set(port, listener); },
      removeEventListener: (type) => { if (type === "message") this.#ports.delete(port); },
      start: () => {},
      close: () => { this.#ports.delete(port); },
    };
  }

  /** The other end sent something. Its last word may come after the port closed here. */
  take({ port, data }: SharedPortMessage): void { this.#ports.get(port)?.({ data }); }
}

/** A TCP connection with a program, as Web streams. */
export interface GuestTcpConnection {
  /** What the program sends; ends at its shutdown(SHUT_WR) or close. */
  readonly readable: ReadableStream<Uint8Array>;
  /** Bytes for the program. close() is a half-close (the program reads EOF). */
  readonly writable: WritableStream<Uint8Array>;
  /** Reset the connection now: the program sees ECONNRESET. */
  abort(): void;
}

/** The embedder's end of a connection that it opens to a server in the computer. */
export function embedderConnection(messages: SegmentPort): GuestTcpConnection {
  const port = new ServicePort(messages);
  const connection = webStreams(port, 1, () => port.close("the embedder closed the connection"));
  port.start();
  return connection;
}

/** `over` is called once both sides are done. */
function webStreams(port: ServicePort, id: number, over: () => void): GuestTcpConnection {
  let waiters: (() => void)[] = [];
  const wake = () => {
    const woken = waiters;
    waiters = [];
    for (const resolve of woken) resolve();
    if (stream.over) over();
  };
  const stream = port.stream(id, wake);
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
    port.settle(stream);
    if (stream.over) over();
  };
  const abort = () => {
    stream.reset();
    port.settle(stream);
    wake();
  };
  return {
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

/** One guest connection to a host service, as Web streams. */
export interface HostTcpConnection extends GuestTcpConnection {
  /** The guest's end of the connection. */
  readonly remote: { address: string; port: number };
  /** Process ID and effective user and group IDs at connect() time. */
  readonly peer: GuestTcpPeer;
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
    this.#port = new ServicePort(servicePort, (id, from, peer) => onConnection(this.#expose(id, from, peer)));
    this.#port.start();
  }

  get closed(): Promise<string> { return this.#port.closed; }
  close(): void { this.#port.close("the host closed the TCP service"); }

  #expose(id: number, from: NetworkAddress, peer: GuestTcpPeer): HostTcpConnection {
    const remote = { address: Array.from(from.addr).join("."), port: from.port };
    return { remote, peer, ...webStreams(this.#port, id, () => {}) };
  }
}
