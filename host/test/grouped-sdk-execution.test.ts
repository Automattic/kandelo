// The programs of support/grouped-programs.ts on a Node machine. The browser
// runs them in apps/browser-demos/test/grouped-sdk-execution.spec.ts.
import type { MemoryGroupUsage } from "../src/shared/memory-group-usage";
import { afterAll, describe, expect, it, vi } from "vitest";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture, GROUPED_SDK_FIXTURE_TIMEOUT_MS } from "./support/compile-sdk-fixture";
import { groupedProgram, groupedProgramFiles, pathOf } from "./support/grouped-program-files";
import { endsByItself, GroupedConsole, GROUPED_PROGRAMS, groupOf, groupsAfter, HOLDER, type GroupedProgram } from "./support/grouped-programs";
import { TEST_MEMORY_GROUPS } from "./support/memory-group";

const files = groupedProgramFiles();
afterAll(() => files.cleanup());

const only = process.env.KANDELO_GROUPED_SDK_PROBE;
const programs = only === undefined ? GROUPED_PROGRAMS : [groupedProgram(only)];

async function onMachine<T>(
  program: GroupedProgram, others: readonly GroupedProgram[],
  use: (host: NodeComputer, console: GroupedConsole, diagnostics: string[]) => Promise<T>,
): Promise<T> {
  const diagnostics: string[] = [], output = new GroupedConsole();
  const host = new NodeComputer({
    maxProgramMemoryBytes: (program.maximumPages ?? 2048) * 64 * 1024,
    onStdout: (_pid, bytes) => output.onStdout(bytes),
    onStderr: (_pid, bytes) => output.onStderr(bytes),
    onHostDiagnostic: ({ message }) => { diagnostics.push(message); },
  }, {
    kernelMaxPages: 1024,
    memoryGroups: TEST_MEMORY_GROUPS,
    ...(program.directSyscalls === false && { directSyscalls: false }),
  });
  // The kernel Worker gets a copy of the environment.
  if (program.fault) vi.stubEnv(program.fault, "once");
  try {
    await host.start({ from: await files.image(program, others) });
    return await use(host, output, diagnostics);
  } finally {
    vi.unstubAllEnvs();
    await host.destroy();
  }
}

describe("programs of a memory group on Node", () => {
  it.each(programs.map((program) => [program.name, program] as const))("runs %s and gets its group back", async (_name, program) => {
    await onMachine(program, [], async (host, output, diagnostics) => {
      const run = await output.run(internals(host), program, pathOf(program));
      expect(run, JSON.stringify(diagnostics)).toMatchObject({ status: program.status ?? 0, stderr: "" });
      for (const line of program.prints) expect(run.stdout).toContain(line);
      // A group ends when its last program has given back every page.
      expect(await groupsAfter(internals(host), (groups) => groups.length === 0)).toEqual([]);
    });
  }, GROUPED_SDK_FIXTURE_TIMEOUT_MS + 90_000);

  it.runIf(only === undefined).each(["pthread", "exit-busy-thread", "native-wait-exit", "anonymous-shared", "exec-with-threads"])(
    "runs %s again and again in the same pages", async (name) => {
      const program = groupedProgram(name);
      await onMachine(program, [HOLDER], async (host, output, diagnostics) => {
        const memoryGroup = groupOf(program);
        const held = await output.hold(internals(host), memoryGroup);
        const alone = (groups: readonly MemoryGroupUsage[]) =>
          groups.length === 1 && groups[0]!.admission.images === 1 && groups[0]!.backing?.replicas === 1;
        const [before] = await groupsAfter(internals(host), alone);
        const extents: number[] = [];
        for (let cycle = 0; cycle < 20; cycle++) {
          const run = await output.run(internals(host), program, pathOf(program), memoryGroup);
          expect(run, JSON.stringify(diagnostics)).toMatchObject({ status: program.status ?? 0, stderr: "" });
          const [after] = await groupsAfter(internals(host), (groups) =>
            alone(groups) && groups[0]!.backing!.allocatedBytes === before!.backing!.allocatedBytes);
          expect(after!.admission).toEqual(before!.admission);
          expect(after!.backing).toMatchObject({
            allocatedBytes: before!.backing!.allocatedBytes, quarantinedReplicas: 0, pendingWaitDrains: 0 });
          extents.push(after!.backing!.physicalExtentBytes);
        }
        // The group may grow once more when an old image is still there while a
        // new one starts, or threads overlap, but not with each cycle.
        const { physicalExtentBytes: empty } = before!.backing!, once = extents[0]! - empty;
        expect(Math.max(...extents) - empty, extents.join()).toBeLessThanOrEqual(2 * once);
        host.appendStdinData(held.pid, new TextEncoder().encode("x"));
        expect(await held.exit).toBe(0);
      });
    }, GROUPED_SDK_FIXTURE_TIMEOUT_MS + 240_000);

  it.runIf(only === undefined)("ends a thread that computes as soon as its program exits", async () => {
    const program = groupedProgram("exit-busy-thread");
    await onMachine(program, [], async (host, output, diagnostics) => {
      expect(await output.run(internals(host), program, pathOf(program))).toMatchObject({ status: 0, stderr: "" });
      expect(await endsByItself(internals(host))).toBe(true);
      expect(diagnostics).toEqual([]);
    });
  }, GROUPED_SDK_FIXTURE_TIMEOUT_MS + 90_000);
});

// What a program may do does not depend on where its memory is.
it.runIf(only === undefined).each(["fork", "pthread", "pthread-churn", "detached-threads", "mapping", "legacy-mapping", "resident", "private-file",
  "fork-during-calls", "shared-copy-out", "copy-on-write-results"])(
  "runs %s in a memory of its own", async (name) => {
    const { ordinary } = files.build(groupedProgram(name));
    const run = await runCentralizedProgram({ programPath: ordinary.programPath, argv: [`grouped-sdk-${name}`, "ordinary"],
      timeout: 60_000, maxProgramMemoryBytes: 128 * 1024 * 1024, rootfsImage: await files.image(groupedProgram(name)) });
    expect(run).toMatchObject({ exitCode: 0, stderr: "" });
    expect(run.stdout).toContain(`grouped-sdk-${name} PASS`);
  }, GROUPED_SDK_FIXTURE_TIMEOUT_MS + 90_000);

// The assembly that ends a detached thread differs between the two.
it.runIf(only === undefined)("runs detached-threads as a 64-bit program", async () => {
  const program = groupedProgram("detached-threads");
  const fixture = compileSdkFixture(new URL("./fixtures/grouped-sdk-detached-threads.c", import.meta.url), [], { arch: "wasm64" });
  try {
    const run = await runCentralizedProgram({ programPath: fixture.programPath, argv: [program.name],
      timeout: 60_000, maxProgramMemoryBytes: 128 * 1024 * 1024, rootfsImage: await files.image(program) });
    expect(run).toMatchObject({ exitCode: 0, stderr: "" });
    expect(run.stdout).toContain(program.prints[0]);
  } finally {
    fixture.cleanup();
  }
}, GROUPED_SDK_FIXTURE_TIMEOUT_MS);
