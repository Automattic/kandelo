import * as net from "node:net";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { LocalVirtualNetwork } from "../src/networking/virtual-network";
import type { TcpConnectionPeer } from "../src/types";
import { NodePlatformIO } from "../src/vfs/host-directories";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

// What a peer outside the machine sees when a program closes a connection
// with SO_LINGER enabled and no time to linger.
let fixture: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  fixture = compileSdkFixture(new URL("./fixtures/tcp-reset-on-close.c", import.meta.url));
}, 600_000);
afterAll(() => { fixture?.cleanup(); });

function run(argv: string[], io = new NodePlatformIO()) {
  return runCentralizedProgram({
    programPath: fixture.programPath, argv: ["tcp-reset-on-close", ...argv], io, timeout: 20_000,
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

  it.each([[0, "closed\n"], [5, "connect: Not supported\n"]])(
    "on a connection to another machine, with %d seconds", async (seconds, stdout) => {
      const network = new LocalVirtualNetwork({ network: [10, 88, 0, 0], prefixLength: 24 });
      const server = network.attachMachine({ id: "server", address: [10, 88, 0, 2] });
      let accepted: TcpConnectionPeer | undefined;
      server.listenTcp!("server", new Uint8Array([10, 88, 0, 2]), 8080, {
        accept(peer) { accepted = peer; peer.send(new Uint8Array([1]), 0); return 0; },
      });
      const io = new NodePlatformIO() as NodePlatformIO & { network?: unknown };
      io.network = network.attachMachine({ id: "client", address: [10, 88, 0, 3] });
      const result = await run(["connect", "10.88.0.2", "8080", String(seconds)], io);
      expect(result.stdout).toBe(stdout);
      if (seconds === 0) {
        expect(() => accepted!.recv(1, 0)).toThrowError(expect.objectContaining({ errno: 104 }));
      } else {
        expect(accepted).toBeUndefined();
      }
    }, 30_000);
});
