import { afterEach, describe, expect, it, vi } from "vitest";
import * as dgram from "node:dgram";
import { TcpNetworkBackend } from "../src/networking/tcp-backend";
import { NodeKernelHost } from "../src/node-kernel-host";
import type { UdpDatagram } from "../src/types";

// The kernel delivers loopback itself, so only a test hands the gateway a
// loopback destination: it stands for a server beyond the machine.
const SERVER = new Uint8Array([127, 0, 0, 1]);
const GUEST = [10, 0, 2, 15];
const ANY = new Uint8Array(4);
const EHOSTUNREACH = 113;

const servers: dgram.Socket[] = [];
afterEach(() => { for (const server of servers.splice(0)) server.close(); });

async function serve(onMessage: (text: string, from: dgram.RemoteInfo, server: dgram.Socket) => void): Promise<number> {
  const server = dgram.createSocket("udp4");
  servers.push(server);
  server.on("message", (data, from) => onMessage(data.toString(), from, server));
  await new Promise<void>((resolve) => server.bind(0, "127.0.0.1", resolve));
  return server.address().port;
}

const send = (network: TcpNetworkBackend, srcPort: number, dstPort: number, text: string, dstAddr = SERVER) =>
  network.sendDatagram({ srcAddr: ANY, srcPort, dstAddr, dstPort, data: new TextEncoder().encode(text) });

describe("UDP beyond the machine on the Node host", () => {
  it("sends nothing unless the host turned it on", async () => {
    const seen: string[] = [];
    const port = await serve((text) => { seen.push(text); });
    const closed = new TcpNetworkBackend();
    closed.bindUdp("a", ANY, 4000, { receive: () => 0 });
    expect(send(closed, 4000, port, "refused")).toBe(EHOSTUNREACH);
    const open = new TcpNetworkBackend({ udp: true });
    open.bindUdp("a", ANY, 4000, { receive: () => 0 });
    expect(send(open, 4000, port, "sent")).toBe(0);
    await vi.waitFor(() => expect(seen).toContain("sent"));
    expect(seen).toEqual(["sent"]);
    open.unbindUdp("a");
  });

  it("is refused without the TCP egress link it uses", async () => {
    const host = new NodeKernelHost({ enableUdpNetwork: true });
    await expect(host.start({ from: "host", kernel: new ArrayBuffer(0) })).rejects.toThrow("enableUdpNetwork needs enableTcpNetwork");
  });

  it("carries a datagram out and its answer back to the socket that sent it", async () => {
    const port = await serve((text, from, server) => server.send(`re: ${text}`, from.port, from.address));
    const network = new TcpNetworkBackend({ udp: true });
    const received: Record<string, UdpDatagram[]> = { a: [], b: [] };
    network.bindUdp("a", ANY, 4000, { receive: (datagram) => { received.a.push(datagram); return 0; } });
    network.bindUdp("b", ANY, 4001, { receive: (datagram) => { received.b.push(datagram); return 0; } });
    expect(send(network, 4000, port, "one")).toBe(0);
    expect(send(network, 4001, port, "two")).toBe(0);
    await vi.waitFor(() => expect([received.a.length, received.b.length]).toEqual([1, 1]));
    const [answer] = received.a;
    expect(new TextDecoder().decode(answer.data)).toBe("re: one");
    // The guest sees its own address and port, not the host's.
    expect([Array.from(answer.dstAddr), answer.dstPort]).toEqual([GUEST, 4000]);
    expect([Array.from(answer.srcAddr), answer.srcPort]).toEqual([Array.from(SERVER), port]);
    expect(new TextDecoder().decode(received.b[0].data)).toBe("re: two");
    network.unbindUdp("a");
    network.unbindUdp("b");
  });

  it("sends what a program sent just before it closed the socket, from a copy", async () => {
    const seen: string[] = [];
    const port = await serve((text) => { seen.push(text); });
    const network = new TcpNetworkBackend({ udp: true });
    network.bindUdp("a", ANY, 4000, { receive: () => 0 });
    const data = new TextEncoder().encode("last");
    network.sendDatagram({ srcAddr: ANY, srcPort: 4000, dstAddr: SERVER, dstPort: port, data });
    data.fill(0);
    network.unbindUdp("a");
    await vi.waitFor(() => expect(seen).toEqual(["last"]));
    expect(send(network, 4000, port, "closed")).toBe(EHOSTUNREACH);
  });

  it("lets in only addresses the guest socket has sent to", async () => {
    let hostPort = 0;
    const port = await serve((_text, from) => { hostPort = from.port; });
    const network = new TcpNetworkBackend({ udp: true });
    const received: string[] = [];
    network.bindUdp("a", ANY, 4000, { receive: ({ data }) => { received.push(new TextDecoder().decode(data)); return 0; } });
    send(network, 4000, port, "hello");
    await vi.waitFor(() => expect(hostPort).toBeGreaterThan(0));
    // Any 127.0.0.0/8 address is the host's own on Linux; macOS has one, so
    // there the stranger has to be the machine's outside address.
    const stranger = dgram.createSocket("udp4");
    servers.push(stranger);
    await new Promise<void>((resolve) => stranger.bind(0, resolve));
    const { networkInterfaces } = await import("node:os");
    const outside = Object.values(networkInterfaces()).flat()
      .find((address) => address?.family === "IPv4" && !address.internal)?.address;
    if (outside) await new Promise((resolve) => stranger.send("stranger", hostPort, outside, resolve));
    servers[0].send("known", hostPort, "127.0.0.1");
    await vi.waitFor(() => expect(received).toContain("known"));
    expect(received).toEqual(["known"]);
    network.unbindUdp("a");
  });

  it("refuses multicast, broadcast and the guest's own address", () => {
    const network = new TcpNetworkBackend({ udp: true });
    network.bindUdp("a", ANY, 4000, { receive: () => 0 });
    for (const address of [[224, 0, 0, 251], [255, 255, 255, 255], [0, 0, 0, 0], GUEST]) {
      expect(send(network, 4000, 9, "x", new Uint8Array(address))).toBe(EHOSTUNREACH);
    }
  });
});
