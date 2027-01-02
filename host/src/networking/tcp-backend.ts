import * as net from "net";
import type { NetworkAddress, NetworkIO, UdpDatagram, UdpReceiveTarget } from "../shared/types";
import { NodeUdpNat } from "./node-udp-nat";
import { lookup } from "dns";
import { ERRNO } from "../generated/abi";
import { EagainError } from "./eagain-error";
import { SocketStreams } from "./socket-streams";

/**
 * Map a Node.js `dns.lookup` failure to the errno the private getaddrinfo
 * syscall carries to libc (`libc/musl-overlay/src/network/lookup_name.c`).
 *
 * `ENOENT` means the resolver answered that the name has no IPv4 address;
 * libc reports it as `EAI_NONAME`. Node folds the system resolver's
 * `EAI_NONAME` and `EAI_NODATA` into `ENOTFOUND`. Every other resolver
 * failure (`EAI_AGAIN`, `EAI_FAIL`, ...) is `EIO`, which libc reports as
 * `EAI_FAIL`. Node's negative libuv `errno` values are not kernel errnos and
 * must not be passed through.
 */
export function dnsLookupFailureErrno(err: { code?: unknown } | null | undefined): number {
  switch (err?.code) {
    case "ENOTFOUND":
    case "ENODATA":
      return 2; // ENOENT
    default:
      return 5; // EIO
  }
}

interface DnsEntry {
  result: Uint8Array | null;
  error: Error | null;
}

/**
 * The computer's own network, for a Node computer. Nothing here waits: this
 * thread also runs the kernel, and its event loop has to deliver what a call
 * would wait for.
 */
export class TcpNetworkBackend implements NetworkIO {
  changed?: (handle: number) => void;
  private readonly streams = new SocketStreams((handle) => this.changed?.(handle));
  private dns = new Map<string, DnsEntry>();
  private readonly udp: NodeUdpNat | undefined;

  /** `udp` also carries UDP beyond the computer; without it, that is refused. */
  constructor({ udp = false }: { udp?: boolean } = {}) {
    if (udp) this.udp = new NodeUdpNat();
  }

  get takesUdp(): boolean { return this.udp !== undefined; }
  bindUdp(id: string, port: number, target: UdpReceiveTarget): void { this.udp?.bind(id, port, target); }
  unbindUdp(id: string): void { this.udp?.unbind(id); }
  sendDatagram(datagram: UdpDatagram): number { return this.udp?.send(datagram) ?? ERRNO.EHOSTUNREACH; }

  connect(handle: number, addr: Uint8Array, port: number, source?: NetworkAddress): void {
    const ip = `${addr[0]}.${addr[1]}.${addr[2]}.${addr[3]}`;
    const socket = new net.Socket({ allowHalfOpen: true });
    this.streams.add(handle, socket, false);
    // A bound guest port is kept on the host side of the NAT; the guest's
    // address is its own, so the host chooses its real source address.
    socket.connect({port,host:ip,...(source?.port ? {localPort:source.port} : {})});
  }

  connectStatus(handle: number): number { return this.streams.connectStatus(handle); }
  send(handle: number, data: Uint8Array): number { return this.streams.send(handle, data); }
  recv(handle: number, maxLen: number): Uint8Array { return this.streams.recv(handle, maxLen); }
  shutdown(handle: number, how: number): void { this.streams.shutdown(handle, how); }
  close(handle: number, reset = false): void { this.streams.close(handle, reset); }

  /** The program never sees the computer's address, only the port. */
  localEndpoint(handle: number): NetworkAddress {
    return { addr: new Uint8Array(4), port: this.streams.localEndpoint(handle).port };
  }

  getaddrinfo(hostname: string): Uint8Array {
    // Atomics.wait would deadlock libuv's dns.lookup callback on the kernel
    // thread — same shape as connect/recv. Kick off async, throw EAGAIN,
    // pick up the cached result on the worker's next retry.
    let entry = this.dns.get(hostname);
    if (!entry) {
      entry = { result: null, error: null };
      this.dns.set(hostname, entry);
      const e = entry;
      lookup(hostname, 4, (err, address) => {
        if (err || !address) {
          const errno = dnsLookupFailureErrno(err ?? { code: "ENOTFOUND" });
          e.error = Object.assign(
            new Error(`getaddrinfo ${hostname}: ${err?.code ?? "ENOTFOUND"}`),
            { errno },
          );
        } else {
          const parts = address.split(".").map(Number);
          e.result = new Uint8Array(parts);
        }
        this.changed?.(0);
      });
    }
    if (entry.error) {
      this.dns.delete(hostname);
      throw entry.error;
    }
    if (entry.result) {
      const r = entry.result;
      this.dns.delete(hostname);
      return r;
    }
    throw new EagainError();
  }
}
