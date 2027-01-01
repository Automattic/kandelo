import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

// What one end of a TCP connection within the computer sees after the other
// closed, with its calls run in its own Worker and in the kernel Worker.
let fixture: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  fixture = compileSdkFixture(new URL("./fixtures/tcp-peer-closed.c", import.meta.url), ["-pthread"], { forkInstrument: true });
}, 600_000);
afterAll(() => { fixture?.cleanup(); });

describe("a TCP peer that closed", () => {
  for (const [group, name] of [
    ["sends", "accepts one send and fails later ones"],
    ["received", "leaves its last bytes to be read before the error"],
    ["unread", "resets at once if it left bytes unread"],
    ["ready", "shows in poll, select, epoll and SO_ERROR"],
    ["waiting", "wakes a thread that is already waiting"],
    ["half-closes", "is not a peer that shut down one direction"],
    ["processes", "may have exited, been killed or left a forked copy"],
    ["unix", "differs from a Unix socket's"],
  ] as const) {
    for (const directSyscalls of [true, false]) {
      it(`${name}, with direct syscalls ${directSyscalls ? "on" : "off"}`, async () => {
        const result = await runCentralizedProgram({
          programPath: fixture.programPath, argv: ["tcp-peer-closed", group], directSyscalls, timeout: 30_000,
        });
        expect(result.stderr, JSON.stringify({ exitCode: result.exitCode })).toBe("");
        expect(result.stdout).toBe("ok\n");
        expect(result.exitCode).toBe(0);
      }, 60_000);
    }
  }
});
