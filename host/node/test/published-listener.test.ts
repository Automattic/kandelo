import * as net from "node:net";
import { networkInterfaces } from "node:os";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { NodePlatformIO } from "../src/vfs/host-directories";
import { runCentralizedProgram } from "../../test/centralized-test-helper";
import { compileSdkFixture } from "../../test/support/compile-sdk-fixture";

// Which addresses of this computer reach a guest's server when the machine's
// owner publishes its listeners.
let fixture: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  fixture = compileSdkFixture(new URL("../../test/fixtures/published-listener.c", import.meta.url));
}, 600_000);
afterAll(() => { fixture?.cleanup(); });

const networkAddress = Object.values(networkInterfaces()).flat()
  .find((entry) => entry && entry.family === "IPv4" && !entry.internal)?.address;

/** Send one byte, and answer what came back or how it failed. */
function send(address: string, port: number, byte: string): Promise<string> {
  return new Promise((resolve) => {
    const socket = net.connect(port, address, () => socket.write(byte));
    socket.on("data", (data) => { resolve(data.toString()); socket.destroy(); });
    socket.on("error", (error: NodeJS.ErrnoException) => resolve(error.code ?? "error"));
    socket.on("close", () => resolve("closed"));
  });
}

describe("a guest's server with publishTcpListeners", () => {
  it.skipIf(!networkAddress).each([
    ["127.0.0.1", 24_141, false],
    ["0.0.0.0", 24_142, true],
    ["::", 24_143, true],
  ])("bound to %s, seen from the computer's network", async (address, port, reachable) => {
    const run = runCentralizedProgram({
      programPath: fixture.programPath, argv: ["published-listener", address, String(port)],
      io: new NodePlatformIO(), timeout: 20_000, publishTcpListeners: true,
    });
    for (const deadline = Date.now() + 15_000; Date.now() < deadline;) {
      if (await send("127.0.0.1", port, "x") === "x") break;
      await new Promise((resolve) => setTimeout(resolve, 20));
    }
    // A firewall may close the connection after it was accepted.
    expect(await send(networkAddress!, port, "x") !== "ECONNREFUSED").toBe(reachable);
    expect(await send("127.0.0.1", port, "q")).toBe("q");
    expect((await run).exitCode).toBe(0);
  }, 30_000);
});
