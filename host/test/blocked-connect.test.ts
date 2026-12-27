import { afterAll, beforeAll, expect, it } from "vitest";
import type { NetworkIO } from "../src/types";
import { NodePlatformIO } from "../src/vfs/host-directories";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

const PENDING = -11;
const ECONNREFUSED = 111;

/** An outside whose port 1 answers after a while, 2 refuses, and others say nothing. */
function outside(): NetworkIO {
  const started = new Map<number, { port: number; at: number }>();
  return {
    connect(handle, _address, port) { started.set(handle, { port, at: performance.now() }); },
    connectStatus(handle) {
      const connection = started.get(handle)!;
      if (connection.port > 2 || performance.now() - connection.at < 40) return PENDING;
      return connection.port === 1 ? 0 : ECONNREFUSED;
    },
    send: (_handle, data) => data.byteLength,
    recv: () => new Uint8Array(0),
    close(handle) { started.delete(handle); },
    getaddrinfo: () => new Uint8Array(4),
  };
}

let program: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  program = compileSdkFixture(new URL("./fixtures/blocked-connect.c", import.meta.url));
}, 120_000);
afterAll(() => program?.cleanup());

it("a connection to the outside is waited for in the kernel", async () => {
  const io = Object.assign(new NodePlatformIO(), { network: outside() });
  const { exitCode, stdout, stderr } = await runCentralizedProgram({
    programPath: program.programPath,
    argv: ["blocked-connect"],
    io,
    timeout: 20_000,
  });
  expect(stdout, stderr).toBe("PASS\n");
  expect(exitCode).toBe(0);
}, 40_000);
