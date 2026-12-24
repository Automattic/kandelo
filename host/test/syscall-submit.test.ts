import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

// `kandelo.syscall-submit.v2` (docs/program-extensions.md) through the normal
// SDK and Node host. Every SDK program's syscalls already travel through it;
// this checks what ordinary syscalls cannot reach: version 2 refuses flags it
// does not define, on both the channel and the in-thread kernel exports, and
// for memory64 programs, which have no in-thread kernel.
const flagsProbe = new URL("./fixtures/syscall-submit-flags.c", import.meta.url);

let flags: ReturnType<typeof compileSdkFixture>;
let rawRecord: ReturnType<typeof compileSdkFixture>;
let flags64: ReturnType<typeof compileSdkFixture>;

beforeAll(() => {
  flags = compileSdkFixture(flagsProbe);
  rawRecord = compileSdkFixture(new URL("./fixtures/syscall-submit-raw-record.c", import.meta.url), [], { forkInstrument: true });
  flags64 = compileSdkFixture(flagsProbe, [], { arch: "wasm64" });
}, 600_000);

afterAll(() => {
  flags?.cleanup();
  rawRecord?.cleanup();
  flags64?.cleanup();
});

describe("kandelo.syscall-submit.v2", () => {
  for (const directSyscalls of [false, true]) {
    it(`refuses undefined flags without touching the channel with direct syscalls ${directSyscalls ? "on" : "off"}`, async () => {
      const result = await runCentralizedProgram({
        programPath: flags.programPath,
        directSyscalls,
        timeout: 30_000,
      });
      expect(result.stdout, JSON.stringify({ exitCode: result.exitCode, stderr: result.stderr })).toBe("ok\n");
      expect(result.exitCode).toBe(0);
    });
  }

  for (const directSyscalls of [false, true]) {
    it(`refuses one program's malformed record with direct syscalls ${directSyscalls ? "on" : "off"}`, async () => {
      const result = await runCentralizedProgram({ programPath: rawRecord.programPath, directSyscalls, timeout: 30_000 });
      expect(result.stdout, JSON.stringify({ exitCode: result.exitCode, stderr: result.stderr })).toBe("ok\n");
      expect(result.exitCode).toBe(0);
    });
  }

  it("refuses undefined flags without touching the channel for a memory64 program", async () => {
    const result = await runCentralizedProgram({
      programPath: flags64.programPath,
      timeout: 30_000,
    });
    expect(result.stdout, JSON.stringify({ exitCode: result.exitCode, stderr: result.stderr })).toBe("ok\n");
    expect(result.exitCode).toBe(0);
  });
});
