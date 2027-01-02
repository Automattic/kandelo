import { execFileSync } from "node:child_process";
import * as net from "node:net";
import { networkInterfaces } from "node:os";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { NodePlatformIO } from "../src/vfs/host-directories";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

// Which addresses of the host system reach a guest's server when the
// computer's owner publishes its listeners.
let fixture: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  fixture = compileSdkFixture(new URL("./fixtures/published-listener.c", import.meta.url));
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

/** Send one byte and reset the connection. This process hears of it only when
 * that has happened, because it waits for the program that does it. */
function sendAndVanish(port: number, byte: string): void {
  execFileSync(process.execPath, ["-e", `
    const socket = require("node:net").connect(${port}, "127.0.0.1", () => {
      socket.write("${byte}", () => socket.resetAndDestroy());
    });`]);
}

/** Start the server, and wait until it answers. */
async function start(address: string, port: number): Promise<{ run: ReturnType<typeof runCentralizedProgram> }> {
  const run = runCentralizedProgram({
    programPath: fixture.programPath, argv: ["published-listener", address, String(port)],
    io: new NodePlatformIO(), timeout: 20_000, publishTcpListeners: true,
  });
  for (const deadline = Date.now() + 15_000; Date.now() < deadline;) {
    if (await send("127.0.0.1", port, "x") === "x") break;
    await new Promise((resolve) => setTimeout(resolve, 20));
  }
  return { run };
}

describe("a guest's server with publishTcpListeners", () => {
  it.skipIf(!networkAddress).each([
    ["127.0.0.1", 24_141, false],
    ["0.0.0.0", 24_142, true],
    ["::", 24_143, true],
  ])("bound to %s, seen from the computer's network", async (address, port, reachable) => {
    const { run } = await start(address, port);
    // A firewall may close the connection after it was accepted.
    expect(await send(networkAddress!, port, "x") !== "ECONNREFUSED").toBe(reachable);
    expect(await send("127.0.0.1", port, "q")).toBe("q");
    expect((await run).exitCode).toBe(0);
  }, 30_000);

  it.each([["0.0.0.0", 24_145], ["::", 24_146]])("bound to %s, has no IPv6 clients", async (address, port) => {
    const { run } = await start(address, port);
    // The server would end on this byte.
    expect(await send("::1", port, "q")).toMatch(/^(ECONNREFUSED|EADDRNOTAVAIL|ENETUNREACH)$/);
    expect(await send("127.0.0.1", port, "q")).toBe("q");
    expect((await run).exitCode).toBe(0);
  }, 30_000);

  it("does not hear a client that is gone before it was accepted", async () => {
    const { run } = await start("0.0.0.0", 24_144);
    // The server would end on this byte, from a client without an address.
    sendAndVanish(24_144, "q");
    expect(await send("127.0.0.1", 24_144, "x")).toBe("x");
    expect(await send("127.0.0.1", 24_144, "q")).toBe("q");
    expect((await run).exitCode).toBe(0);
  }, 30_000);
});
