import { ERRNO, NET_READINESS } from "../generated/abi";
import type { GuestTcpPeer, NetworkAddress, NetworkIO, UdpDatagram, UdpReceiveTarget } from "../types";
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
  readonly #services = new Map<number, HostTcpServiceLink>();
  /** Guest connections to a service, and the service they belong to. */
  readonly #handles = new Map<number, HostTcpServiceLink>();
  #lastService = 0;

  constructor(private readonly outside?: NetworkIO) {}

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
      const link = new HostTcpServiceLink(id, parsed, port, servicePort);
      this.#services.set(id, link);
      link.onClosed(() => this.#services.delete(id));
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

  /** A service connection, `null` once its service closed under it, or `undefined` for others. */
  #connection(handle: number) {
    const link = this.#handles.get(handle);
    return link && (link.has(handle) ? link.connection(handle) : null);
  }

  get localAddress(): Uint8Array | undefined { return this.outside?.localAddress; }
  get localNetmask(): Uint8Array | undefined { return this.outside?.localNetmask; }

  connect(handle: number, addr: Uint8Array, port: number, source?: NetworkAddress, peer?: GuestTcpPeer): void {
    const service = this.#serviceFor(addr, port);
    if (service) {
      if (peer === undefined) return fail(ERRNO.EACCES);
      service.connect(handle, addr, port, peer, source);
      this.#handles.set(handle, service);
      return;
    }
    // Without a service, the browser would accept the connect in its fetch
    // backend and Node would try to dial the reserved address on the host.
    if (isReservedHostTcpServiceAddress(addr) || !this.outside) return fail(ERRNO.ECONNREFUSED);
    this.outside.connect(handle, addr, port, source);
  }

  connectStatus(handle: number): number {
    const connection = this.#connection(handle);
    if (connection !== undefined) return connection?.status ?? ERRNO.ECONNRESET;
    return this.outside?.connectStatus(handle) ?? ERRNO.ENOTCONN;
  }

  /** The service connection or the way out that a handle belongs to. */
  #owner(handle: number) {
    const connection = this.#connection(handle);
    if (connection === null) return fail(ERRNO.ECONNRESET);
    return connection ?? fail(ERRNO.ENOTCONN);
  }

  send(handle: number, data: Uint8Array, flags: number): number {
    if (this.outside && !this.#handles.has(handle)) return this.outside.send(handle, data, flags);
    return this.#owner(handle).send(data, flags);
  }

  recv(handle: number, maxLen: number, flags: number): Uint8Array {
    if (this.outside && !this.#handles.has(handle)) return this.outside.recv(handle, maxLen, flags);
    return this.#owner(handle).recv(maxLen, flags);
  }

  readiness(handle: number): number {
    const connection = this.#connection(handle);
    if (connection === null) {
      return NET_READINESS.ERROR | (ERRNO.ECONNRESET << NET_READINESS.ERRNO_SHIFT)
        | NET_READINESS.RECV_EOF | NET_READINESS.SEND_CLOSED | NET_READINESS.HANGUP;
    }
    return (connection ?? this.outside)?.readiness?.(handle) ?? NET_READINESS.UNOBSERVABLE;
  }

  readinessGeneration(handle: number, direction: number): bigint {
    const connection = this.#connection(handle);
    if (connection === null) return 0x7fffffffffffffffn;
    if (connection) return connection.readinessGeneration?.(direction) ?? -1n;
    return this.outside?.readinessGeneration?.(handle, direction) ?? -1n;
  }

  localEndpoint(handle: number): NetworkAddress {
    if (!this.#handles.has(handle)) return this.outside?.localEndpoint?.(handle) ?? fail(ERRNO.EOPNOTSUPP);
    const { addr, port } = this.#owner(handle).local;
    return { addr: addr.slice(), port };
  }

  shutdown(handle: number, how: number): void {
    if (this.#handles.has(handle)) return this.#owner(handle).shutdown(how);
    if (!this.outside?.shutdown) return fail(ERRNO.EOPNOTSUPP);
    this.outside.shutdown(handle, how);
  }

  close(handle: number, reset = false): void {
    const service = this.#handles.get(handle);
    if (service === undefined) return this.outside?.close(handle, reset);
    this.#handles.delete(handle);
    service.close(handle, reset);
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
