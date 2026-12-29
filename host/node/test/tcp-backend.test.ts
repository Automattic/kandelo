import { afterEach, describe, expect, it } from "vitest";
import * as net from "node:net";
import { dnsLookupFailureErrno, TcpNetworkBackend } from "../src/networking/tcp-backend";
import { ERRNO } from "../../src/generated/abi";

const LOOPBACK = new Uint8Array([127, 0, 0, 1]);

/** Do what the kernel does: ask, and ask again when the connection changed. */
async function when<T>(backend: TcpNetworkBackend, ask: () => T): Promise<T> {
  for (;;) {
    const change = new Promise<void>((resolve) => { backend.changed = () => resolve(); });
    try {
      return ask();
    } catch (error) {
      if ((error as { errno?: number }).errno !== ERRNO.EAGAIN) throw error;
      await change;
    }
  }
}

async function listenLoopback(): Promise<{
  server: net.Server;
  port: number;
  accepted: Promise<{ data: string; ended: boolean }>;
}> {
  let resolveAccepted!: (value: { data: string; ended: boolean }) => void;
  let rejectAccepted!: (error: unknown) => void;
  const accepted = new Promise<{ data: string; ended: boolean }>((resolve, reject) => {
    resolveAccepted = resolve;
    rejectAccepted = reject;
  });

  const server = net.createServer((socket) => {
    const chunks: Buffer[] = [];
    socket.on("data", (chunk) => chunks.push(chunk));
    socket.on("end", () => {
      resolveAccepted({ data: Buffer.concat(chunks).toString("utf8"), ended: true });
    });
    socket.on("error", rejectAccepted);
  });

  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => resolve());
  });

  return {
    server,
    port: (server.address() as net.AddressInfo).port,
    accepted,
  };
}

const waitForConnected = (backend: TcpNetworkBackend, handle: number) => when(backend, () => {
  const status = backend.connectStatus(handle);
  if (status !== 0) throw Object.assign(new Error(`connect: errno ${Math.abs(status)}`), { errno: Math.abs(status) });
});
const receive = async (backend: TcpNetworkBackend, handle: number, length = 99) =>
  new TextDecoder().decode(await when(backend, () => backend.recv(handle, length)));

describe("TcpNetworkBackend hostname parsing", () => {
  it.each([
    ["2130706433", [127, 0, 0, 1]],
    ["127.1", [127, 0, 0, 1]],
    ["127.1.1", [127, 1, 0, 1]],
    ["127.0.0.1", [127, 0, 0, 1]],
  ])("resolves the decimal IPv4 form %s without DNS", (hostname, expected) => {
    const backend = new TcpNetworkBackend();
    expect(Array.from(backend.getaddrinfo(hostname))).toEqual(expected);
  });

  it.each([
    "4294967296",
    "1..2",
    "1.2.3.256",
    ".example.com",
    "foo_bar.localhost",
    `www.${"x".repeat(64)}.com`,
  ])("rejects the invalid hostname %s before DNS", (hostname) => {
    const backend = new TcpNetworkBackend();
    expect(() => backend.getaddrinfo(hostname)).toThrow("ENOENT");
  });
});

describe("TcpNetworkBackend", () => {
  const servers: net.Server[] = [];

  afterEach(async () => {
    await Promise.all(servers.splice(0).map((server) => new Promise<void>((resolve) => {
      server.close(() => resolve());
    })));
  });

  it("closes TCP sockets with an orderly FIN after queued bytes", async () => {
    const { server, port, accepted } = await listenLoopback();
    servers.push(server);

    const backend = new TcpNetworkBackend();
    backend.connect(7, LOOPBACK, port);
    await waitForConnected(backend, 7);

    expect(backend.send(7, new TextEncoder().encode("hello"))).toBe(5);
    backend.close(7);

    await expect(accepted).resolves.toEqual({ data: "hello", ended: true });
  });

  it("holds each side back while the other does not read", async () => {
    const { promise, resolve } = Promise.withResolvers<net.Socket>();
    const server = net.createServer((socket) => { socket.pause(); resolve(socket); });
    servers.push(server);
    await new Promise<void>((listening) => server.listen(0, "127.0.0.1", listening));
    const backend = new TcpNetworkBackend();
    backend.connect(10, LOOPBACK, (server.address() as net.AddressInfo).port);
    await waitForConnected(backend, 10);
    const peer = await promise;
    const total = 64 * 1024 * 1024;

    // The peer does not read: at some time nothing more is taken.
    const piece = new Uint8Array(65536).fill(7);
    let sent = 0;
    const send = () => { sent += backend.send(10, piece); };
    expect(() => { while (sent < total) send(); }).toThrowError(expect.objectContaining({ errno: ERRNO.EAGAIN }));
    let read = 0;
    peer.on("data", (data) => { read += data.length; }).resume();
    await when(backend, send);
    while (read < sent) await new Promise((next) => setImmediate(next));

    // This side does not read: the network keeps most of it.
    peer.write(new Uint8Array(total));
    await when(backend, () => backend.recv(10, 1));
    for (let turn = 0; turn < 200; turn++) await new Promise((next) => setImmediate(next));
    expect(peer.writableLength).toBeGreaterThan(total / 2);
    let received = 1;
    while (received < total) received += (await when(backend, () => backend.recv(10, 65536))).length;
    expect(received).toBe(total);
    backend.close(10);
    peer.destroy();
  });

  it("keeps the real writable half open after peer FIN", async () => {
    let acceptedSocket!: net.Socket;
    let resolveAccepted!: () => void;
    let resolveAfterFin!: (value: string) => void;
    const accepted = new Promise<void>((resolve) => { resolveAccepted = resolve; });
    const afterFin = new Promise<string>((resolve) => { resolveAfterFin = resolve; });
    const chunks: Buffer[] = [];

    const server = net.createServer({ allowHalfOpen: true }, (socket) => {
      acceptedSocket = socket;
      socket.on("data", (chunk) => {
        chunks.push(chunk);
        if (Buffer.concat(chunks).toString("utf8").includes("after-fin-two")) {
          resolveAfterFin(Buffer.concat(chunks).toString("utf8"));
        }
      });
      resolveAccepted();
    });
    servers.push(server);

    await new Promise<void>((resolve, reject) => {
      server.once("error", reject);
      server.listen(0, "127.0.0.1", () => resolve());
    });

    const backend = new TcpNetworkBackend();
    backend.connect(8, LOOPBACK, (server.address() as net.AddressInfo).port);
    await waitForConnected(backend, 8);
    await accepted;

    expect(backend.send(8, new TextEncoder().encode("before-fin"))).toBe(10);
    acceptedSocket.end();

    expect(await receive(backend, 8)).toBe("");

    expect(backend.send(8, new TextEncoder().encode("after-fin-one"))).toBe(13);
    expect(backend.send(8, new TextEncoder().encode("after-fin-two"))).toBe(13);
    await expect(afterFin).resolves.toBe("before-finafter-fin-oneafter-fin-two");

    backend.close(8);
    acceptedSocket.destroy();
  });

  it("reports a real reset after delivering bytes already read by Node", async () => {
    let acceptedSocket!: net.Socket;
    let resolveAccepted!: () => void;
    const accepted = new Promise<void>((resolve) => { resolveAccepted = resolve; });
    const server = net.createServer({ allowHalfOpen: true }, (socket) => {
      acceptedSocket = socket;
      resolveAccepted();
    });
    servers.push(server);

    await new Promise<void>((resolve, reject) => {
      server.once("error", reject);
      server.listen(0, "127.0.0.1", () => resolve());
    });

    const backend = new TcpNetworkBackend();
    backend.connect(9, LOOPBACK, (server.address() as net.AddressInfo).port);
    await waitForConnected(backend, 9);
    await accepted;
    acceptedSocket.write("delivered");
    // What arrived before the reset comes first.
    expect(await receive(backend, 9, 3)).toBe("del");
    acceptedSocket.resetAndDestroy();
    expect(await receive(backend, 9)).toBe("ivered");
    await expect(receive(backend, 9)).rejects.toMatchObject({ errno: ERRNO.ECONNRESET });
    expect(() => backend.send(9, new Uint8Array(1))).toThrowError(expect.objectContaining({ errno: ERRNO.ECONNRESET }));
    backend.close(9);
  });
});

describe("TcpNetworkBackend close", () => {
  it.each([
    ["in order by default", false, "end"],
    ["with a reset when asked", true, "ECONNRESET"],
  ])("ends the connection %s", async (_name, reset, expected) => {
    let resolveEnding!: (ending: string) => void;
    const ending = new Promise<string>((resolve) => { resolveEnding = resolve; });
    const server = net.createServer((socket) => {
      socket.resume();
      socket.on("end", () => resolveEnding("end"));
      socket.on("error", (error: NodeJS.ErrnoException) => resolveEnding(error.code ?? "error"));
    });
    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    try {
      const backend = new TcpNetworkBackend();
      backend.connect(11, LOOPBACK, (server.address() as net.AddressInfo).port);
      await waitForConnected(backend, 11);
      backend.close(11, reset);
      expect(await ending).toBe(expected);
    } finally {
      await new Promise<void>((resolve) => server.close(() => resolve()));
    }
  });
});

describe('Node TCP host shutdown',()=>{
 it('sends FIN while preserving reads and exposes its NAT-side local endpoint',async()=>{
  const server=net.createServer({allowHalfOpen:true},socket=>{socket.on('data',()=>{});socket.on('end',()=>socket.end('reply'));});
  await new Promise<void>(resolve=>server.listen(0,'127.0.0.1',resolve));
  const backend=new TcpNetworkBackend();
  try {
   backend.connect(41,LOOPBACK,(server.address() as net.AddressInfo).port);await waitForConnected(backend,41);
   // This machine's side of the NAT: the guest's own address, never the host's.
   expect(Array.from(backend.localEndpoint(41).addr)).toEqual([10,0,2,15]);expect(backend.localEndpoint(41).port).toBeGreaterThan(0);
   backend.send(41,new TextEncoder().encode('request'));backend.shutdown(41,1);
   expect(await receive(backend,41)).toBe('reply');
   expect(()=>backend.send(41,new Uint8Array([1]))).toThrowError(expect.objectContaining({errno:32}));
  }finally{backend.close(41);await new Promise<void>(resolve=>server.close(()=>resolve()));}
 });
});

describe("TcpNetworkBackend DNS failures", () => {
  it("carries a name the resolver does not know as ENOENT and other failures as EIO", () => {
    // Node's dns.lookup errors carry negative libuv errno values (-3008 for
    // ENOTFOUND); the kernel used to receive those and report EIO for all.
    expect(dnsLookupFailureErrno({ code: "ENOTFOUND" })).toBe(2);
    expect(dnsLookupFailureErrno({ code: "ENODATA" })).toBe(2);
    expect(dnsLookupFailureErrno({ code: "EAI_AGAIN" })).toBe(5);
    expect(dnsLookupFailureErrno({ code: "EAI_FAIL" })).toBe(5);
    expect(dnsLookupFailureErrno(undefined)).toBe(5);
  });
});
