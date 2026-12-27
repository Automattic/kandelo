import * as net from "node:net";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { LocalVirtualNetwork } from "../src/networking/virtual-network";
import type { NetworkIO, TcpConnectionPeer } from "../src/types";
import { NodePlatformIO } from "../src/vfs/host-directories";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

let fixture: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  fixture = compileSdkFixture(new URL("./fixtures/tcp-reset-while-waiting.c", import.meta.url), [], { forkInstrument: true });
}, 600_000);
afterAll(() => { fixture?.cleanup(); });

const run = (argv: string[], network?: NetworkIO) => runCentralizedProgram({
  programPath: fixture.programPath,
  argv: ["tcp-reset-while-waiting", ...argv],
  io: Object.assign(new NodePlatformIO(), network ? { network } : {}),
  timeout: 20_000,
});

describe("a TCP connection to the outside on which a call waits", () => {
  it.each([["held", "recv: Resource temporarily unavailable\n"], ["killed", "killed: 9\n"]])(
    "is reset when the last who has it open lets go (%s)", async (how, stdout) => {
      const machines = new LocalVirtualNetwork({ network: [10, 88, 0, 0], prefixLength: 24 });
      let accepted: TcpConnectionPeer | undefined;
      machines.attachMachine({ id: "server", address: [10, 88, 0, 2] }).listenTcp!(
        "server", new Uint8Array([10, 88, 0, 2]), 8080,
        { accept(peer) { accepted = peer; return 0; } },
      );
      let reset = 0;
      const watch = setInterval(() => {
        try { accepted?.recv(1, 0); } catch (error) {
          if ((error as { errno?: number }).errno === 104) reset ||= performance.now();
        }
      }, 10);
      try {
        const result = await run([how, "10.88.0.2", "8080"], machines.attachMachine({ id: "client", address: [10, 88, 0, 3] }));
        expect(result.stdout, result.stderr).toBe(stdout);
        expect(reset, "the peer saw a reset").toBeGreaterThan(0);
        expect(performance.now() - reset, "before the program ended").toBeGreaterThan(500);
      } finally {
        clearInterval(watch);
      }
    }, 30_000);

  it("ends a write that waits when the client resets it", async () => {
    const port = 24_132;
    const program = run(["writing", String(port)]);
    for (const deadline = Date.now() + 15_000; ;) {
      const socket = net.connect(port, "127.0.0.1");
      const connected = await new Promise<boolean>((resolve) => {
        socket.once("connect", () => resolve(true));
        socket.once("error", () => resolve(false));
      });
      if (connected) {
        // It reads nothing, so that the program's writes fill every buffer.
        socket.pause();
        await new Promise((resolve) => setTimeout(resolve, 500));
        socket.on("error", () => {});
        socket.resetAndDestroy();
        break;
      }
      if (Date.now() > deadline) throw new Error("the guest never listened");
      await new Promise((resolve) => setTimeout(resolve, 20));
    }
    const result = await program;
    expect(result.stdout, result.stderr).toMatch(/^write: (Connection reset by peer|Broken pipe)\n$/);
    expect(result.exitCode).toBe(0);
  }, 30_000);
});
