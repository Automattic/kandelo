import { afterAll, beforeAll, expect, it } from "vitest";
import type { NetworkIO } from "../../src/types";
import { NodePlatformIO } from "../src/vfs/host-directories";
import { runCentralizedProgram } from "../../test/centralized-test-helper";
import { compileSdkFixture } from "../../test/support/compile-sdk-fixture";

const EAGAIN = 11;
const PENDING = -EAGAIN;
const ECONNREFUSED = 111;

/**
 * An outside whose port 1 answers after a while and 2 refuses. 4 answers, says
 * something after a while, and later ends. Others say nothing.
 */
function outside(): NetworkIO {
  const answers = new Map<number, number>();
  const said = new Map<number, Uint8Array>();
  const network: NetworkIO = {
    connect(handle, _address, port) {
      answers.set(handle, PENDING);
      if (![1, 2, 4].includes(port)) return;
      const later = (ms: number, change: () => void) =>
        setTimeout(() => { change(); network.changed?.(handle); }, ms);
      later(40, () => answers.set(handle, port === 2 ? ECONNREFUSED : 0));
      if (port !== 4) return;
      later(80, () => said.set(handle, new TextEncoder().encode("x")));
      later(120, () => said.set(handle, new Uint8Array(0)));
    },
    connectStatus: (handle) => answers.get(handle)!,
    send: (_handle, data) => data.byteLength,
    recv(handle) {
      const data = said.get(handle);
      if (!data) throw Object.assign(new Error("nothing yet"), { errno: EAGAIN });
      if (data.length > 0) said.delete(handle);
      return data;
    },
    close(handle) { answers.delete(handle); },
    getaddrinfo: () => new Uint8Array(4),
  };
  return network;
}

let program: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  program = compileSdkFixture(new URL("../../test/fixtures/blocked-connect.c", import.meta.url));
}, 120_000);
afterAll(() => program?.cleanup());

it.each([["the kernel Worker", false], ["the program's Worker", true]])("a connection to the outside is waited for, through %s", async (_name, directSyscalls) => {
  const io = Object.assign(new NodePlatformIO(), { network: outside() });
  const { exitCode, stdout, stderr } = await runCentralizedProgram({
    programPath: program.programPath,
    argv: ["blocked-connect"],
    io,
    directSyscalls,
    timeout: 20_000,
  });
  expect(stdout, stderr).toBe("PASS\n");
  expect(exitCode).toBe(0);
}, 40_000);
