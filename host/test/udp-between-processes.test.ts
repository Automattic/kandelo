import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

// The Rust tests in crates/runtime-core/src/syscalls.rs check which socket a
// datagram goes to. This one checks that two real processes wake up for them.
const fixture = new URL("./fixtures/udp-between-processes.c", import.meta.url);
let program: ReturnType<typeof compileSdkFixture>;

beforeAll(() => {
  program = compileSdkFixture(fixture, [], { forkInstrument: true });
}, 600_000);

afterAll(() => program?.cleanup());

describe("UDP between two processes on the loopback interface", () => {
  it.each([
    ["4", "send"],
    ["4", "write"],
    ["6", "send"],
    ["6", "write"],
  ])("exchanges IPv%s datagrams sent with %s()", async (family, call) => {
    const result = await runCentralizedProgram({
      programPath: program.programPath,
      argv: ["udp-between-processes", family, call],
      useDefaultRootfs: false,
      timeout: 60_000,
    });
    expect(result.stderr).toBe("");
    expect(result.stdout).toBe("server: hello\nclient: world\n");
    expect(result.exitCode).toBe(0);
  }, 90_000);
});
