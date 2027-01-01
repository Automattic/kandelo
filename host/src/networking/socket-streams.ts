import type { Socket } from "node:net";
import { ERRNO } from "../generated/abi";
import type { NetworkAddress, NetworkStreams } from "../shared/types";
import { EagainError } from "./eagain-error";

/** How much a connection may hold that the kernel has not fetched. */
const MAX_UNREAD = 256 * 1024;
/** How much Node may hold that the network has not taken. */
const MAX_UNSENT = 1024 * 1024;

const fail = (errno: number): never => {
  throw Object.assign(new Error(`network errno ${errno}`), { errno });
};

/** The errno of a Node socket error; EIO if there is none for it. */
function errnoOf(error: Error): number {
  const code = (error as NodeJS.ErrnoException).code ?? "";
  return (ERRNO as Record<string, number>)[code] ?? ERRNO.EIO;
}

interface Stream {
  readonly socket: Socket;
  connected: boolean;
  ended: boolean;
  error: number;
  unread: Uint8Array[];
  unreadBytes: number;
  /** The kernel has more to send than there was room for. */
  full: boolean;
}

/**
 * The host system's sockets that carry a computer's connections, by the kernel's
 * number for each. The kernel fetches and hands over the data
 * (`crates/runtime-core/src/net_stream.rs`); `changed` tells it when there is
 * something to do.
 */
export class SocketStreams implements NetworkStreams {
  readonly #streams = new Map<number, Stream>();

  constructor(private readonly onChange: (handle: number) => void) {}

  private changed(handle: number): void {
    if (this.#streams.has(handle)) this.onChange(handle);
  }

  has(handle: number): boolean { return this.#streams.has(handle); }

  add(handle: number, socket: Socket, connected: boolean): void {
    // A client may be gone before the kernel took it on.
    const stream: Stream = {
      socket, connected, ended: socket.destroyed, error: socket.errored ? errnoOf(socket.errored) : 0,
      unread: [], unreadBytes: 0, full: false,
    };
    this.#streams.set(handle, stream);
    if (stream.ended) this.changed(handle);
    socket.on("connect", () => { stream.connected = true; this.changed(handle); });
    socket.on("data", (data: Buffer) => {
      stream.unread.push(data);
      stream.unreadBytes += data.length;
      if (stream.unreadBytes >= MAX_UNREAD) socket.pause();
      this.changed(handle);
    });
    socket.on("end", () => { stream.ended = true; this.changed(handle); });
    socket.on("error", (error) => { stream.error = errnoOf(error); this.changed(handle); });
    socket.on("close", () => { stream.ended = true; this.changed(handle); });
  }

  #stream(handle: number): Stream { return this.#streams.get(handle) ?? fail(ERRNO.ENOTCONN); }

  connectStatus(handle: number): number {
    const { connected, error, ended } = this.#stream(handle);
    if (error) return error;
    if (connected) return 0;
    return ended ? ERRNO.ECONNREFUSED : -ERRNO.EAGAIN;
  }

  send(handle: number, data: Uint8Array): number {
    const stream = this.#stream(handle);
    const { socket, error } = stream;
    if (error) return fail(error);
    if (!socket.writable) return fail(ERRNO.EPIPE);
    if (socket.writableLength >= MAX_UNSENT) {
      stream.full = true;
      throw new EagainError();
    }
    socket.write(data, () => {
      if (!stream.full || socket.writableLength > MAX_UNSENT / 2) return;
      stream.full = false;
      this.changed(handle);
    });
    return data.length;
  }

  recv(handle: number, maxLen: number): Uint8Array {
    const stream = this.#stream(handle);
    const next = stream.unread[0];
    if (next === undefined) {
      if (stream.error) return fail(stream.error);
      if (stream.ended) return new Uint8Array(0);
      throw new EagainError();
    }
    if (next.length <= maxLen) stream.unread.shift();
    else stream.unread[0] = next.subarray(maxLen);
    const given = next.subarray(0, maxLen);
    stream.unreadBytes -= given.length;
    if (stream.socket.isPaused() && stream.unreadBytes < MAX_UNREAD / 2) stream.socket.resume();
    return given;
  }

  localEndpoint(handle: number): NetworkAddress {
    const address = this.#stream(handle).socket.address();
    if (!("port" in address)) return fail(ERRNO.ENOTCONN);
    return { addr: new Uint8Array(address.address.split(".").map(Number)), port: address.port };
  }

  shutdown(handle: number, how: number): void {
    const stream = this.#stream(handle);
    if (how !== 1) {
      stream.unread = [];
      stream.unreadBytes = 0;
      // Whatever still comes is read, so that its end is seen.
      stream.socket.removeAllListeners("data");
      stream.socket.resume();
    }
    if (how !== 0) stream.socket.end();
  }

  close(handle: number, reset = false): void {
    const stream = this.#streams.get(handle);
    if (stream === undefined) return;
    this.#streams.delete(handle);
    if (stream.socket.destroyed) return;
    // `destroySoon` delivers what is queued before it ends the connection.
    if (reset) stream.socket.resetAndDestroy();
    else stream.socket.destroySoon();
  }
}
