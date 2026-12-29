import * as dgram from "node:dgram";
import type { UdpDatagram, UdpReceiveTarget } from "../../../src/types";
import { EHOSTUNREACH } from "../../../src/networking/egress-link";

interface Mapping {
  readonly port: number;
  readonly target: UdpReceiveTarget;
  /** Addresses this guest socket has sent to; only they may answer. */
  readonly contacted: Set<string>;
  /** Opened by the first datagram for beyond the machine. */
  socket: dgram.Socket | null;
  pendingSends: number;
  released: boolean;
}

/**
 * The UDP half of the Node host's NAT gateway (egress-link.ts): each guest
 * socket that sends beyond the machine gets a host socket of its own, on a
 * port the host chooses, for as long as the guest socket is bound.
 *
 * Like a router, it does not tell the guest about a datagram lost further on.
 */
export class NodeUdpNat {
  private readonly mappings = new Map<string, Mapping>();

  constructor(private readonly guestAddress: Uint8Array) {}

  bind(id: string, port: number, target: UdpReceiveTarget): void {
    this.unbind(id);
    this.mappings.set(id, {
      port, target, contacted: new Set(), socket: null, pendingSends: 0, released: false,
    });
  }

  unbind(id: string): void {
    const mapping = this.mappings.get(id);
    if (!mapping) return;
    this.mappings.delete(id);
    mapping.released = true;
    // A program may send and exit at once; its last datagrams still leave.
    if (mapping.pendingSends === 0) mapping.socket?.close();
  }

  send({ srcPort, dstAddr, dstPort, data }: UdpDatagram): number {
    // Unicast only: a NAT gateway forwards neither multicast nor broadcast.
    if (dstAddr.length !== 4 || dstAddr[0] === 0 || dstAddr[0] >= 224 || dstPort === 0
      || dstAddr.every((part, i) => part === this.guestAddress[i])) return EHOSTUNREACH;
    const mapping = this.mappingFor(srcPort);
    if (!mapping) return EHOSTUNREACH;
    const socket = mapping.socket ??= this.open(mapping);
    const address = Array.from(dstAddr).join(".");
    mapping.contacted.add(address);
    mapping.pendingSends++;
    // The kernel reuses `data` once this returns, and the send is asynchronous.
    socket.send(Uint8Array.from(data), dstPort, address, () => {
      if (--mapping.pendingSends === 0 && mapping.released) socket.close();
    });
    return 0;
  }

  /** The newest socket on the port, as sockets may share one (SO_REUSEADDR). */
  private mappingFor(port: number): Mapping | undefined {
    let found: Mapping | undefined;
    for (const mapping of this.mappings.values()) if (mapping.port === port) found = mapping;
    return found;
  }

  private open(mapping: Mapping): dgram.Socket {
    const socket = dgram.createSocket("udp4");
    // An unanswered socket must not keep the host process running.
    socket.unref();
    socket.on("error", () => {});
    socket.on("message", (data, from) => {
      if (mapping.released || !mapping.contacted.has(from.address)) return;
      mapping.target.receive({
        srcAddr: Uint8Array.from(from.address.split("."), Number),
        srcPort: from.port,
        dstAddr: new Uint8Array(this.guestAddress),
        dstPort: mapping.port,
        data,
      });
    });
    return socket;
  }
}
