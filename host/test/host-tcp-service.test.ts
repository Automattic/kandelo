import { readFileSync } from "node:fs";
import { MessageChannel } from "node:worker_threads";
import { afterEach, describe, expect, it, vi } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { resolveBinary } from "../src/binary-resolver";
import { NET_READINESS } from "../src/generated/abi";
import { FetchNetworkBackend } from "../src/networking/fetch-backend";
import { HostTcpServiceEndpoint, type HostTcpConnection } from "../src/networking/host-tcp-service";
import { RemoteSegmentRuntime, SessionNetwork } from "../src/networking/remote-segment-runtime";
import { NodeKernelHost } from "../src/node-kernel-host";

const SERVICE = new Uint8Array([192, 0, 2, 1]);
const PEER = { pid: 123, uid: 1000, gid: 1001 };
const runtimes: RemoteSegmentRuntime[] = [];
afterEach(() => { for (const runtime of runtimes.splice(0)) runtime.close(); });
const errnoOf = (run: () => unknown) => { try { run(); return 0; } catch (error) { return (error as { errno?: number }).errno; } };

function machine(fallback?: FetchNetworkBackend) {
  const runtime = new RemoteSegmentRuntime(); runtimes.push(runtime);
  return { runtime, network: runtime.install(fallback) as SessionNetwork };
}

/** A service on SERVICE:port whose connections arrive in `connections`. */
function serve(runtime: RemoteSegmentRuntime, port = 7022) {
  const connections: HostTcpConnection[] = [];
  const arrived: (() => void)[] = [];
  const { port1, port2 } = new MessageChannel();
  const endpoint = new HostTcpServiceEndpoint(SERVICE, port, port1, (connection) => {
    connections.push(connection); for (const wake of arrived.splice(0)) wake();
  });
  runtime.addHostTcpService(Array.from(SERVICE), port, port2);
  const next = async () => {
    while (!connections.length) await new Promise<void>((resolve) => arrived.push(resolve));
    return connections.shift()!;
  };
  return { endpoint, next };
}

/** Drive a guest handle as the kernel would: retry until it stops answering EAGAIN. */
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

describe("host TCP services in the session network", () => {
  it("routes a guest connect to the embedder and carries both directions with half-close", async () => {
    const { runtime, network } = machine();
    const service = serve(runtime);
    expect(errnoOf(() => network.connect(1, SERVICE, 7022))).toBe(13);
    network.connect(1, SERVICE, 7022, undefined, PEER);
    await vi.waitFor(() => expect(network.connectStatus(1)).toBe(0));
    expect(network.localEndpoint(1).addr).toEqual(new Uint8Array([192, 0, 2, 2]));
    const connection = await service.next();
    expect(connection.remote.address).toBe("192.0.2.2");
    expect(connection.peer).toEqual(PEER);

    // Guest -> host, then the guest's FIN ends the host's readable.
    const request = new TextEncoder().encode("hello host");
    expect(await retry(() => network.send(1, request, 0))).toBe(request.length);
    network.shutdown(1, 1);
    expect(new TextDecoder().decode(await readAll(connection.readable))).toBe("hello host");

    // Host -> guest, then the host's half-close is EOF for the guest.
    const writer = connection.writable.getWriter();
    await writer.write(new TextEncoder().encode("hello guest"));
    await writer.close();
    expect(new TextDecoder().decode(await retry(() => network.recv(1, 64, 0)))).toBe("hello guest");
    await vi.waitFor(() => expect(network.readiness(1) & NET_READINESS.RECV_EOF).toBeTruthy());
    expect(network.recv(1, 64, 0).length).toBe(0);
    network.close(1);
    service.endpoint.close();
  });

  it("moves a megabyte through the credit window in both directions", async () => {
    const { runtime, network } = machine();
    const service = serve(runtime);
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
        try { sent += network.send(7, payload.subarray(sent, Math.min(total, sent + 16384)), 0); }
        catch (error) { if ((error as { errno?: number }).errno !== 11) throw error; }
        if (sent === total) network.shutdown(7, 1);
      }
      try {
        const data = network.recv(7, 65536, 0);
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
    const fallback = new FetchNetworkBackend();
    const connectFallback = vi.spyOn(fallback, "connect");
    const { runtime, network } = machine(fallback);
    expect(errnoOf(() => network.connect(2, SERVICE, 7022))).toBe(111);
    const service = serve(runtime);
    expect(errnoOf(() => network.connect(2, SERVICE, 7023))).toBe(111);
    network.connect(3, SERVICE, 7022, undefined, PEER);
    await vi.waitFor(() => expect(network.connectStatus(3)).toBe(0));
    await service.next();
    service.endpoint.close();
    await vi.waitFor(() => expect(network.readiness(3) & NET_READINESS.ERROR).toBeTruthy());
    expect(errnoOf(() => network.recv(3, 16, 0))).toBe(104);
    network.close(3);
    expect(errnoOf(() => network.connect(4, SERVICE, 7022))).toBe(111);
    expect(connectFallback).not.toHaveBeenCalled();
  });

  it("keeps a host TCP service private from another machine in its network session", async () => {
    const host = machine();
    const joiner = machine(new FetchNetworkBackend());
    const service = serve(host.runtime);
    const hostAddress = host.runtime.host();
    const { port1, port2 } = new MessageChannel();
    host.runtime.attachPeer({ port: port1, maxPayload: 65507, maxControlBytes: 65536 });
    await expect(joiner.runtime.join({ port: port2, maxPayload: 65507, maxControlBytes: 65536 }))
      .resolves.toBe("10.89.0.2");

    const sessionAddress = new Uint8Array(hostAddress.split(".").map(Number));
    expect(joiner.runtime.snapshot().tcpListeners).toEqual([]);
    expect(errnoOf(() => joiner.network.connect(1, SERVICE, 7022, undefined, PEER))).toBe(111);
    joiner.network.connect(2, sessionAddress, 7022, undefined, PEER);
    await vi.waitFor(() => expect(joiner.network.connectStatus(2)).toBe(111));
    joiner.network.close(2);

    host.network.connect(3, SERVICE, 7022, undefined, PEER);
    await vi.waitFor(() => expect(host.network.connectStatus(3)).toBe(0));
    expect((await service.next()).remote.address).toBe("192.0.2.2");
    host.network.close(3);
  });

  it("refuses a second service on the same endpoint and the session's subnet", () => {
    const { runtime } = machine();
    serve(runtime);
    const { port2 } = new MessageChannel();
    expect(errnoOf(() => runtime.addHostTcpService(Array.from(SERVICE), 7022, port2))).toBe(98);
    const { port2: other } = new MessageChannel();
    expect(errnoOf(() => runtime.addHostTcpService([10, 89, 0, 9], 7022, other))).toBe(99);
    const { port2: loopback } = new MessageChannel();
    expect(errnoOf(() => runtime.addHostTcpService([127, 0, 0, 1], 7022, loopback))).toBe(22);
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
    const host = new NodeKernelHost({
      rootfsImage: await image(),
      maxPages: 4096,
      enableTcpNetwork: true,
      onStdout: (_pid, bytes) => { stdout += decoder.decode(bytes); },
      onStderr: (_pid, bytes) => { stderr += decoder.decode(bytes); },
    });
    try {
      await host.init();
      const bytes = new Uint8Array(readFileSync(fixture)).buffer;
      expect(await host.spawn(bytes, ["host-tcp-service-client", "192.0.2.1", "7022", "0"])).toBe(0);
      expect(stdout).toBe("connect: Connection refused (111)\n");
      expect(stderr).toBe("");
      stdout = "";

      const peers: HostTcpConnection["peer"][] = [];
      let echo: Promise<void> | undefined;
      const service = await host.serveHostTcp("192.0.2.1", 7022, (connection) => {
        peers.push(connection.peer);
        echo = echoUppercase(connection);
      });
      const status = await host.spawn(bytes, [...serviceArgs, "300000"], { uid: 1000, gid: 1001 });
      await echo;
      expect(stderr).toBe("");
      expect(status).toBe(0);
      expect(peers).toHaveLength(1);
      expect(peers[0]).toEqual({ pid: expect.any(Number), uid: 1000, gid: 1001 });
      expect(stdout).toContain(`peer ${peers[0]!.pid} 1000 1001 real 1000 1001`);
      expect(stdout).toContain("local 192.0.2.2");
      expect(stdout).toMatch(/sent 300000 received 300000 sum \d+ upper-cased/);

      stdout = "";
      expect(await host.spawn(bytes, [...serviceArgs, "1", "bound-effective"])).toBe(0);
      await echo;
      expect(stderr).toBe("");
      expect(peers).toHaveLength(2);
      expect(peers[1]).toEqual({ pid: expect.any(Number), uid: 1234, gid: 2345 });
      expect(stdout).toContain("local 192.0.2.2:31523");
      expect(stdout).toContain(`peer ${peers[1]!.pid} 1234 2345 real 0 0`);

      service.close();
      await service.closed;
    } finally { await host.destroy(); }
  }, 60_000);

  it("reports the effective credentials of a program run by sudo", async () => {
    const program = "/usr/bin/host-tcp-service-client-test";
    let stdout = "";
    let stderr = "";
    const peers: HostTcpConnection["peer"][] = [];
    const echoes: Promise<void>[] = [];
    const host = new NodeKernelHost({
      rootfsImage: readFileSync(resolveBinary("programs/wasm32/rootfs.vfs.zst")),
      onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
      onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
    });
    try {
      await host.init();
      await host.writeFileToVfs(program, readFileSync(fixture), 0o755);
      await host.serveHostTcp("192.0.2.1", 7022, (connection) => {
        peers.push(connection.peer);
        echoes.push(echoUppercase(connection));
      });

      const command = 'exec /usr/bin/sudo -S -p "" -- "$@"';
      const sudo = await host.spawnFromVfs("/bin/bash", [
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
