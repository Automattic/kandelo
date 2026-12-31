import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { groupedFixture, runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";
import { DISPLAY_GROUP, TEST_MEMORY_GROUPS } from "./support/memory-group";
import { evdevRangeRecord } from "../src/input/host-input";
import { DEVICE_GROUPS } from "./support/device-groups";

describe("KMS display owner notifications through Node's stats handle", () => {
  let fixture: ReturnType<typeof compileSdkFixture>;
  beforeAll(() => {
    fixture = compileSdkFixture(new URL("./fixtures/kms-display-owner.c", import.meta.url), [], {
      forkInstrument: true,
    });
  }, 120_000);
  afterAll(() => fixture?.cleanup());

  it.each(["drop", "exit", "terminate"])("publishes release on %s, preserving ownership across child exit", async mode => {
    let stdout = "", stderr = "", pid = 0;
    // Every machine is a kgpu display machine, whose kernel worker
    // publishes the master pid to the stats at once (slot 8).
    const host = new NodeComputer({
      onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
      onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
    });
    try {
      await host.start({ from: "host" });
      const stats = new Int32Array(new SharedArrayBuffer(64));
      internals(host).kmsAttachStats(1, stats.buffer as SharedArrayBuffer);
      const exit = host.spawn(Uint8Array.from(readFileSync(fixture.programPath)).buffer,
        ["kms-display-owner", mode], {
          uid: 1000, gid: 1000, groups: DEVICE_GROUPS,
          stdin: "open",
        }).then(({ pid: started, exit }) => { pid = started; return exit; });
      await expect.poll(() => stdout, { timeout: 15_000 }).toContain("owner retained after child exit");
      expect(pid).toBeGreaterThan(0);
      await expect.poll(() => Atomics.load(stats, 8)).toBe(pid);
      if (mode === "terminate") {
        await internals(host).terminateProcess(pid, 0);
      } else {
        host.appendStdinData(pid, new TextEncoder().encode("g"));
        if (mode === "drop") {
          await expect.poll(() => stdout).toContain("master released while process lives");
          await expect.poll(() => Atomics.load(stats, 8)).toBe(0);
          host.appendStdinData(pid, new TextEncoder().encode("g"));
        }
      }
      expect(await exit, stderr + stdout).toBe(0);
      await expect.poll(() => Atomics.load(stats, 8)).toBe(0);
    } finally { await host.destroy(); }
  }, 45_000);
});

describe("KMS modes through the Node guest ioctl channel", () => {
  let fixture: ReturnType<typeof compileSdkFixture>;
  let groupedProgram: Uint8Array;

  beforeAll(() => {
    fixture = compileSdkFixture(new URL("./fixtures/kms-modes.c", import.meta.url));
    // A cold SDK can build the memory-group translator during fixture setup.
    groupedProgram = groupedFixture(readFileSync(fixture.programPath));
  }, 300_000);
  afterAll(() => fixture?.cleanup());

  it("enumerates selectable KMS modes through the Node guest ioctl channel", async () => {
    const result = await runCentralizedProgram({
      programPath: fixture.programPath, argv: ["kms-modes"],
      uid: 1000, gid: 1000, groups: DEVICE_GROUPS, useDefaultRootfs: false, grouped: true,
    });
    expect(result.exitCode, result.stderr + result.stdout).toBe(0);
    expect(result.stdout).toMatch(/kms-modes: \d+ modes, one preferred, .*: ok/);
    expect(result.stdout).toContain("cached absolute range survives two modesets: ok");
  }, 30_000);

  it("preserves explicit producer bounds across host display setup and guest modesets", async () => {
    let stdout = "", stderr = "";
    // The fixture allocates a dumb buffer, which on a kgpu display machine
    // belongs to a memory-group process: it runs grouped.
    const host = new NodeComputer({
      onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
      onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
    }, {
      memoryGroups: TEST_MEMORY_GROUPS,
    });
    try {
      await host.start({ from: "host" });
      internals(host).reportInput(evdevRangeRecord(1024, 512));
      internals(host).kmsSetDisplaySize(1, 960, 540);
      const exitCode = await (await internals(host).spawn(
        Uint8Array.from(groupedProgram).buffer,
        ["kms-modes", "1023", "511"], { uid: 1000, gid: 1000, groups: DEVICE_GROUPS, memoryGroup: DISPLAY_GROUP },
      )).exit;
      expect(exitCode, stderr + stdout).toBe(0);
      expect(stdout).toContain("cached absolute range survives two modesets: ok");
    } finally { await host.destroy(); }
  }, 30_000);
});
