import { strict as assert } from "node:assert";
import { randomBytes } from "node:crypto";
import { createSocket } from "node:dgram";
import { once } from "node:events";
import { createConnection, createServer } from "node:net";
import { setTimeout as delay } from "node:timers/promises";
import { test } from "node:test";
import { PrivateNetworkBackend } from "../../host/src/networking/private-network.ts";
import type { TcpConnectionPeer, UdpDatagram } from "../../host/src/types.ts";
import { startGateway } from "./gateway.ts";

async function until<T>(read: () => T | undefined): Promise<T> {
  const stop = Date.now() + 3000;
  do {
    const result = read();
    if (result !== undefined) return result;
    await delay(5);
  } while (Date.now() < stop);
  throw new Error("timed out waiting for socket state");
}

const address = process.env.KANDELO_GATEWAY_TEST_IPV4 ?? "127.0.0.1";
const addressBytes = new Uint8Array(address.split(".").map(Number));
const text = new TextEncoder().encode("hello gateway");
const token = randomBytes(32).toString("hex");

test("private gateway carries real TCP and UDP sockets and isolates sessions", { timeout: 10_000 }, async () => {
  const tcp = createServer({ allowHalfOpen: true }, socket => {
    socket.pipe(socket);
  });
  const udp = createSocket("udp4");
  tcp.listen(0, address);
  udp.bind(0, address);
  await Promise.all([once(tcp, "listening"), once(udp, "listening")]);
  udp.on("message", (buffer, peer) => udp.send(buffer, peer.port, peer.address));
  const tcpPort = (tcp.address() as { port: number }).port;
  const udpPort = udp.address().port;
  const gateway = await startGateway({
    listenPort: 0, socketAddress: address, token, origins: [],
    tcp: [`${address}:${tcpPort}`], udp: [`${address}:${udpPort}`], names: { echo: address },
  });
  const options = { url: `ws://127.0.0.1:${gateway.port}/network`, token };
  let backend: PrivateNetworkBackend | undefined;
  try {
    await assert.rejects(PrivateNetworkBackend.open({ ...options, token: randomBytes(32).toString("hex") }));
    backend = await PrivateNetworkBackend.open(options);
    const network = backend;
    await assert.rejects(PrivateNetworkBackend.open(options));
    assert.deepEqual(network.getaddrinfo("echo"), addressBytes);
    assert.throws(() => network.connect(1, addressBytes, tcpPort === 1 ? 2 : 1), { errno: 113 });

    network.connect(2, addressBytes, tcpPort);
    await until(() => network.connectStatus(2) === 0 ? true : undefined);
    const payload = new Uint8Array(32_768).fill(0xf8);
    const first = network.send(2, payload);
    assert.equal(first, 16_384);
    assert.equal(await until(() => {
      try { return network.send(2, payload.subarray(first)); }
      catch (error) { if ((error as { errno?: number }).errno !== 11) throw error; }
    }), payload.length - first);
    network.shutdown(2, 1);
    const recv = () => {
      try { return network.recv(2, payload.length, 0); }
      catch (error) { if ((error as { errno?: number }).errno !== 11) throw error; }
    };
    const chunks = [];
    for (let chunk = await until(recv); chunk.length; chunk = await until(recv)) chunks.push(chunk);
    assert.deepEqual(Buffer.concat(chunks), Buffer.from(payload));
    network.close(2);

    let observed: UdpDatagram | undefined;
    assert.equal(network.bindUdp("udp", network.localAddress, 49152, { receive(packet) { observed = packet; return 0; } }), 0);
    const outgoing = { srcAddr: network.localAddress, srcPort: 49152, dstAddr: addressBytes, dstPort: udpPort, data: text };
    assert.equal(network.sendDatagram({ ...outgoing, dstPort: udpPort === 1 ? 2 : 1 }), 113);
    assert.equal(network.sendDatagram(outgoing), 0);
    const reply = await until(() => observed);
    assert.deepEqual(reply.data, text);
    assert.deepEqual(reply.srcAddr, addressBytes);
    assert.equal(reply.srcPort, udpPort);
    network.unbindUdp("udp");
  } finally {
    backend?.dispose();
    gateway.close();
    tcp.close();
    udp.close();
  }
});

test("published TCP and UDP reach only explicitly bound guest ports", { timeout: 10_000 }, async () => {
  const tcpReservation = createServer();
  const udpReservation = createSocket("udp4");
  tcpReservation.listen(0, address);
  udpReservation.bind(0, address);
  await Promise.all([once(tcpReservation, "listening"), once(udpReservation, "listening")]);
  const tcpPort = (tcpReservation.address() as { port: number }).port;
  const udpPort = udpReservation.address().port;
  await Promise.all([
    new Promise<void>(resolve => tcpReservation.close(() => resolve())),
    new Promise<void>(resolve => udpReservation.close(resolve)),
  ]);
  const gateway = await startGateway({
    listenPort: 0, socketAddress: address, token, origins: [],
    publishTcp: [tcpPort], publishUdp: [udpPort],
  });
  const udp = createSocket("udp4");
  let backend: PrivateNetworkBackend | undefined;
  let tcp: ReturnType<typeof createConnection> | undefined;
  try {
    backend = await PrivateNetworkBackend.open({ url: `ws://127.0.0.1:${gateway.port}/network`, token });
    const network = backend;
    let incoming: TcpConnectionPeer | undefined;
    assert.equal(network.listenTcp("tcp", network.localAddress, tcpPort, {
      accept(peer, local) {
        assert.equal(local.port, tcpPort);
        incoming = peer;
        return 0;
      },
    }), 0);

    tcp = createConnection({ host: address, port: tcpPort, localAddress: address });
    await once(tcp, "connect");
    tcp.write(text);
    const peer = await until(() => incoming);
    const read = () => {
      try { return peer.recv(32, 0); }
      catch (error) { if ((error as { errno?: number }).errno !== 11) throw error; }
    };
    assert.deepEqual(await until(read), text);
    const tcpReply = once(tcp, "data");
    assert.equal(peer.send(text, 0), text.length);
    assert.deepEqual((await tcpReply)[0], Buffer.from(text));
    peer.close();

    let observed: UdpDatagram | undefined;
    assert.equal(network.bindUdp("udp", network.localAddress, udpPort, {
      receive(packet) { observed = packet; return 0; },
    }), 0);
    udp.bind(0, address);
    await once(udp, "listening");
    udp.send(text, udpPort, address);
    const packet = await until(() => observed);
    assert.equal(packet.dstPort, udpPort);
    assert.equal(packet.srcPort, udp.address().port);
    const udpReply = once(udp, "message");
    assert.equal(network.sendDatagram({
      srcAddr: packet.dstAddr, srcPort: packet.dstPort,
      dstAddr: packet.srcAddr, dstPort: packet.srcPort, data: packet.data,
    }), 0);
    assert.deepEqual((await udpReply)[0], Buffer.from(text));
  } finally {
    udp.close();
    tcp?.destroy();
    backend?.dispose();
    gateway.close();
  }
});
