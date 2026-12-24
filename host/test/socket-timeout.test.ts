import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

// How the kernel Worker ends a call whose socket timeout passed.
let fixture: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  fixture = compileSdkFixture(new URL("./fixtures/socket-timeout.c", import.meta.url), ["-pthread"]);
}, 600_000);
afterAll(() => { fixture?.cleanup(); });

describe("socket timeouts", () => {
  for (const [what, name] of [["accept", "end accept"], ["replay", "never repeat a later call after a timed-out send"]] as const) {
    for (const directSyscalls of [true, false]) {
      it(`${name}, with direct syscalls ${directSyscalls ? "on" : "off"}`, async () => {
        const result = await runCentralizedProgram({
          programPath: fixture.programPath, argv: ["socket-timeout", what], directSyscalls, timeout: 30_000,
        });
        expect(result.stderr, JSON.stringify({ exitCode: result.exitCode })).toBe("");
        expect(result.stdout).toBe("ok\n");
        expect(result.exitCode).toBe(0);
      }, 60_000);
    }
  }
});
