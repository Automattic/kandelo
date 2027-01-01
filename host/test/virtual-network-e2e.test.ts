import { afterAll, beforeAll, describe, expect, it, vi } from "vitest";
import { readFileSync } from "node:fs";
import * as net from "node:net";
import { resolveBinary, tryResolveBinary } from "../src/shared/binary-resolver";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { NodePlatformIO } from "../src/vfs/host-directories";
import { compileSdkFixture } from "./support/compile-sdk-fixture";
import { SessionRoom, type Run } from "./support/session-room";
import { runCentralizedProgram, type RunProgramOptions } from "./centralized-test-helper";


// This file hands each guest a 10s budget via runCentralizedProgram's
// `timeout`. Vitest's 5s default wall budget is smaller than that, so on any
// computer slower than a quiet CI runner the wall clock fires first and reports
// "Test timed out in 5000ms" instead of the guest timeout the test declared.
// Give the wall budget room to contain the guest budget; the guest timeout
// still fails the test with its own stdout/stderr diagnostics.
vi.setConfig({ testTimeout: 30_000 });

// Select all runtime inputs once, before any of the two-guest socket budgets start.
const kernelWasmBytes = readFileSync(resolveBinary("kernel.wasm"));
const ncPath = tryResolveBinary("programs/netcat/nc.wasm");
const fixtures = new Map<string, ReturnType<typeof compileSdkFixture>>();
beforeAll(() => {
  for (const name of ["virtual-udp-echo-server", "virtual-udp-echo-client", "virtual-tcp-echo-server", "virtual-tcp-echo-client"]) {
    fixtures.set(name, compileSdkFixture(new URL(`../../programs/${name}.c`, import.meta.url), [], { forkInstrument: true }));
  }
}, 600_000);
afterAll(() => { for (const fixture of fixtures.values()) fixture.cleanup(); });
const programPath = (name: string) => fixtures.get(name)!.programPath;
const load = (path: string) => Uint8Array.from(readFileSync(path)).buffer;

/** Run a server on computer 0 and, once it listens, a client on computer 1. */
async function twoComputers(
  server: { program: string; argv: string[]; stdin?: string }, kind: "bindings" | "tcpListeners", port: number,
  client: { program: string; argv: string[]; stdin?: string },
): Promise<[server: Run, client: Run]> {
  const room = await SessionRoom.open(2);
  const run = (computer: number, { program, argv, stdin }: typeof server) =>
    room.run(computer, load(program), argv, { stdin: new TextEncoder().encode(stdin ?? "") });
  try {
    const serving = run(0, server);
    // A server that fails early still reports its own diagnostics.
    await Promise.race([room.whenBound(0, kind, port), serving]);
    return await Promise.all([serving, run(1, client)]);
  } finally { await room.close(); }
}

function runNetworkProgram(options: RunProgramOptions): ReturnType<typeof runCentralizedProgram> {
  return runCentralizedProgram({ ...options, kernelWasmBytes });
}

function waitMs(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

async function unusedTcpPort(): Promise<number> {
  const server = net.createServer();
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  const port = (server.address() as net.AddressInfo).port;
  await new Promise<void>((resolve) => server.close(() => resolve()));
  return port;
}

async function connectLoopbackWithRetry(
  port: number,
  allowHalfOpen = false,
): Promise<net.Socket> {
  const deadline = Date.now() + 5_000;
  for (;;) {
    try {
      return await new Promise<net.Socket>((resolve, reject) => {
        const socket = new net.Socket({ allowHalfOpen });
        const onError = (error: Error) => {
          socket.destroy();
          reject(error);
        };
        socket.once("connect", () => {
          socket.off("error", onError);
          resolve(socket);
        });
        socket.once("error", onError);
        socket.connect({ host: "127.0.0.1", port });
      });
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "ECONNREFUSED" || Date.now() >= deadline) {
        throw error;
      }
      await waitMs(10);
    }
  }
}

async function waitForReusableTcpPort(port: number): Promise<void> {
  const deadline = Date.now() + 5_000;
  for (;;) {
    const server = net.createServer();
    try {
      await new Promise<void>((resolve, reject) => {
        server.once("error", reject);
        server.listen(port, "0.0.0.0", resolve);
      });
      await new Promise<void>((resolve) => server.close(() => resolve()));
      return;
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "EADDRINUSE" || Date.now() >= deadline) {
        throw error;
      }
      await waitMs(10);
    }
  }
}

async function readReplyAfterRequest(socket: net.Socket, request: string): Promise<Buffer> {
  const chunks: Buffer[] = [];
  return new Promise<Buffer>((resolve, reject) => {
    const timeout = setTimeout(() => {
      socket.destroy();
      reject(new Error("TCP reply timed out"));
    }, 5_000);
    let sawEnd = false;
    socket.on("data", (chunk) => chunks.push(chunk));
    socket.once("end", () => {
      sawEnd = true;
      clearTimeout(timeout);
      resolve(Buffer.concat(chunks));
    });
    socket.once("error", (error) => {
      clearTimeout(timeout);
      reject(error);
    });
    socket.once("close", (hadError) => {
      if (!sawEnd && !hadError) {
        clearTimeout(timeout);
        reject(new Error("TCP socket closed before orderly EOF"));
      }
    });
    socket.end(request);
  });
}

async function sendAfterPeerFin(
  socket: net.Socket,
  request: string,
  postFinBytes: number,
): Promise<Buffer> {
  const chunks: Buffer[] = [];
  return new Promise<Buffer>((resolve, reject) => {
    const timeout = setTimeout(() => {
      socket.destroy();
      reject(new Error("post-FIN exchange timed out"));
    }, 5_000);
    let sawEnd = false;
    socket.on("data", (chunk) => chunks.push(chunk));
    socket.once("end", () => {
      sawEnd = true;
      socket.end(Buffer.alloc(postFinBytes, 0x78));
    });
    socket.once("error", (error) => {
      clearTimeout(timeout);
      reject(error);
    });
    socket.once("close", (hadError) => {
      clearTimeout(timeout);
      if (hadError) {
        reject(new Error("post-FIN socket closed with an error"));
      } else if (!sawEnd) {
        reject(new Error("post-FIN socket closed before orderly EOF"));
      } else {
        resolve(Buffer.concat(chunks));
      }
    });
    socket.write(request);
  });
}

describe("programs on two computers of a session", () => {
  it("exchange datagrams with sendto and recvfrom", async () => {
    const port = 24123;
    const [server, client] = await twoComputers(
      { program: programPath("virtual-udp-echo-server"), argv: ["virtual-udp-echo-server", String(port)] },
      "bindings", port,
      { program: programPath("virtual-udp-echo-client"), argv: ["virtual-udp-echo-client", "10.89.0.1", String(port), "ping"] },
    );
    expect(server).toMatchObject({ exitCode: 0, stderr: "" });
    expect(client).toEqual({ exitCode: 0, stdout: `10.89.0.1 ${port} echo:ping\n`, stderr: "" });
  });

  it("connect, and still send after the other end has finished", async () => {
    const port = 24124;
    const postFinBytes = String(128 * 1024 + 123);
    const [server, client] = await twoComputers(
      { program: programPath("virtual-tcp-echo-server"), argv: ["virtual-tcp-echo-server", String(port), "half-close-bulk", postFinBytes] },
      "tcpListeners", port,
      { program: programPath("virtual-tcp-echo-client"), argv: ["virtual-tcp-echo-client", "10.89.0.1", String(port), "ping", postFinBytes] },
    );
    expect(server).toMatchObject({ exitCode: 0, stderr: "" });
    expect(client).toMatchObject({ exitCode: 0, stderr: "" });
    expect(client.stdout.trim()).toBe("echo:ping");
  });

  it("keep their ports to the session while it lasts", async () => {
    const port = await unusedTcpPort();
    const room = await SessionRoom.open(1, { publishTcpListeners: true });
    try {
      const serving = room.run(0, load(programPath("virtual-tcp-echo-server")), ["virtual-tcp-echo-server", String(port)]);
      await room.whenBound(0, "tcpListeners", port);
      await expect(new Promise((resolve, reject) => {
        net.connect(port, "127.0.0.1").once("connect", resolve).once("error", reject);
      })).rejects.toMatchObject({ code: "ECONNREFUSED" });
      await internals(room.hosts[0]!).leaveRemoteNetwork();
      const socket = await connectLoopbackWithRetry(port);
      expect((await readReplyAfterRequest(socket, "ping")).toString()).toBe("echo:ping");
      expect(await serving).toEqual({ exitCode: 0, stdout: "", stderr: "" });
      await waitForReusableTcpPort(port);
    } finally { await room.close(); }
  });

  it.skipIf(!ncPath)("talk with the packaged nc over TCP", async () => {
    const port = 24125;
    const [server, client] = await twoComputers(
      // No -w: in listen mode GNU netcat's -w only bounds the wait for the
      // client, whose launch can take longer than any short bound.
      { program: ncPath!, argv: ["nc", "-n", "-l", "-p", String(port)] }, "tcpListeners", port,
      { program: ncPath!, argv: ["nc", "-n", "-c", "10.89.0.1", String(port)], stdin: "from-nc\n" },
    );
    // GNU netcat shuts the connection down, then closes it with SO_LINGER and
    // no time to linger: a FIN, then a reset. The server reads the data and
    // whichever of the two has arrived by then.
    expect(server.stdout).toBe("from-nc\n");
    expect([
      { exitCode: 0, stderr: "" }, { exitCode: 1, stderr: "read(net): Connection reset by peer\n" },
    ]).toContainEqual({ exitCode: server.exitCode, stderr: server.stderr });
    expect(client.exitCode).toBe(0);
  });

  it.skipIf(!ncPath)("talk with the packaged nc over UDP", async () => {
    const port = 24126;
    const [server, client] = await twoComputers(
      { program: ncPath!, argv: ["nc", "-n", "-c", "-u", "-l", "-p", String(port)] }, "bindings", port,
      { program: ncPath!, argv: ["nc", "-n", "-u", "-c", "10.89.0.1", String(port)], stdin: "from-nc-udp\n" },
    );
    expect(server).toMatchObject({ exitCode: 0, stderr: "" });
    expect(server.stdout).toContain("from-nc-udp\n");
    expect(client.exitCode).toBe(0);
  });
});

describe("Node TCP guest socket integration", () => {
  it("keeps a fork-inherited accepted socket alive after the parent exits", async () => {
    const port = await unusedTcpPort();
    const bulkBytes = 2 * 1024 * 1024;
    let output = "";
    const print = (_pid: number, bytes: Uint8Array) => { output += new TextDecoder().decode(bytes); };
    // The child answers after its parent is gone, so the computer has to outlive
    // the program it was started for. runCentralizedProgram's does not.
    const computer = new NodeComputer({ publishTcpListeners: true, onStdout: print, onStderr: print });
    try {
      await computer.start({ from: "host", kernel: Uint8Array.from(kernelWasmBytes).buffer });
      const parent = computer.spawn(
        Uint8Array.from(readFileSync(programPath("virtual-tcp-echo-server"))).buffer,
        ["virtual-tcp-echo-server", String(port), "fork-bulk", String(bulkBytes)],
      ).then(({ exit }) => exit);
      const socket = await connectLoopbackWithRetry(port);
      expect(await parent, output).toBe(0);
      const response = await readReplyAfterRequest(socket, "ping");

      expect(output).toBe("");
      expect(response.subarray(0, 9).toString("utf8")).toBe("echo:ping");
      expect(response).toHaveLength(9 + bulkBytes);
      expect(response.subarray(9).every((byte) => byte === 0x78)).toBe(true);

      // The listener must remain tracked by the child after parent cleanup and
      // then close when the child becomes the final owner.
      await waitForReusableTcpPort(port);
    } finally {
      await computer.destroy();
    }
  }, 15_000);

  it("wakes a blocked accepted read on a zero-byte peer FIN", async () => {
    const port = await unusedTcpPort();
    const serverRun = runNetworkProgram({
      programPath: programPath("virtual-tcp-echo-server"),
      argv: ["virtual-tcp-echo-server", String(port)],
      io: new NodePlatformIO(),
      publishTcpListeners: true,
      timeout: 10_000,
    });

    const socket = await connectLoopbackWithRetry(port);
    await waitMs(100);
    const [server, response] = await Promise.all([
      serverRun,
      readReplyAfterRequest(socket, ""),
    ]);

    expect(server.exitCode).toBe(0);
    expect(server.stdout).toBe("");
    expect(server.stderr).toBe("");
    expect(response.toString("utf8")).toBe("echo:");
  }, 15_000);

  it("drains native data queued before FIN after guest SHUT_WR", async () => {
    const port = await unusedTcpPort();
    const postFinBytes = 128 * 1024 + 123;
    const serverRun = runNetworkProgram({
      programPath: programPath("virtual-tcp-echo-server"),
      argv: [
        "virtual-tcp-echo-server",
        String(port),
        "half-close-bulk",
        String(postFinBytes),
      ],
      io: new NodePlatformIO(),
      publishTcpListeners: true,
      timeout: 10_000,
    });

    const socket = await connectLoopbackWithRetry(port, true);
    const [server, response] = await Promise.all([
      serverRun,
      sendAfterPeerFin(socket, "ping", postFinBytes),
    ]);

    expect(server.exitCode).toBe(0);
    expect(server.stdout).toBe("");
    expect(server.stderr).toBe("");
    expect(response.toString("utf8")).toBe("echo:ping");
  }, 15_000);

  it("flushes a queued accepted reply after the guest closes and exits", async () => {
    const port = await unusedTcpPort();
    // Less than the pipe and the network hold for a reader that waits.
    const bulkBytes = 128 * 1024;
    const serverRun = runNetworkProgram({
      programPath: programPath("virtual-tcp-echo-server"),
      argv: ["virtual-tcp-echo-server", String(port), "bulk", String(bulkBytes)],
      io: new NodePlatformIO(),
      publishTcpListeners: true,
      timeout: 10_000,
    });

    const socket = await connectLoopbackWithRetry(port);
    const responsePromise = readReplyAfterRequest(socket, "ping");
    socket.pause();
    const server = await serverRun;

    // The previous bridge destroyed accepted sockets one second after the
    // owning pid exited. Keep the native reader paused beyond that boundary:
    // only a connection whose lifetime follows pipe/socket ownership can
    // retain and later flush the whole queued response.
    await waitMs(1_200);
    socket.resume();
    const response = await responsePromise;

    expect(server.exitCode).toBe(0);
    expect(server.stdout).toBe("");
    expect(server.stderr).toBe("");
    expect(response.subarray(0, 9).toString("utf8")).toBe("echo:ping");
    expect(response).toHaveLength(9 + bulkBytes);
    expect(response.subarray(9).every((byte) => byte === 0x78)).toBe(true);
  }, 15_000);
});
