import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

// A caught handler's return through kandelo.syscall-submit.v2
// (docs/program-extensions.md), for memory32 and memory64 programs: the
// kernel restores the pre-delivery mask and resumes an SA_RESTART read.
// See fixtures/signal-handler-return.c.
const source = new URL("./fixtures/signal-handler-return.c", import.meta.url);
const WIDTHS = ["wasm32", "wasm64"] as const;

const programs = new Map<(typeof WIDTHS)[number], ReturnType<typeof compileSdkFixture>>();

beforeAll(() => {
  for (const arch of WIDTHS) programs.set(arch, compileSdkFixture(source, [], { arch }));
}, 600_000);

afterAll(() => {
  for (const program of programs.values()) program.cleanup();
});

describe("signal handler return", () => {
  it.each(WIDTHS)("%s restarts SA_RESTART reads and restores the handler's mask", async (arch) => {
    const result = await runCentralizedProgram({
      programPath: programs.get(arch)!.programPath,
      timeout: 30_000,
    });
    const dump = JSON.stringify({ exitCode: result.exitCode, stdout: result.stdout, stderr: result.stderr });
    expect(result.stdout, dump).toBe("restart: ok\neintr: ok\nmask: ok\nreset: ok\n");
    expect(result.exitCode, dump).toBe(0);
  });
});
