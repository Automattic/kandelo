import { readFileSync } from "node:fs";
import * as net from "node:net";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { NodePlatformIO } from "../src/vfs/host-directories";
import { runCentralizedProgram } from "../../test/centralized-test-helper";
import { SessionRoom } from "../../test/support/session-room";
import { compileSdkFixture } from "../../test/support/compile-sdk-fixture";

// What a peer outside the machine sees when a program closes a connection
// with SO_LINGER enabled and no time to linger.
let fixture: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  fixture = compileSdkFixture(new URL("../../test/fixtures/tcp-reset-on-close.c", import.meta.url));
}, 600_000);
afterAll(() => { fixture?.cleanup(); });

function run(argv: string[], io = new NodePlatformIO()) {
  return runCentralizedProgram({
    programPath: fixture.programPath, argv: ["tcp-reset-on-close", ...argv], io, timeout: 20_000,
    publishTcpListeners: argv[0] === "listen",
  });
}

/** Connect to a guest's port, send one byte, and answer how the connection ended. */
async function endingOf(port: number): Promise<string> {
  for (const deadline = Date.now() + 15_000; Date.now() < deadline;) {
    const ending = await new Promise<string>((resolve) => {
      const socket = net.connect(port, "127.0.0.1", () => socket.write("x"));
      socket.resume();
      socket.on("end", () => resolve("end"));
      socket.on("error", (error: NodeJS.ErrnoException) => resolve(error.code ?? "error"));
    });
    if (ending !== "ECONNREFUSED") return ending;
    await new Promise((resolve) => setTimeout(resolve, 20));
  }
  throw new Error("the guest never listened");
}

describe("closing a TCP connection with no time to linger", () => {
  it("resets a connection accepted from the host", async () => {
    const port = 24_131;
    const [result, ending] = await Promise.all([run(["listen", String(port), "0"]), endingOf(port)]);
    expect(result.stdout).toBe("closed\n");
    expect(ending).toBe("ECONNRESET");
  }, 30_000);

  it("on a connection to another machine, resets it or refuses to wait", async () => {
    const room = await SessionRoom.open(2);
    const program = Uint8Array.from(readFileSync(fixture.programPath)).buffer;
    try {
      const server = room.run(0, program, ["tcp-reset-on-close", "peer", "8080"]);
      await room.whenBound(0, "tcpListeners", 8080);
      const connect = (seconds: string) =>
        room.run(1, program, ["tcp-reset-on-close", "connect", room.address(0), "8080", seconds]);
      expect((await connect("5")).stdout).toBe("connect: Not supported\n");
      expect((await connect("0")).stdout).toBe("closed\n");
      expect((await server).stdout).toBe("read: Connection reset by peer\n");
    } finally { await room.close(); }
  }, 60_000);
});
