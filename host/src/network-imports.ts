/** The kernel's imports for the network outside of the machine: connections,
 * datagrams, names, and links to other machines. */
import { ERRNO } from "./generated/abi";
import { negErrno } from "./host-file-records";
import type { KernelCallbacks } from "./kernel";
import { plainUint8Array } from "./kernel-scratch";
import type { KernelPointer, LentMemory } from "./lent-memory";
import type { GuestTcpPeer, NetworkAddress, NetworkIO, NetworkStreams } from "./types";

const {
  EADDRNOTAVAIL, ECONNREFUSED, EFAULT, EINVAL, EIO, ENETUNREACH, ENOENT, ENOTCONN, EOPNOTSUPP,
} = ERRNO;

/** The errno that a backend put on an error, or `otherwise`. */
function errnoOf(error: unknown, otherwise: number): number {
  const errno = (error as { errno?: unknown } | null)?.errno;
  return typeof errno === "number" && Number.isInteger(errno) && errno > 0 && errno <= 4095 ? errno : otherwise;
}

/** `network` and `callbacks` are read at each call. */
export function networkImports(
  kernel: LentMemory, network: () => NetworkIO | undefined, callbacks: () => KernelCallbacks,
) {
  /** Who carries a connection: what reached a port of the computer, or what a
   * program opened. */
  const streamsOf = (handle: number): NetworkStreams | undefined => callbacks().acceptedStreams?.(handle) ?? network();

  const connect = (
    handle: number, address: KernelPointer, length: number, port: number, peer: GuestTcpPeer, source?: NetworkAddress,
  ): number => {
    const backend = network();
    if (!backend) return -ECONNREFUSED;
    const to = kernel.read(address, length);
    if (to === undefined) return -EFAULT;
    try {
      backend.connect(handle, to, port, source, peer);
      return 0;
    } catch (error) {
      return -errnoOf(error, ECONNREFUSED);
    }
  };
  /** Give the kernel what a backend answered. */
  const answer = (to: KernelPointer, room: number, tooMuch: number, bytes: Uint8Array): number => {
    let plain: Uint8Array;
    try { plain = plainUint8Array(bytes, "network answer"); } catch { return -EIO; }
    if (plain.byteLength > room) return -tooMuch;
    return kernel.write(to, plain) ? plain.byteLength : -EFAULT;
  };

  return {
    host_net_connect: (
      handle: number, address: KernelPointer, length: number, port: number, pid: number, uid: number, gid: number,
    ): number => connect(handle, address, length, port, { pid: pid >>> 0, uid: uid >>> 0, gid: gid >>> 0 }),
    host_net_connect_from: (
      handle: number, address: KernelPointer, length: number, port: number,
      source: number, sourcePort: number, pid: number, uid: number, gid: number,
    ): number => connect(handle, address, length, port, { pid: pid >>> 0, uid: uid >>> 0, gid: gid >>> 0 },
      { addr: Uint8Array.of(source >>> 24, source >>> 16, source >>> 8, source), port: sourcePort }),
    host_net_connect_status: (handle: number): number => {
      try {
        const status = streamsOf(handle)?.connectStatus(handle) ?? ENOTCONN;
        // EAGAIN comes with its sign already.
        return status > 0 ? -status : status;
      } catch { return -ENOTCONN; }
    },
    host_net_send: (handle: number, from: KernelPointer, length: number): number => {
      const streams = streamsOf(handle);
      if (!streams) return -ENOTCONN;
      const bytes = kernel.read(from, length);
      if (bytes === undefined) return -EFAULT;
      try {
        const sent = streams.send(handle, bytes);
        return Number.isSafeInteger(sent) && sent >= 0 && sent <= length ? sent : -EIO;
      } catch (error) {
        return negErrno(error);
      }
    },
    host_net_recv: (handle: number, to: KernelPointer, length: number): number => {
      // What a connection gave does not come again.
      if (!kernel.holds(to, length)) return -EFAULT;
      const streams = streamsOf(handle);
      if (!streams) return -ENOTCONN;
      try {
        return answer(to, length, EIO, streams.recv(handle, length));
      } catch (error) {
        return negErrno(error);
      }
    },
    host_net_local_endpoint: (handle: number): bigint => {
      try {
        const endpoint = streamsOf(handle)?.localEndpoint?.(handle);
        if (!endpoint) return BigInt(-EOPNOTSUPP);
        const { addr, port } = endpoint;
        if (!(addr instanceof Uint8Array) || addr.length !== 4 || !Number.isInteger(port) || port < 1 || port > 65535) {
          return BigInt(-EIO);
        }
        return [...addr].reduce((packed, byte) => packed << 8n | BigInt(byte), 0n) << 16n | BigInt(port);
      } catch (error) { return BigInt(-errnoOf(error, EIO)); }
    },
    host_net_shutdown: (handle: number, how: number): number => {
      try {
        const streams = streamsOf(handle);
        if (!streams?.shutdown) return -EOPNOTSUPP;
        streams.shutdown(handle, how);
        return 0;
      } catch (error) { return -errnoOf(error, EIO); }
    },
    host_net_close: (handle: number, reset: number): number => {
      try { streamsOf(handle)?.close(handle, reset !== 0); } catch { /* It is gone for the kernel. */ }
      return 0;
    },
    host_net_port: (port: number, listening: number, reach: number, pid: number): void => {
      // `Reach` in crates/runtime-core/src/listeners.rs.
      callbacks().onNetPort?.(port, listening !== 0, [undefined, "127.0.0.1", "0.0.0.0"][reach], pid);
    },

    host_link_send: (link: number, kind: number, from: KernelPointer, length: number): number => {
      const frame = kernel.read(from, length);
      return Number(frame !== undefined && (callbacks().onLinkSend?.(link, kind, frame) ?? false));
    },
    host_link_close: (link: number, reason: KernelPointer, length: number): void => {
      callbacks().onLinkClose?.(link, kernel.text(reason, length));
    },

    // The address of this machine and the netmask of its link are the only
    // part of an interface that the kernel cannot know (runtime_core::netif).
    host_network_interface: (to: KernelPointer): number => {
      const { localAddress, localNetmask } = network() ?? {};
      if (localAddress?.length !== 4) return 0;
      // WHY no guess: an address alone is an incomplete adapter, not a /32.
      if (localNetmask?.length !== 4) throw new Error("the network adapter reports an address without its netmask");
      return kernel.write(to, Uint8Array.of(...localAddress, ...localNetmask)) ? 1 : 0;
    },
    host_udp_bind: (handle: number, a: number, b: number, c: number, d: number, port: number): number =>
      callbacks().onUdpBind?.(handle, [a, b, c, d], port) ?? ((a | b | c | d) === 0 ? 0 : -EADDRNOTAVAIL),
    host_udp_source_address: (a: number, b: number, c: number, d: number): bigint =>
      BigInt(callbacks().onUdpSourceAddress?.([a, b, c, d]) ?? -ENETUNREACH),
    host_udp_unbind: (handle: number): number => callbacks().onUdpUnbind?.(handle) ?? 0,
    host_udp_send: (
      sourceA: number, sourceB: number, sourceC: number, sourceD: number, srcPort: number,
      a: number, b: number, c: number, d: number, dstPort: number, from: KernelPointer, length: number,
    ): number => {
      const backend = network();
      if (!backend?.sendDatagram) return -ENETUNREACH;
      const data = kernel.read(from, length);
      if (data === undefined) return -EFAULT;
      const source = [sourceA, sourceB, sourceC, sourceD];
      const srcAddr = source.some(Boolean) ? Uint8Array.from(source) : backend.localAddress?.slice() ?? new Uint8Array(4);
      try {
        const errno = backend.sendDatagram({ srcAddr, srcPort, dstAddr: Uint8Array.of(a, b, c, d), dstPort, data });
        return errno === 0 ? length : -errno;
      } catch (error) {
        return -errnoOf(error, ENETUNREACH);
      }
    },

    host_getaddrinfo: (name: KernelPointer, nameLength: number, to: KernelPointer, room: number): number => {
      const backend = network();
      if (!backend) return -ENOENT;
      if (!kernel.holds(to, room)) return -EFAULT;
      try {
        // EAGAIN: the answer is on its way, and the kernel asks again.
        return answer(to, room, EINVAL, backend.getaddrinfo(kernel.text(name, nameLength)));
      } catch (error) {
        return negErrno(error);
      }
    },
  };
}
