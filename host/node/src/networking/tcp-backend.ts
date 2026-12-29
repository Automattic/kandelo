import * as net from "net";
import type { NetworkAddress, NetworkIO, UdpDatagram, UdpReceiveTarget } from "../../../src/types";
import { EgressLink } from "../../../src/networking/egress-link";
import { NodeUdpNat } from "./node-udp-nat";
import { lookup } from "dns";
import { EagainError } from "../../../src/networking/eagain-error";
import { parseNumericIpv4Hostname, validateDnsHostname } from "../../../src/networking/hostname";
import { SocketStreams } from "../../../src/networking/socket-streams";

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
 * The computer's own network, for a Node machine. Nothing here waits: this
 * thread also runs the kernel, and its event loop has to deliver what a call
 * would wait for.
 */
export class TcpNetworkBackend implements NetworkIO {
  changed?: (handle: number) => void;
  private readonly streams = new SocketStreams((handle) => this.changed?.(handle));
  private dns = new Map<string, DnsEntry>();
  // The guest sees the host's sockets as a NAT gateway on its own link
  // (egress-link.ts); it never sees the host's real addresses.
  private readonly egress = new EgressLink();
  private readonly udp: NodeUdpNat | undefined;

  /** `udp` also carries UDP beyond the machine; without it, that is refused. */
  constructor({ udp = false }: { udp?: boolean } = {}) {
    if (udp) this.udp = new NodeUdpNat(this.egress.localAddress);
  }

  get localAddress(): Uint8Array { return this.egress.localAddress; }
  get localNetmask(): Uint8Array { return this.egress.localNetmask; }
  udpSourceAddress(destination: Uint8Array): Uint8Array { return this.egress.udpSourceAddress(destination); }
  bindUdp(id: string, addr: Uint8Array, port: number, target: UdpReceiveTarget): number {
    const result = this.egress.bindUdp(id, addr, port, target);
    if (result === 0) this.udp?.bind(id, port, target);
    return result;
  }
  unbindUdp(id: string): void { this.udp?.unbind(id); this.egress.unbindUdp(id); }
  sendDatagram(datagram: UdpDatagram): number {
    return this.udp ? this.udp.send(datagram) : this.egress.sendDatagram();
  }

  connect(handle: number, addr: Uint8Array, port: number, source?: NetworkAddress): void {
    if (!this.egress.ownsSource(source)) throw Object.assign(new Error("EADDRNOTAVAIL"), { errno: 99 });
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

  /** This machine's side of the NAT: its own address, the host's port. */
  localEndpoint(handle: number): NetworkAddress {
    return { addr: this.egress.localAddress, port: this.streams.localEndpoint(handle).port };
  }

  getaddrinfo(hostname: string): Uint8Array {
    const literalIp = parseNumericIpv4Hostname(hostname);
    if (literalIp) return literalIp;
    validateDnsHostname(hostname);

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
