import { afterEach, describe, expect, it } from "vitest";
import * as net from "node:net";
import { dnsLookupFailureErrno, TcpNetworkBackend } from "../src/networking/tcp-backend";
import { NET_READINESS } from "../src/generated/abi";

const LOOPBACK = new Uint8Array([127, 0, 0, 1]);
// The backend reports observable facts, not `poll` revents: the POSIX
// readiness decision belongs to the kernel (`runtime_core::net_readiness`).
const RECV_READY = NET_READINESS.RECV_READY;
const NET_ERROR = NET_READINESS.ERROR;
const MSG_PEEK = 0x0002;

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

async function waitForConnected(backend: TcpNetworkBackend, handle: number): Promise<void> {
  const deadline = Date.now() + 2_000;
  while (Date.now() < deadline) {
    const status = backend.connectStatus(handle);
    if (status === 0) return;
    if (status > 0) throw new Error(`connect failed with errno ${status}`);
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
  throw new Error("connect timed out");
}

async function waitForReadable(backend: TcpNetworkBackend, handle: number): Promise<void> {
  const deadline = Date.now() + 2_000;
  while (Date.now() < deadline) {
    if ((backend.readiness(handle) & RECV_READY) !== 0) return;
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
  throw new Error("readable data timed out");
}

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

    expect(backend.send(7, new TextEncoder().encode("hello"), 0)).toBe(5);
    backend.close(7);

    await expect(accepted).resolves.toEqual({ data: "hello", ended: true });
  });

  it("honors MSG_PEEK on real Node TCP sockets", async () => {
    let acceptedSocket!: net.Socket;
    let resolveAccepted!: () => void;
    const accepted = new Promise<void>((resolve) => { resolveAccepted = resolve; });
    const server = net.createServer((socket) => {
      acceptedSocket = socket;
      resolveAccepted();
    });
    servers.push(server);
    await new Promise<void>((resolve, reject) => {
      server.once("error", reject);
      server.listen(0, "127.0.0.1", () => resolve());
    });

    const backend = new TcpNetworkBackend();
    backend.connect(10, LOOPBACK, (server.address() as net.AddressInfo).port);
    await waitForConnected(backend, 10);
    await accepted;
    acceptedSocket.write("peek-data");
    await waitForReadable(backend, 10);

    expect(new TextDecoder().decode(backend.recv(10, 4, MSG_PEEK))).toBe("peek");
    expect(new TextDecoder().decode(backend.recv(10, 9, 0))).toBe("peek-data");

    backend.close(10);
    acceptedSocket.destroy();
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

    expect(backend.send(8, new TextEncoder().encode("before-fin"), 0)).toBe(10);
    acceptedSocket.end();

    const deadline = Date.now() + 2_000;
    for (;;) {
      try {
        const eof = backend.recv(8, 16, 0);
        if (eof.length === 0) break;
      } catch (error) {
        if ((error as Error & { errno?: number }).errno !== 11) throw error;
      }
      if (Date.now() > deadline) throw new Error("recv EOF timed out");
      await new Promise((resolve) => setTimeout(resolve, 5));
    }

    expect(backend.send(8, new TextEncoder().encode("after-fin-one"), 0)).toBe(13);
    expect(backend.send(8, new TextEncoder().encode("after-fin-two"), 0)).toBe(13);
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
    await waitForReadable(backend, 9);
    acceptedSocket.resetAndDestroy();

    const deadline = Date.now() + 2_000;
    while ((backend.readiness(9) & NET_ERROR) === 0) {
      if (Date.now() > deadline) throw new Error("reset observation timed out");
      await new Promise((resolve) => setTimeout(resolve, 5));
    }

    // The errno the engine actually observed rides along with the error fact,
    // so SO_ERROR reports ECONNRESET because the socket was reset — not
    // because a transport layer picked ECONNRESET as its generic failure.
    expect(backend.readiness(9) >>> NET_READINESS.ERRNO_SHIFT).toBe(104);
    expect(backend.readiness(9) & NET_READINESS.RECV_READY).toBe(NET_READINESS.RECV_READY);
    expect(new TextDecoder().decode(backend.recv(9, 16, 0))).toBe("delivered");
    expect(() => backend.recv(9, 16, 0)).toThrowError(expect.objectContaining({ errno: 104 }));

    expect(() => backend.send(9, new TextEncoder().encode("after-reset"), 0))
      .toThrowError(/ECONNRESET/);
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
   backend.send(41,new TextEncoder().encode('request'),0);backend.shutdown(41,1);await waitForReadable(backend,41);
   expect(new TextDecoder().decode(backend.recv(41,99,0))).toBe('reply');
   expect(()=>backend.send(41,new Uint8Array([1]),0)).toThrowError(expect.objectContaining({errno:32}));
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
