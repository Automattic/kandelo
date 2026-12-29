import * as net from "node:net";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { TcpNetworkBackend } from "../src/networking/tcp-backend";
import type { NetworkIO } from "../../src/types";
import { NodePlatformIO } from "../src/vfs/host-directories";
import { runCentralizedProgram } from "../../test/centralized-test-helper";
import { compileSdkFixture } from "../../test/support/compile-sdk-fixture";

let fixture: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  fixture = compileSdkFixture(new URL("../../test/fixtures/tcp-reset-while-waiting.c", import.meta.url), [], { forkInstrument: true });
}, 600_000);
afterAll(() => { fixture?.cleanup(); });

/** Every address leads to this computer. */
class Loopback extends TcpNetworkBackend {
  override connect(handle: number, _address: Uint8Array, port: number): void {
    super.connect(handle, new Uint8Array([127, 0, 0, 1]), port);
  }
}

const run = (argv: string[], network?: NetworkIO) => runCentralizedProgram({
  programPath: fixture.programPath,
  argv: ["tcp-reset-while-waiting", ...argv],
  io: Object.assign(new NodePlatformIO(), network ? { network } : {}),
  timeout: 20_000,
  publishTcpListeners: true,
});

describe("a TCP connection to the outside on which a call waits", () => {
  it.each([["held", "recv: Resource temporarily unavailable\n"], ["killed", "killed: 9\n"]])(
    "is reset when the last who has it open lets go (%s)", async (how, stdout) => {
      let reset = 0;
      const server = net.createServer((socket) => {
        socket.on("error", (error: NodeJS.ErrnoException) => {
          if (error.code === "ECONNRESET") reset ||= performance.now();
        });
      });
      await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
      const { port } = server.address() as net.AddressInfo;
      try {
        const result = await run([how, "192.0.2.1", String(port)], new Loopback());
        expect(result.stdout, result.stderr).toBe(stdout);
        expect(reset, "the peer saw a reset").toBeGreaterThan(0);
        expect(performance.now() - reset, "before the program ended").toBeGreaterThan(500);
      } finally {
        await new Promise((resolve) => server.close(resolve));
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
