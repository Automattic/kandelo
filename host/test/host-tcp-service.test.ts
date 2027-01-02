import { readFileSync } from "node:fs";
import { MessageChannel } from "node:worker_threads";
import { afterEach, describe, expect, it, vi } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { WebGateway } from "../src/networking/web-gateway";
import { HostTcpServiceEndpoint, type HostTcpConnection } from "../src/networking/host-tcp-service";
import { ServiceNetwork } from "../src/networking/service-network";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { SessionRoom } from "./support/session-room";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

const SERVICE = new Uint8Array([192, 0, 2, 1]);
const PEER = { pid: 123, uid: 1000, gid: 1001 };
const networks: ServiceNetwork[] = [];
afterEach(() => { for (const network of networks.splice(0)) network.dispose(); });
const errnoOf = (run: () => unknown) => { try { run(); return 0; } catch (error) { return (error as { errno?: number }).errno; } };

function computer(outside?: WebGateway) {
  const network = new ServiceNetwork(outside); networks.push(network);
  return network;
}

/** A service on SERVICE:port whose connections arrive in `connections`. */
function serve(network: ServiceNetwork, port = 7022) {
  const connections: HostTcpConnection[] = [];
  const arrived: (() => void)[] = [];
  const { port1, port2 } = new MessageChannel();
  const endpoint = new HostTcpServiceEndpoint(SERVICE, port, port1, (connection) => {
    connections.push(connection); for (const wake of arrived.splice(0)) wake();
  });
  network.add(Array.from(SERVICE), port, port2);
  const next = async () => {
    while (!connections.length) await new Promise<void>((resolve) => arrived.push(resolve));
    return connections.shift()!;
  };
  return { endpoint, next };
}

/** Drive a guest handle: retry until it stops answering EAGAIN. */
async function retry<T>(run: () => T): Promise<T> {
  for (let i = 0; i < 2000; i++) {
    try { return run(); } catch (error) {
      if ((error as { errno?: number }).errno !== 11) throw error;
      await new Promise((resolve) => setTimeout(resolve, 1));
    }
  }
  throw new Error("still EAGAIN");
}

async function readAll(readable: ReadableStream<Uint8Array>): Promise<Uint8Array> {
  const chunks: Uint8Array[] = [];
  for await (const chunk of readable as unknown as AsyncIterable<Uint8Array>) chunks.push(chunk);
  const out = new Uint8Array(chunks.reduce((n, c) => n + c.length, 0));
  let offset = 0;
  for (const chunk of chunks) { out.set(chunk, offset); offset += chunk.length; }
  return out;
}

describe("host TCP services in a computer's network", () => {
  it("routes a guest connect to the embedder and carries both directions with half-close", async () => {
    const network = computer();
    const service = serve(network);
    expect(errnoOf(() => network.connect(1, SERVICE, 7022))).toBe(13);
    network.connect(1, SERVICE, 7022, undefined, PEER);
    await vi.waitFor(() => expect(network.connectStatus(1)).toBe(0));
    expect(network.localEndpoint(1).addr).toEqual(new Uint8Array([192, 0, 2, 2]));
    const connection = await service.next();
    expect(connection.remote.address).toBe("192.0.2.2");
    expect(connection.peer).toEqual(PEER);

    // Guest -> host, then the guest's FIN ends the host's readable.
    const request = new TextEncoder().encode("hello host");
    expect(network.send(1, request)).toBe(request.length);
    network.shutdown(1, 1);
    expect(new TextDecoder().decode(await readAll(connection.readable))).toBe("hello host");

    // Host -> guest, then the host's half-close is EOF for the guest.
    const writer = connection.writable.getWriter();
    await writer.write(new TextEncoder().encode("hello guest"));
    await writer.close();
    expect(new TextDecoder().decode(await retry(() => network.recv(1, 64)))).toBe("hello guest");
    expect((await retry(() => network.recv(1, 64))).length).toBe(0);
    network.close(1);
    service.endpoint.close();
  });

  it("moves a megabyte through the window in both directions", async () => {
    const network = computer();
    const service = serve(network);
    network.connect(7, SERVICE, 7022, undefined, PEER);
    await vi.waitFor(() => expect(network.connectStatus(7)).toBe(0));
    const connection = await service.next();
    // The service echoes; streams apply backpressure on each side.
    const echoed = connection.readable.pipeTo(connection.writable);
    const total = 1024 * 1024;
    const payload = new Uint8Array(total).map((_, i) => (i * 7) & 255);
    let sent = 0;
    const back: Uint8Array[] = [];
    let received = 0;
    while (received < total) {
      if (sent < total) {
        try { sent += network.send(7, payload.subarray(sent, Math.min(total, sent + 16384))); }
        catch (error) { if ((error as { errno?: number }).errno !== 11) throw error; }
        if (sent === total) network.shutdown(7, 1);
      }
      try {
        const data = network.recv(7, 65536);
        back.push(data); received += data.length;
      } catch (error) {
        if ((error as { errno?: number }).errno !== 11) throw error;
        await new Promise((resolve) => setTimeout(resolve, 0));
      }
    }
    await echoed;
    const joined = new Uint8Array(total);
    let offset = 0;
    for (const chunk of back) { joined.set(chunk, offset); offset += chunk.length; }
    expect(joined).toEqual(payload);
    network.close(7);
    service.endpoint.close();
  });

  it("resets open connections and stops routing once the embedder closes the service", async () => {
    const fallback = new WebGateway();
    const connectFallback = vi.spyOn(fallback, "connect");
    const network = computer(fallback);
    expect(errnoOf(() => network.connect(2, SERVICE, 7022))).toBe(111);
    const service = serve(network);
    expect(errnoOf(() => network.connect(2, SERVICE, 7023))).toBe(111);
    network.connect(3, SERVICE, 7022, undefined, PEER);
    await vi.waitFor(() => expect(network.connectStatus(3)).toBe(0));
    await service.next();
    service.endpoint.close();
    await expect(retry(() => network.recv(3, 16))).rejects.toMatchObject({ errno: 104 });
    network.close(3);
    expect(errnoOf(() => network.connect(4, SERVICE, 7022))).toBe(111);
    expect(connectFallback).not.toHaveBeenCalled();
  });

  it("refuses a second service on the same endpoint and the session's subnet", () => {
    const network = computer();
    serve(network);
    const { port2 } = new MessageChannel();
    expect(errnoOf(() => network.add(Array.from(SERVICE), 7022, port2))).toBe(98);
    const { port2: other } = new MessageChannel();
    expect(errnoOf(() => network.add([10, 89, 0, 9], 7022, other))).toBe(99);
    const { port2: loopback } = new MessageChannel();
    expect(errnoOf(() => network.add([127, 0, 0, 1], 7022, loopback))).toBe(22);
  });
});

const fixture = new URL("./fixtures/host-tcp-service-client.wasm", import.meta.url);
const serviceArgs = ["host-tcp-service-client", "192.0.2.1", "7022"];

function echoUppercase(connection: HostTcpConnection): Promise<void> {
  return connection.readable.pipeThrough(new TransformStream<Uint8Array, Uint8Array>({
    transform: (chunk, controller) => controller.enqueue(chunk.map((b) => b >= 97 && b <= 122 ? b - 32 : b)),
  })).pipeTo(connection.writable);
}

describe("a guest program reaching a host TCP service (Node host)", () => {
  it("does not share it with the other computers of a session", async () => {
    const room = await SessionRoom.open(2);
    try {
      const echoes: Promise<void>[] = [];
      await internals(room.hosts[0]!).serveHostTcp("192.0.2.1", 7022, (connection) => { echoes.push(echoUppercase(connection)); });
      const program = new Uint8Array(readFileSync(fixture)).buffer;
      for (const address of ["192.0.2.1", room.address(0)]) {
        expect(await room.run(1, program, ["host-tcp-service-client", address, "7022", "0"]))
          .toEqual({ exitCode: 0, stdout: "connect: Connection refused (111)\n", stderr: "" });
      }
      expect((await room.run(0, program, [...serviceArgs, "300000"])).exitCode).toBe(0);
      // In a session the computer's own address is the session's.
      expect(await room.run(0, program, [...serviceArgs, "1", "from", room.address(0)]))
        .toMatchObject({ exitCode: 0, stdout: expect.stringContaining(`local ${room.address(0)}:`), stderr: "" });
      await Promise.all(echoes);
    } finally { await room.close(); }
  }, 60_000);

  async function image() {
    const fs = KandeloImageFs.create();
    for (const dir of ["/etc", "/tmp", "/root"]) fs.mkdir(dir, 0o755);
    fs.writeFile("/etc/hosts", new TextEncoder().encode("127.0.0.1 localhost\n"), 0o644);
    return fs.saveImage();
  }

  it("blocking connect, poll and half-close work through serveHostTcp()", async () => {
    let stdout = "";
    let stderr = "";
    const decoder = new TextDecoder();
    const host = new NodeComputer({
      maxProgramMemoryBytes: 256 * 1024 * 1024,
      enableTcpNetwork: true,
      onStdout: (_pid, bytes) => { stdout += decoder.decode(bytes); },
      onStderr: (_pid, bytes) => { stderr += decoder.decode(bytes); },
    });
    try {
      await host.start({ from: await image() });
      const bytes = new Uint8Array(readFileSync(fixture)).buffer;
      expect(await (await host.spawn(bytes, ["host-tcp-service-client", "192.0.2.1", "7022", "0"])).exit).toBe(0);
      expect(stdout).toBe("connect: Connection refused (111)\n");
      expect(stderr).toBe("");
      stdout = "";

      const peers: HostTcpConnection["peer"][] = [];
      const remotes: HostTcpConnection["remote"][] = [];
      let echo: Promise<void> | undefined;
      const service = await internals(host).serveHostTcp("192.0.2.1", 7022, (connection) => {
        peers.push(connection.peer);
        remotes.push(connection.remote);
        echo = echoUppercase(connection);
      });
      const status = await (await host.spawn(bytes, [...serviceArgs, "300000"], { uid: 1000, gid: 1001 })).exit;
      await echo;
      expect(stderr).toBe("");
      expect(status).toBe(0);
      expect(peers).toHaveLength(1);
      expect(peers[0]).toEqual({ pid: expect.any(Number), uid: 1000, gid: 1001 });
      expect(stdout).toContain(`peer ${peers[0]!.pid} 1000 1001 real 1000 1001`);
      expect(stdout).toContain("local 192.0.2.2");
      expect(stdout).toMatch(/sent 300000 received 300000 sum \d+ upper-cased/);

      stdout = "";
      expect(await (await host.spawn(bytes, [...serviceArgs, "1", "bound-effective"])).exit).toBe(0);
      await echo;
      expect(stderr).toBe("");
      expect(peers).toHaveLength(2);
      expect(peers[1]).toEqual({ pid: expect.any(Number), uid: 1234, gid: 2345 });
      expect(stdout).toContain("local 192.0.2.2:31523");
      expect(stdout).toContain(`peer ${peers[1]!.pid} 1234 2345 real 0 0`);

      // From the computer's own address, but not from the loopback one.
      stdout = "";
      expect(await (await host.spawn(bytes, [...serviceArgs, "1", "from", "127.0.0.1"])).exit).toBe(1);
      expect(stdout).toBe("connect: Address not available (99)\n");
      stdout = "";
      expect(await (await host.spawn(bytes, [...serviceArgs, "1", "from", "10.0.2.15"])).exit, stdout).toBe(0);
      await echo;
      const [, port] = stdout.match(/^local 10\.0\.2\.15:(\d+)$/m)!;
      expect(remotes).toEqual([
        { address: "192.0.2.2", port: expect.any(Number) },
        { address: "192.0.2.2", port: 31523 },
        { address: "10.0.2.15", port: Number(port) },
      ]);

      service.close();
      await service.closed;
    } finally { await host.destroy(); }
  }, 60_000);

  it("connects the embedder to a server in the computer", async () => {
    const server = compileSdkFixture(new URL("./fixtures/host-tcp-echo.c", import.meta.url));
    const host = new NodeComputer({ maxProgramMemoryBytes: 256 * 1024 * 1024 });
    try {
      await host.start({ from: await image() });
      await expect(host.connectToGuest(7100)).rejects.toThrow("No program listens on port 7100");
      const listening = host.whenListening(7100);
      const exit = host.spawn(new Uint8Array(readFileSync(server.programPath)).buffer, ["host-tcp-echo", "7100"]).then(({ exit }) => exit);
      await listening;
      const data = new Uint8Array(1_000_000).map((_, at) => (at * 7) & 255);
      for (let turn = 0; turn < 2; turn++) {
        const connection = await host.connectToGuest(7100);
        const writer = connection.writable.getWriter();
        const answer = readAll(connection.readable);
        await writer.write(data);
        // The server sees the end, answers what is left and closes.
        await writer.close();
        expect(await answer).toEqual(data);
      }
      const connection = await host.connectToGuest(7100);
      connection.abort();
      expect(await exit).toBe(0);
    } finally {
      await host.destroy();
      server.cleanup();
    }
  }, 60_000);

  it("reports the effective credentials of a program run by sudo", async () => {
    const program = "/usr/bin/host-tcp-service-client-test";
    let stdout = "";
    let stderr = "";
    const peers: HostTcpConnection["peer"][] = [];
    const echoes: Promise<void>[] = [];
    const host = new NodeComputer({
      onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
      onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
    });
    try {
      await host.start({ from: "default" });
      await host.writeFileToVfs(program, readFileSync(fixture), 0o755);
      await internals(host).serveHostTcp("192.0.2.1", 7022, (connection) => {
        peers.push(connection.peer);
        echoes.push(echoUppercase(connection));
      });

      const command = 'exec /usr/bin/sudo -S -p "" -- "$@"';
      const sudo = await host.spawn("/bin/bash", [
        "bash", "--noprofile", "--norc", "-c", command, "sudo-test", program, "192.0.2.1", "7022", "1",
      ], {
        uid: 1000,
        // Maker has wheel as a supplementary group at login. Supply it as the
        // primary group to exercise the installed sudoers policy in this probe.
        gid: 10,
        stdin: new TextEncoder().encode("kandelo\n"),
      });
      expect(await sudo.exit, stderr).toBe(0);
      await Promise.all(echoes);
      expect(peers).toEqual([{ pid: expect.any(Number), uid: 0, gid: 0 }]);
      expect(stdout).toContain(`peer ${peers[0]!.pid} 0 0`);
    } finally { await host.destroy(); }
  }, 60_000);
});
