import { ERRNO } from "../generated/abi";
import type { GuestTcpPeer, NetworkAddress, NetworkIO, NetworkStreams, UdpDatagram, UdpReceiveTarget } from "../types";
import {
  HostTcpServiceLink, isReservedHostTcpServiceAddress, parseHostTcpServiceAddress, validHostTcpServicePort,
} from "./host-tcp-service";
import type { SegmentPort } from "./remote-segment-port";

const fail = (errno: number, message = `network errno ${errno}`): never => {
  throw Object.assign(new Error(message), { errno });
};

/**
 * A machine's way out, with the embedder's own TCP services on it
 * (host-tcp-service.ts). They take precedence over `outside`, the way to the
 * internet, as a more specific route would. A machine without either still
 * gets this, because a service can be added while programs run.
 */
export class ServiceNetwork implements NetworkIO {
  changed?: (handle: number) => void;
  readonly #services = new Map<number, HostTcpServiceLink>();
  /** Guest connections to a service, and the service they belong to. */
  readonly #handles = new Map<number, HostTcpServiceLink>();
  #lastService = 0;

  constructor(private readonly outside?: NetworkIO) {
    if (outside) outside.changed = (handle) => this.changed?.(handle);
  }

  /**
   * Answer guest connects to `address`:`port` with the embedder's service on
   * `servicePort`. The service ends when either side closes its port.
   */
  add(address: unknown, port: unknown, servicePort: SegmentPort): number {
    try {
      const parsed = Array.isArray(address) ? parseHostTcpServiceAddress(address) : fail(ERRNO.EINVAL);
      if (!validHostTcpServicePort(port)) return fail(ERRNO.EINVAL, `invalid host TCP service port: ${String(port)}`);
      if (parsed[0] === 10 && parsed[1] === 89 && parsed[2] === 0) {
        fail(ERRNO.EADDRNOTAVAIL, "the network session's subnet cannot carry a host TCP service");
      }
      if (this.#serviceFor(parsed, port)) {
        fail(ERRNO.EADDRINUSE, `a host TCP service already answers ${parsed.join(".")}:${port}`);
      }
      const id = ++this.#lastService;
      const link = new HostTcpServiceLink(parsed, port, servicePort, (handle) => this.changed?.(handle));
      this.#services.set(id, link);
      void link.closed.then(() => this.#services.delete(id));
      return id;
    } catch (error) {
      servicePort.close();
      throw error;
    }
  }

  /** Close every service (the machine is going away). */
  dispose(): void {
    for (const link of [...this.#services.values()]) link.dispose();
    this.#services.clear();
  }

  #serviceFor(addr: Uint8Array, port: number): HostTcpServiceLink | undefined {
    for (const service of this.#services.values()) if (service.matches(addr, port)) return service;
    return undefined;
  }

  /** Who carries a connection. */
  #carrier(handle: number): NetworkStreams {
    return this.#handles.get(handle) ?? this.outside ?? fail(ERRNO.ENOTCONN);
  }

  get localAddress(): Uint8Array | undefined { return this.outside?.localAddress; }
  get localNetmask(): Uint8Array | undefined { return this.outside?.localNetmask; }

  connect(handle: number, addr: Uint8Array, port: number, source?: NetworkAddress, peer?: GuestTcpPeer): void {
    const service = this.#serviceFor(addr, port);
    if (service) {
      if (peer === undefined) return fail(ERRNO.EACCES);
      service.connect(handle, peer, source);
      this.#handles.set(handle, service);
      return;
    }
    // Without a service, the browser would accept the connect in its fetch
    // backend and Node would try to dial the reserved address on the host.
    if (isReservedHostTcpServiceAddress(addr) || !this.outside) return fail(ERRNO.ECONNREFUSED);
    this.outside.connect(handle, addr, port, source);
  }

  connectStatus(handle: number): number { return this.#carrier(handle).connectStatus(handle); }
  send(handle: number, data: Uint8Array): number { return this.#carrier(handle).send(handle, data); }
  recv(handle: number, maxLen: number): Uint8Array { return this.#carrier(handle).recv(handle, maxLen); }
  localEndpoint(handle: number): NetworkAddress {
    return this.#carrier(handle).localEndpoint?.(handle) ?? fail(ERRNO.EOPNOTSUPP);
  }
  shutdown(handle: number, how: number): void {
    const carrier = this.#carrier(handle);
    if (!carrier.shutdown) return fail(ERRNO.EOPNOTSUPP);
    carrier.shutdown(handle, how);
  }
  close(handle: number, reset = false): void {
    this.#carrier(handle).close(handle, reset);
    this.#handles.delete(handle);
  }

  getaddrinfo(hostname: string): Uint8Array {
    return this.outside?.getaddrinfo(hostname) ?? fail(ERRNO.ENOENT);
  }

  ownsTcpListener(addr: Uint8Array): boolean { return this.outside?.ownsTcpListener?.(addr) === true; }

  udpSourceAddress(destination: Uint8Array): Uint8Array | number {
    return this.outside?.udpSourceAddress?.(destination) ?? ERRNO.ENETUNREACH;
  }

  bindUdp(id: string, addr: Uint8Array, port: number, target: UdpReceiveTarget): number {
    if (this.outside?.bindUdp) return this.outside.bindUdp(id, addr, port, target);
    // A socket for every address is the kernel's own. Another address is not
    // this machine's.
    return addr.every((octet) => octet === 0) ? 0 : ERRNO.EADDRNOTAVAIL;
  }

  unbindUdp(id: string): void { this.outside?.unbindUdp?.(id); }

  sendDatagram(datagram: UdpDatagram): number {
    return this.outside?.sendDatagram?.(datagram) ?? ERRNO.ENETUNREACH;
  }
}
