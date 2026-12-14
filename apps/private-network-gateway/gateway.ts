import { timingSafeEqual } from "node:crypto";
import { createSocket, type Socket as UdpSocket } from "node:dgram";
import { once } from "node:events";
import { readFileSync } from "node:fs";
import { createServer as createHttpServer, type RequestListener } from "node:http";
import { createServer as createHttpsServer } from "node:https";
import { createConnection, createServer as createTcpServer, type Socket as TcpSocket } from "node:net";
import { pathToFileURL } from "node:url";
import { WebSocket, WebSocketServer } from "ws";
import {
  decodeGatewayBytes, GATEWAY_BUFFER_LIMIT, isPort, isUnicastIpv4, MAX_GATEWAY_FRAME,
  MAX_GATEWAY_SOCKETS, MAX_TCP_CHUNK, MAX_UDP_PAYLOAD, PRIVATE_NETWORK_VERSION, validatePrivateNetworkPolicy,
  type GatewayRequest, type GatewayResponse, type PrivateNetworkPolicy,
} from "../../host/src/networking/private-network-protocol.ts";

interface GatewayConfig {
  /** IPv4 address on the host's Tailscale, WireGuard, or other private link. */
  socketAddress: string;
  token: string;
  origins: string[];
  listenHost?: string;
  listenPort?: number;
  tls?: { cert: string; key: string };
  tcp?: string[];
  udp?: string[];
  publishTcp?: number[];
  publishUdp?: number[];
  names?: Record<string, string>;
}

function socketErrno(error: NodeJS.ErrnoException): number {
  switch (error.code) {
    case "EACCES": return 13;
    case "EADDRINUSE": return 98;
    case "EADDRNOTAVAIL": return 99;
    case "ECONNREFUSED": return 111;
    case "ENETUNREACH": return 101;
    case "ETIMEDOUT": return 110;
    case "EHOSTUNREACH": return 113;
    case "EMSGSIZE": return 90;
    case "ENOBUFS": return 105;
    default: return 104;
  }
}

interface TcpFlow {
  socket: TcpSocket;
  readCredit: boolean;
  writing: boolean;
  guestClosed: boolean;
}

class GatewaySession {
  private readonly tcp = new Map<number, TcpFlow>();
  private readonly udp = new Map<number, UdpSocket>();
  private readonly udpPeers = new Map<number, Set<string>>();
  private readonly tcpPolicy: Set<string>;
  private readonly udpPolicy: Set<string>;
  private nextIncoming = -1;
  private pendingUdpBytes = 0;

  constructor(
    private readonly ws: WebSocket,
    private readonly config: GatewayConfig,
    readonly policy: PrivateNetworkPolicy,
    private readonly publishedUdp: Map<number, UdpSocket>,
  ) {
    this.tcpPolicy = new Set(policy.tcp);
    this.udpPolicy = new Set(policy.udp);
  }

  private send(frame: GatewayResponse, datagram = false): void {
    if (this.ws.readyState !== WebSocket.OPEN) return;
    if (this.ws.bufferedAmount > GATEWAY_BUFFER_LIMIT) {
      if (!datagram) this.ws.close(1013, "Gateway congestion");
      return;
    }
    this.ws.send(JSON.stringify(frame));
  }

  ready(): void { this.send({ op: "ready", version: PRIVATE_NETWORK_VERSION, policy: this.policy }); }

  private read(id: number, flow: TcpFlow): void {
    if (!flow.readCredit || flow.guestClosed) return;
    // Read even at zero buffered bytes so Node emits end after the last
    // chunk when that chunk consumed exactly the readable buffer.
    const size = Math.min(MAX_TCP_CHUNK, flow.socket.readableLength || MAX_TCP_CHUNK);
    const bytes: Buffer = flow.socket.read(size);
    if (!bytes?.length) return;
    flow.readCredit = false;
    this.send({ op: "data", id, data: bytes.toString("base64") });
  }

  private attach(id: number, socket: TcpSocket, readCredit: boolean): void {
    const flow = { socket, readCredit, writing: false, guestClosed: false };
    this.tcp.set(id, flow);
    socket.on("readable", () => this.read(id, flow));
    socket.on("end", () => this.send({ op: "fin", id }));
    socket.on("error", error => this.send({ op: "error", id, errno: socketErrno(error) }));
    socket.on("close", hadError => {
      this.tcp.delete(id);
      if (!hadError && !flow.guestClosed) this.send({ op: "done", id });
    });
  }

  incomingTcp(socket: TcpSocket): void {
    const ip = socket.remoteAddress;
    const port = socket.remotePort;
    const localPort = socket.localPort;
    if (!isUnicastIpv4(ip) || !isPort(port) || !isPort(localPort) || this.tcp.size >= MAX_GATEWAY_SOCKETS) {
      socket.destroy();
      return;
    }
    const id = this.nextIncoming--;
    this.attach(id, socket, false);
    this.send({ op: "incoming", id, ip, port, localPort });
  }

  private tcpConnect(frame: Extract<GatewayRequest, { op: "connect" }>): void {
    const { id, ip, port } = frame;
    if (id < 0 || this.tcp.has(id)) throw new Error("invalid TCP connection id");
    if (!isUnicastIpv4(ip) || !isPort(port) || !this.tcpPolicy.has(`${ip}:${port}`)) {
      this.send({ op: "error", id, errno: 113 });
      return;
    }
    if (this.tcp.size >= MAX_GATEWAY_SOCKETS) {
      this.send({ op: "error", id, errno: 105 });
      return;
    }
    const socket = createConnection({ host: ip, port, localAddress: this.config.socketAddress, allowHalfOpen: true });
    this.attach(id, socket, true);
    const deadline = setTimeout(() => socket.destroy(Object.assign(new Error("dial timed out"), { code: "ETIMEDOUT" })), 10_000);
    socket.once("close", () => clearTimeout(deadline));
    socket.once("connect", () => {
      clearTimeout(deadline);
      this.send({ op: "connected", id });
    });
  }

  receiveUdp(destination: number, data: Buffer, ip: string, port: number, published: boolean): void {
    const endpoint = `${ip}:${port}`;
    if (!published && !this.udpPolicy.has(endpoint)) return;
    if (published) {
      let peers = this.udpPeers.get(destination);
      if (!peers) this.udpPeers.set(destination, peers = new Set());
      peers.delete(endpoint);
      if (peers.size >= 64) peers.delete(peers.values().next().value!);
      peers.add(endpoint);
    }
    this.send({ op: "udp", destination, ip, port, data: data.toString("base64") }, true);
  }

  private udpSend(frame: Extract<GatewayRequest, { op: "udp" }>): void {
    const { ip, port, source } = frame;
    if (!isPort(source) || !isPort(port) || !isUnicastIpv4(ip)) throw new Error("invalid UDP endpoints");
    const endpoint = `${ip}:${port}`;
    if (!this.udpPolicy.has(endpoint) && !this.udpPeers.get(source)?.has(endpoint)) {
      this.send({ op: "udpError", destination: source, errno: 113 });
      return;
    }
    const bytes = decodeGatewayBytes(frame.data, MAX_UDP_PAYLOAD);
    let socket = this.publishedUdp.get(source) ?? this.udp.get(source);
    if (!socket) {
      if (this.udp.size >= MAX_GATEWAY_SOCKETS) {
        this.send({ op: "udpError", destination: source, errno: 105 });
        return;
      }
      socket = createSocket("udp4");
      const opened = socket;
      socket.on("error", error => {
        this.send({ op: "udpError", destination: source, errno: socketErrno(error) });
        if (this.udp.get(source) === opened) {
          this.udp.delete(source);
          opened.close();
        }
      });
      socket.on("message", (data, peer) => {
        if (this.udp.get(source) === opened) this.receiveUdp(source, data, peer.address, peer.port, false);
      });
      this.udp.set(source, socket);
      socket.bind(0, this.config.socketAddress);
    }
    // Drop under socket send pressure. UDP intentionally offers no delivery acknowledgement.
    const charge = bytes.byteLength + 64;
    if (this.pendingUdpBytes + charge > GATEWAY_BUFFER_LIMIT) return;
    this.pendingUdpBytes += charge;
    socket.send(bytes, port, ip, error => {
      this.pendingUdpBytes -= charge;
      if (error && (this.publishedUdp.get(source) ?? this.udp.get(source)) === socket) {
        this.send({ op: "udpError", destination: source, errno: socketErrno(error) });
      }
    });
  }

  receive(frame: GatewayRequest): void {
    if (frame.op === "udp") { this.udpSend(frame); return; }
    if (frame.op === "udpClose") {
      this.udpPeers.delete(frame.source);
      const socket = this.udp.get(frame.source);
      this.udp.delete(frame.source);
      socket?.close();
      return;
    }
    if (frame.op === "hello" || !Number.isSafeInteger(frame.id)) throw new Error("invalid TCP frame");
    if (frame.op === "connect") { this.tcpConnect(frame); return; }
    const flow = this.tcp.get(frame.id);
    if (!flow || flow.guestClosed) return;
    const { id } = frame;
    switch (frame.op) {
      case "data": {
        if (flow.writing || flow.socket.connecting || flow.socket.writableEnded) throw new Error("invalid TCP write");
        const bytes = decodeGatewayBytes(frame.data, MAX_TCP_CHUNK);
        if (!bytes.length) throw new Error("empty TCP frame");
        flow.writing = true;
        flow.socket.write(bytes, error => {
          flow.writing = false;
          if (!error) this.send({ op: "credit", id });
        });
        break;
      }
      case "credit":
        flow.readCredit = true;
        this.read(id, flow);
        break;
      case "fin":
        flow.socket.end();
        break;
      case "close":
        flow.guestClosed = true;
        if (flow.socket.connecting) { flow.socket.destroy(); break; }
        flow.socket.removeAllListeners("readable");
        // Drain the remote half after FIN without keeping an orphan indefinitely.
        flow.socket.resume();
        flow.socket.end();
        flow.socket.setTimeout(10_000, () => flow.socket.destroy());
        break;
      case "abort":
        flow.socket.destroy();
        break;
      default:
        throw new Error("invalid gateway request");
    }
  }

  dispose(): void {
    for (const flow of this.tcp.values()) flow.socket.destroy();
    for (const socket of this.udp.values()) socket.close();
    this.tcp.clear();
    this.udp.clear();
    this.udpPeers.clear();
  }
}

export async function startGateway(config: GatewayConfig) {
  const policy = {
    tcp: config.tcp ?? [], udp: config.udp ?? [],
    publishTcp: config.publishTcp ?? [], publishUdp: config.publishUdp ?? [],
    names: config.names ?? {},
  };
  validatePrivateNetworkPolicy(policy);
  const { socketAddress, token, origins, listenHost = "127.0.0.1", listenPort = 8788, tls } = config;
  if (!isUnicastIpv4(socketAddress)) throw new Error("A local IPv4 private-link address is required");
  if (typeof token !== "string" || token.length < 32 || token.length > 256) throw new Error("Use a random token of 32–256 characters");
  if (!Array.isArray(origins) || origins.some(origin => !/^https?:$/.test(new URL(origin).protocol) || new URL(origin).origin !== origin)) {
    throw new Error("Provide explicit browser origins");
  }
  if (!tls && listenHost !== "127.0.0.1" && listenHost !== "::1") throw new Error("TLS is required for a non-loopback WebSocket listener");

  const rejectHttp: RequestListener = (_request, response) => { response.writeHead(404).end(); };
  const server = tls
    ? createHttpsServer({ cert: readFileSync(tls.cert), key: readFileSync(tls.key) }, rejectHttp)
    : createHttpServer(rejectHttp);
  const wss = new WebSocketServer({
    noServer: true, maxPayload: MAX_GATEWAY_FRAME, perMessageDeflate: false,
  });
  let active: GatewaySession | undefined;
  const publishedUdp = new Map<number, UdpSocket>();
  const publishedTcp: ReturnType<typeof createTcpServer>[] = [];
  const secret = Buffer.from(token);
  server.on("upgrade", (request, socket, head) => {
    const origin = request.headers.origin;
    if (request.url !== "/network" || (origin !== undefined && !origins.includes(origin)) || wss.clients.size >= 8) {
      socket.destroy();
      return;
    }
    wss.handleUpgrade(request, socket, head, ws => {
      let session: GatewaySession | undefined;
      let alive = true;
      const authTimeout = setTimeout(() => ws.terminate(), 5_000);
      const heartbeat = setInterval(() => {
        if (!alive) { ws.terminate(); return; }
        alive = false;
        ws.ping();
      }, 20_000);
      ws.on("pong", () => { alive = true; });
      ws.on("error", () => ws.terminate());
      ws.on("close", () => {
        clearTimeout(authTimeout);
        clearInterval(heartbeat);
        session?.dispose();
        if (session && active === session) active = undefined;
      });
      ws.on("message", (raw, binary) => {
        try {
          if (binary) throw new Error();
          const frame = JSON.parse(raw.toString()) as GatewayRequest;
          if (session) { session.receive(frame); return; }
          if (active || frame.op !== "hello" || frame.version !== PRIVATE_NETWORK_VERSION || typeof frame.token !== "string") {
            throw new Error();
          }
          const offered = Buffer.from(frame.token);
          if (secret.length !== offered.length || !timingSafeEqual(secret, offered)) throw new Error();
          clearTimeout(authTimeout);
          active = session = new GatewaySession(ws, config, policy, publishedUdp);
          session.ready();
        } catch {
          ws.terminate();
        }
      });
    });
  });

  function close(): void {
    for (const ws of wss.clients) ws.terminate();
    wss.close();
    server.close();
    for (const transport of publishedTcp) transport.close();
    for (const socket of publishedUdp.values()) socket.close();
  }

  try {
    for (const port of policy.publishTcp) {
      const transport = createTcpServer({ allowHalfOpen: true }, socket => {
        if (active) active.incomingTcp(socket);
        else socket.destroy();
      });
      publishedTcp.push(transport);
      transport.listen(port, socketAddress);
      await once(transport, "listening");
      transport.on("error", close);
    }
    for (const port of policy.publishUdp) {
      const socket = createSocket("udp4");
      publishedUdp.set(port, socket);
      socket.bind(port, socketAddress);
      await once(socket, "listening");
      socket.on("error", close);
      socket.on("message", (data, peer) => active?.receiveUdp(port, data, peer.address, peer.port, true));
    }
    server.listen(listenPort, listenHost);
    await once(server, "listening");
    const endpoint = server.address();
    if (!endpoint || typeof endpoint === "string") throw new Error("Missing gateway listener");
    return { port: endpoint.port, close };
  } catch (error) {
    close();
    throw error;
  }
}

if (process.argv[1] && pathToFileURL(process.argv[1]).href === import.meta.url) {
  const file = process.argv[2];
  if (!file) throw new Error("Usage: npm start -- /path/to/gateway.json");
  const config = JSON.parse(readFileSync(file, "utf8")) as GatewayConfig;
  const gateway = await startGateway(config);
  console.log(`Private network gateway listening on port ${gateway.port}`);
  process.once("SIGINT", gateway.close);
  process.once("SIGTERM", gateway.close);
}
