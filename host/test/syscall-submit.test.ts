import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";
import { directEntryKernel } from "./support/direct-entry-kernel";

// `kandelo.syscall-submit.v1` (docs/program-extensions.md) through the normal
// SDK and Node host. Every SDK program's syscalls already travel through it;
// this checks what ordinary syscalls cannot reach: version 1 refuses flags it
// does not define, on both the channel and the in-thread kernel exports.
const flagsProbe = new URL("./fixtures/syscall-submit-flags.c", import.meta.url);

let flags: ReturnType<typeof compileSdkFixture>;
let directKernel: Uint8Array;

beforeAll(() => {
  flags = compileSdkFixture(flagsProbe);
  directKernel = directEntryKernel();
}, 600_000);

afterAll(() => {
  flags?.cleanup();
});

describe("kandelo.syscall-submit.v1", () => {
  for (const kind of ["ordinary", "direct-entry"] as const) {
    it(`refuses undefined flags without touching the channel on a ${kind} kernel`, async () => {
      const result = await runCentralizedProgram({
        programPath: flags.programPath,
        ...(kind === "direct-entry" ? { kernelWasmBytes: directKernel } : {}),
        timeout: 30_000,
      });
      expect(result.stdout, JSON.stringify({ exitCode: result.exitCode, stderr: result.stderr })).toBe("ok\n");
      expect(result.exitCode).toBe(0);
    });
  }
});
