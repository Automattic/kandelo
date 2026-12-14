import { NET_READINESS } from "../generated/abi";
import type { NetworkAddress, NetworkIO, TcpConnectionPeer, TcpListenTarget, UdpDatagram, UdpReceiveTarget } from "../types";
import { EgressLink } from "./egress-link";
import { parseNumericIpv4Hostname, validateDnsHostname } from "./hostname";
import {
  decodeGatewayBytes, encodeGatewayBytes, GATEWAY_BUFFER_LIMIT, isPort, isUnicastIpv4,
  MAX_GATEWAY_FRAME, MAX_GATEWAY_SOCKETS, MAX_TCP_CHUNK, MAX_UDP_PAYLOAD,
  parseGatewayIpv4, PRIVATE_NETWORK_VERSION, validatePrivateNetworkConfig, validatePrivateNetworkPolicy,
  type GatewayRequest, type GatewayResponse, type PrivateNetworkConfig, type PrivateNetworkPolicy,
} from "./private-network-protocol";
import { notifyReadiness, readinessGeneration } from "./readiness-generation";

const EAGAIN = 11;
const ECONNRESET = 104;
const ENOTCONN = 107;
const EHOSTUNREACH = 113;
const MSG_PEEK = 2;

function fail(errno: number): never {
  throw Object.assign(new Error("Private network socket error"), { errno });
}

class GatewayStream implements TcpConnectionPeer {
  connected: boolean;
  error = 0;
  private input: Uint8Array = new Uint8Array(0);
  private awaitingCredit = false;
  private remoteFin = false;
  private readClosed = false;
  private writeClosed = false;

  constructor(private readonly backend: PrivateNetworkBackend, readonly id: number, connected = false) {
    this.connected = connected;
  }

  receive(frame: Extract<GatewayResponse, { id: number }>): void {
    switch (frame.op) {
      case "connected":
        this.connected = true;
        break;
      case "data": {
        const bytes = decodeGatewayBytes(frame.data, MAX_TCP_CHUNK);
        if (!bytes.length || this.input.length || this.remoteFin) throw new Error("invalid TCP data frame");
        if (this.readClosed) this.backend.control({ op: "credit", id: this.id });
        else this.input = bytes;
        break;
      }
      case "credit":
        this.awaitingCredit = false;
        break;
      case "fin":
        this.remoteFin = true;
        break;
      case "done":
        this.remoteFin = this.writeClosed = true;
        break;
      case "error":
        this.disconnect(frame.errno);
        return;
    }
    notifyReadiness(this, frame.op === "data" || frame.op === "fin" ? 0 : undefined);
  }

  disconnect(errno = ECONNRESET): void {
    this.error = errno;
    notifyReadiness(this);
  }

  send(data: Uint8Array): number {
    if (this.error) fail(this.error);
    if (this.writeClosed) fail(32);
    if (!this.connected || this.awaitingCredit) fail(EAGAIN);
    const chunk = data.subarray(0, MAX_TCP_CHUNK);
    if (!chunk.length) return 0;
    this.backend.control({ op: "data", id: this.id, data: encodeGatewayBytes(chunk) });
    if (this.error) fail(this.error);
    this.awaitingCredit = true;
    return chunk.length;
  }

  recv(maxLen: number, flags: number): Uint8Array {
    if (this.readClosed) return new Uint8Array(0);
    if (this.input.length) {
      const bytes = this.input.subarray(0, maxLen);
      if (!(flags & MSG_PEEK)) {
        this.input = this.input.subarray(bytes.length);
        if (!this.input.length) this.backend.control({ op: "credit", id: this.id });
      }
      return bytes;
    }
    if (this.error) fail(this.error);
    if (this.remoteFin) return this.input;
    fail(EAGAIN);
  }

  readiness(): number {
    let facts = 0;
    if (this.input.length) facts |= NET_READINESS.RECV_READY;
    if (this.remoteFin || this.readClosed) facts |= NET_READINESS.RECV_EOF;
    if (this.writeClosed) facts |= NET_READINESS.SEND_CLOSED;
    if (this.connected && !this.awaitingCredit && !this.writeClosed && this.backend.connected) facts |= NET_READINESS.SEND_READY;
    if (this.error) facts |= NET_READINESS.ERROR | NET_READINESS.HANGUP | (this.error << NET_READINESS.ERRNO_SHIFT);
    return facts;
  }

  readinessGeneration(direction: number): bigint {
    return readinessGeneration(this, direction);
  }

  shutdown(how: number): void {
    if ((how === 0 || how === 2) && !this.readClosed) {
      this.readClosed = true;
      if (this.input.length) {
        this.input = new Uint8Array(0);
        this.backend.control({ op: "credit", id: this.id });
      }
    }
    if ((how === 1 || how === 2) && !this.writeClosed) {
      this.writeClosed = true;
      this.backend.control({ op: "fin", id: this.id });
    }
    notifyReadiness(this);
  }

  close(): void { this.backend.retireStream(this, "close"); }
  abort(): void { this.backend.retireStream(this, "abort"); }
}

interface UdpBinding {
  port: number;
  target: UdpReceiveTarget;
}

/** NAT-style IPv4 egress for a single, explicitly attached computer. */
export class PrivateNetworkBackend implements NetworkIO {
  private readonly link = new EgressLink();
  private readonly streams = new Map<number, GatewayStream>();
  private readonly listeners = new Map<string, { port: number; target: TcpListenTarget }>();
  private readonly udp = new Map<string, UdpBinding>();
  private readonly udpErrors = new Map<number, number>();
  private readonly udpPeers = new Map<number, Set<string>>();
  private readonly outboundTcp: Set<string>;
  private readonly outboundUdp: Set<string>;

  private constructor(private readonly socket: WebSocket, private readonly policy: PrivateNetworkPolicy) {
    this.outboundTcp = new Set(policy.tcp);
    this.outboundUdp = new Set(policy.udp);
    socket.addEventListener("message", ({ data }) => {
      try {
        if (typeof data !== "string" || data.length > MAX_GATEWAY_FRAME) throw new Error("invalid gateway frame");
        this.receive(JSON.parse(data) as GatewayResponse);
      } catch {
        this.dispose();
      }
    });
    socket.addEventListener("close", () => this.disconnect());
    socket.addEventListener("error", () => this.dispose());
  }

  static async open(config: PrivateNetworkConfig): Promise<PrivateNetworkBackend> {
    const socket = new WebSocket(validatePrivateNetworkConfig(config));
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => finish(new Error("Private network gateway timed out")), 10_000);
      const failOpen = () => finish(new Error("Private network gateway rejected the connection or could not be reached"));
      const hello = () => {
        const request: GatewayRequest = { op: "hello", version: PRIVATE_NETWORK_VERSION, token: config.token };
        socket.send(JSON.stringify(request));
      };
      const ready = ({ data }: MessageEvent) => {
        try {
          if (typeof data !== "string" || data.length > MAX_GATEWAY_FRAME) throw new Error();
          const frame = JSON.parse(data) as GatewayResponse;
          if (frame.op !== "ready" || frame.version !== PRIVATE_NETWORK_VERSION) throw new Error();
          validatePrivateNetworkPolicy(frame.policy);
          finish(null, new PrivateNetworkBackend(socket, frame.policy));
        } catch {
          failOpen();
        }
      };
      function finish(error: Error | null, network?: PrivateNetworkBackend) {
        clearTimeout(timer);
        socket.removeEventListener("open", hello);
        socket.removeEventListener("message", ready);
        socket.removeEventListener("error", failOpen);
        socket.removeEventListener("close", failOpen);
        if (error) {
          socket.close();
          reject(error);
        } else {
          resolve(network!);
        }
      }
      socket.addEventListener("open", hello);
      socket.addEventListener("message", ready);
      socket.addEventListener("error", failOpen);
      socket.addEventListener("close", failOpen);
    });
  }

  get localAddress(): Uint8Array { return this.link.localAddress; }
  get localNetmask(): Uint8Array { return this.link.localNetmask; }
  get connected(): boolean { return this.socket.readyState === WebSocket.OPEN; }

  private sendFrame(frame: GatewayRequest, datagram = false): boolean {
    const limit = datagram ? GATEWAY_BUFFER_LIMIT / 2 : GATEWAY_BUFFER_LIMIT;
    if (!this.connected || this.socket.bufferedAmount >= limit) return false;
    this.socket.send(JSON.stringify(frame));
    return true;
  }

  control(frame: GatewayRequest): void {
    // A lost FIN/credit would strand a socket. Disconnect explicitly if
    // even control traffic cannot be queued.
    if (!this.sendFrame(frame)) this.dispose();
  }

  private receive(frame: GatewayResponse): void {
    switch (frame.op) {
      case "incoming": {
        const addr = parseGatewayIpv4(frame.ip);
        const listener = [...this.listeners.values()].find(entry => entry.port === frame.localPort);
        if (!addr || !isPort(frame.port) || !listener || this.streams.has(frame.id) ||
            this.streams.size >= MAX_GATEWAY_SOCKETS) {
          this.control({ op: "abort", id: frame.id });
          return;
        }
        const stream = new GatewayStream(this, frame.id, true);
        this.streams.set(frame.id, stream);
        const result = listener.target.accept(stream, { addr: this.localAddress, port: frame.localPort }, { addr, port: frame.port });
        if (result !== 0) stream.abort();
        else this.control({ op: "credit", id: frame.id });
        return;
      }
      case "udp": {
        const address = parseGatewayIpv4(frame.ip);
        if (!address || !isPort(frame.port)) throw new Error("invalid UDP source");
        const binding = [...this.udp.values()].find(entry => entry.port === frame.destination);
        if (!binding) return;
        if (this.policy.publishUdp.includes(frame.destination)) {
          let peers = this.udpPeers.get(frame.destination);
          if (!peers) this.udpPeers.set(frame.destination, peers = new Set());
          const endpoint = `${frame.ip}:${frame.port}`;
          peers.delete(endpoint);
          if (peers.size >= 64) peers.delete(peers.values().next().value!);
          peers.add(endpoint);
        }
        binding.target.receive({
          srcAddr: address, srcPort: frame.port, dstAddr: this.localAddress, dstPort: frame.destination,
          data: decodeGatewayBytes(frame.data, MAX_UDP_PAYLOAD),
        });
        return;
      }
      case "udpError":
        if ([...this.udp.values()].some(entry => entry.port === frame.destination)) this.udpErrors.set(frame.destination, frame.errno);
        return;
      case "ready":
        throw new Error("unexpected second gateway handshake");
      default:
        this.streams.get(frame.id)?.receive(frame);
    }
  }

  getaddrinfo(hostname: string): Uint8Array {
    const numeric = parseNumericIpv4Hostname(hostname);
    if (numeric) return numeric;
    validateDnsHostname(hostname);
    const name = hostname.toLowerCase().replace(/\.$/, "");
    const address = Object.hasOwn(this.policy.names, name) && parseGatewayIpv4(this.policy.names[name]);
    if (!address) fail(2);
    return address;
  }

  connect(handle: number, address: Uint8Array, port: number, source?: NetworkAddress): void {
    const ip = address.join(".");
    if (!this.outboundTcp.has(`${ip}:${port}`)) fail(EHOSTUNREACH);
    if (this.socket.readyState !== WebSocket.OPEN) fail(ENOTCONN);
    if (this.streams.size >= MAX_GATEWAY_SOCKETS) fail(105);
    this.link.openStream(handle, source);
    const stream = new GatewayStream(this, handle);
    this.streams.set(handle, stream);
    this.control({ op: "connect", id: handle, ip, port });
  }

  private stream(handle: number): GatewayStream {
    return this.streams.get(handle) ?? fail(ENOTCONN);
  }

  connectStatus(handle: number): number {
    const stream = this.stream(handle);
    return stream.error || (stream.connected ? 0 : -EAGAIN);
  }
  localEndpoint(handle: number): NetworkAddress { return this.link.streamEndpoint(handle); }
  send(handle: number, data: Uint8Array): number { return this.stream(handle).send(data); }
  recv(handle: number, maxLen: number, flags: number): Uint8Array { return this.stream(handle).recv(maxLen, flags); }
  readiness(handle: number): number { return this.stream(handle).readiness(); }
  readinessGeneration(handle: number, direction: number): bigint { return this.stream(handle).readinessGeneration(direction); }
  shutdown(handle: number, how: number): void { this.stream(handle).shutdown(how); }
  close(handle: number): void { this.streams.get(handle)?.close(); }

  retireStream(stream: GatewayStream, op: "close" | "abort"): void {
    if (!this.streams.delete(stream.id)) return;
    if (stream.id >= 0) this.link.closeStream(stream.id);
    this.control({ op, id: stream.id });
  }

  ownsTcpListener(): boolean { return true; }

  listenTcp(id: string, addr: Uint8Array, port: number, target: TcpListenTarget): number {
    if (!this.link.ownsSource({ addr, port })) return 99;
    if (this.policy.publishTcp.includes(port)) this.listeners.set(id, { port, target });
    return 0;
  }
  closeTcpListener(id: string): void { this.listeners.delete(id); }

  udpSourceAddress(address: Uint8Array): Uint8Array | number {
    return isUnicastIpv4(address.join(".")) && this.socket.readyState === WebSocket.OPEN ? this.localAddress : EHOSTUNREACH;
  }

  bindUdp(id: string, addr: Uint8Array, port: number, target: UdpReceiveTarget): number {
    if (!this.link.ownsSource({ addr, port })) return 99;
    if (!this.udp.has(id) && this.udp.size >= MAX_GATEWAY_SOCKETS) return 105;
    this.udp.set(id, { port, target });
    return 0;
  }
  unbindUdp(id: string): void {
    const binding = this.udp.get(id);
    this.udp.delete(id);
    if (!binding || [...this.udp.values()].some(entry => entry.port === binding.port)) return;
    this.udpErrors.delete(binding.port);
    this.udpPeers.delete(binding.port);
    if (this.socket.readyState === WebSocket.OPEN) this.control({ op: "udpClose", source: binding.port });
  }
  sendDatagram(datagram: UdpDatagram): number {
    const ip = datagram.dstAddr.join(".");
    const endpoint = `${ip}:${datagram.dstPort}`;
    if (!this.outboundUdp.has(endpoint) && !this.udpPeers.get(datagram.srcPort)?.has(endpoint)) return EHOSTUNREACH;
    if (this.socket.readyState !== WebSocket.OPEN) return ENOTCONN;
    if (datagram.data.length > MAX_UDP_PAYLOAD) return 90;
    const error = this.udpErrors.get(datagram.srcPort);
    if (error) {
      this.udpErrors.delete(datagram.srcPort);
      return error;
    }
    return this.sendFrame({ op: "udp", source: datagram.srcPort, ip, port: datagram.dstPort,
      data: encodeGatewayBytes(datagram.data) }, true) ? 0 : EAGAIN;
  }

  dispose(): void {
    this.disconnect();
    this.socket.close();
  }

  private disconnect(): void {
    for (const stream of this.streams.values()) if (!stream.error) stream.disconnect();
    this.listeners.clear();
    this.udpErrors.clear();
    this.udpPeers.clear();
  }
}
