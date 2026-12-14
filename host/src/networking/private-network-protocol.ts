/** Browser/Node worker ↔ private network gateway, independent of the VPN. */
export interface PrivateNetworkConfig {
  url: string;
  token: string;
}

export const PRIVATE_NETWORK_VERSION = 1;
export const MAX_TCP_CHUNK = 16_384;
export const MAX_UDP_PAYLOAD = 65_507;
export const MAX_GATEWAY_FRAME = 96 * 1024;
export const GATEWAY_BUFFER_LIMIT = 1024 * 1024;
export const MAX_GATEWAY_SOCKETS = 64;

export interface PrivateNetworkPolicy {
  tcp: string[];
  udp: string[];
  publishTcp: number[];
  publishUdp: number[];
  names: Record<string, string>;
}

export type GatewayRequest =
  | { op: "hello"; version: number; token: string }
  | { op: "connect"; id: number; ip: string; port: number }
  | { op: "data"; id: number; data: string }
  | { op: "credit" | "fin" | "close" | "abort"; id: number }
  | { op: "udp"; source: number; ip: string; port: number; data: string }
  | { op: "udpClose"; source: number };

export type GatewayResponse =
  | { op: "ready"; version: number; policy: PrivateNetworkPolicy }
  | { op: "incoming"; id: number; ip: string; port: number; localPort: number }
  | { op: "connected" | "credit" | "fin" | "done"; id: number }
  | { op: "error"; id: number; errno: number }
  | { op: "data"; id: number; data: string }
  | { op: "udp"; destination: number; ip: string; port: number; data: string }
  | { op: "udpError"; destination: number; errno: number };

export function isPort(value: unknown): value is number {
  return typeof value === "number" && Number.isInteger(value) && value > 0 && value <= 65535;
}

export function parseGatewayIpv4(value: unknown): Uint8Array<ArrayBuffer> | undefined {
  if (typeof value !== "string" || !/^(?:0|[1-9]\d{0,2})(?:\.(?:0|[1-9]\d{0,2})){3}$/.test(value)) return;
  const parts = value.split(".").map(Number);
  if (parts.some(part => part > 255)) return;
  return new Uint8Array(parts);
}

export function isUnicastIpv4(value: unknown): value is string {
  const address = parseGatewayIpv4(value);
  return address !== undefined && address[0] !== 0 && address[0] < 224;
}

export function encodeGatewayBytes(data: Uint8Array): string {
  let text = "";
  for (let offset = 0; offset < data.length; offset += 8192) {
    text += String.fromCharCode(...data.subarray(offset, offset + 8192));
  }
  return btoa(text);
}

export function decodeGatewayBytes(data: unknown, limit: number): Uint8Array<ArrayBuffer> {
  if (typeof data !== "string" || data.length > Math.ceil(limit / 3) * 4) {
    throw new Error("invalid gateway payload");
  }
  const text = atob(data);
  if (text.length > limit) throw new Error("gateway payload exceeds limit");
  return Uint8Array.from(text, byte => byte.charCodeAt(0));
}

export function validatePrivateNetworkConfig(config: PrivateNetworkConfig): URL {
  const url = new URL(config.url);
  const loopback = ["localhost", "127.0.0.1", "[::1]"].includes(url.hostname);
  if ((url.protocol !== "wss:" && !(loopback && url.protocol === "ws:")) ||
      url.username || url.password || url.search || url.hash) {
    throw new Error("Use a wss:// private network gateway URL, or ws:// for local development");
  }
  if (typeof config.token !== "string" || config.token.length < 32 || config.token.length > 256) {
    throw new Error("The private network gateway token must be 32–256 characters");
  }
  return url;
}

export function validatePrivateNetworkPolicy(policy: PrivateNetworkPolicy): void {
  const { tcp, udp, publishTcp, publishUdp, names } = policy;
  for (const endpoints of [tcp, udp]) {
    if (!Array.isArray(endpoints) || endpoints.length > 128) throw new Error("Invalid outbound endpoints");
    for (const endpoint of endpoints) {
      const [ip, port, extra] = typeof endpoint === "string" ? endpoint.split(":") : [];
      if (!isUnicastIpv4(ip) || !isPort(Number(port)) || extra !== undefined || String(Number(port)) !== port) {
        throw new Error("Outbound endpoints must be IPv4:port");
      }
    }
  }
  for (const ports of [publishTcp, publishUdp]) {
    if (!Array.isArray(ports) || ports.length > 16 || !ports.every(isPort) || new Set(ports).size !== ports.length) {
      throw new Error("Invalid published port list");
    }
  }
  if (!names || typeof names !== "object" || Array.isArray(names) || Object.keys(names).length > 128 ||
      Object.entries(names).some(([name, ip]) =>
        name.length > 253 || !/^[a-z0-9-]+(?:\.[a-z0-9-]+)*$/.test(name) || !isUnicastIpv4(ip))) {
    throw new Error("Invalid static DNS aliases");
  }
}
