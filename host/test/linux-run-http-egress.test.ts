import { expect, it, vi } from "vitest";
import type { FileAgent } from "../src/linux/file-agent";
import { LinuxHttpEgress } from "../src/linux/http-egress";
import { kernelNetGatewayModule } from "./support/syscall-submit-module";
import type { HostTcpConnection } from "../src/networking/host-tcp-service";

function connection(peer: HostTcpConnection["peer"]) {
  const reset = Promise.withResolvers<void>();
  const finished = Promise.withResolvers<void>();
  const decode = new TextDecoder();
  let received = "";
  const socket: HostTcpConnection = {
    peer,
    remote: { address: "192.0.2.2", port: 50000 },
    readable: new ReadableStream({
      start(controller) {
        controller.enqueue(Uint8Array.of(0, 0, 0, 1));
        controller.enqueue(new TextEncoder().encode("GET /probe HTTP/1.1\r\nHost: linux-run.test\r\nConnection: close\r\n\r\n"));
        controller.close();
      },
    }),
    writable: new WritableStream({
      write(bytes) { received += decode.decode(bytes); },
      close() { finished.resolve(); },
    }),
    abort: () => reset.resolve(),
  };
  return { socket, reset: reset.promise, finished: finished.promise, received: () => received };
}

it("matches the one-use HTTP grant to the Kandelo agent's kernel identity", async () => {
  const egress = new LinuxHttpEgress(await kernelNetGatewayModule());
  const agentPeer = { pid: 123, uid: 1000, gid: 1000 };
  const held = Promise.withResolvers<Uint8Array>();
  const agent = { request: () => held.promise } as unknown as FileAgent;
  const net = egress.forAgent(agent, agentPeer);
  const onConnect = vi.fn();
  const fetch = vi.fn(async () => new Response("Linux test response"));
  vi.stubGlobal("fetch", fetch);

  try {
    const [host] = await net.lookup("linux-run.test");
    const events = { onConnect, onData: vi.fn(), onEnd: vi.fn(), onClose: vi.fn(), onDrain: vi.fn() };
    expect(() => net.connect({ host, port: 22 }, events)).toThrow("ECONNREFUSED");
    net.connect({ host, port: 80 }, events);

    const otherProcess = connection({ ...agentPeer, pid: agentPeer.pid + 1 });
    egress.accept(otherProcess.socket);
    await otherProcess.reset;
    expect(fetch).not.toHaveBeenCalled();

    const agentSocket = connection(agentPeer);
    egress.accept(agentSocket.socket);
    await agentSocket.finished;
    expect(agentSocket.received()).toContain("Linux test response");
    expect(fetch).toHaveBeenCalledTimes(1);

    const replay = connection(agentPeer);
    egress.accept(replay.socket);
    await replay.reset;
    expect(fetch).toHaveBeenCalledTimes(1);
  } finally {
    net.close?.();
    held.reject(new Error("The test has stopped the agent"));
    egress.close();
    vi.unstubAllGlobals();
  }
});
