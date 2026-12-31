// The programs of host/test/support/grouped-programs.ts on a browser machine.
// Node runs them in host/test/grouped-sdk-execution.test.ts.
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import type { Page } from "@playwright/test";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { GROUPED_SDK_FIXTURE_TIMEOUT_MS } from "../../../host/test/support/compile-sdk-fixture";
import { groupedProgram, groupedProgramFiles } from "../../../host/test/support/grouped-program-files";
import { GROUPED_PROGRAMS, HOLDER, type GroupedProgram } from "../../../host/test/support/grouped-programs";
import { installBrowserMemoryBoundaryProbe, memoryBoundaryFailures } from "./support/browser-memory-boundary";

const root = resolve(import.meta.dirname, "../../..");
const files = groupedProgramFiles();
let directory: string;

test.beforeAll(() => {
  mkdirSync(join(root, ".scratch"), { recursive: true });
  directory = mkdtempSync(join(root, ".scratch/grouped-programs-"));
  writeFileSync(join(directory, "index.html"), "<!doctype html><title>Memory group programs</title>");
  writeFileSync(join(directory, "kernel.wasm"), readFileSync(resolveBinary("kernel.wasm")));
});
test.afterAll(() => {
  files.cleanup();
  if (directory) rmSync(directory, { recursive: true, force: true });
});

/** Run `program` `times` times on one machine. After each run, what is left of
 * its memory group. Or, if `endsAtOnce`, whether the machine then ended by
 * itself. If `alone`, the program does not run in a group. */
async function run(
  page: Page, program: GroupedProgram, times: number, { holds = false, endsAtOnce = false, alone = false } = {},
) {
  const image = `${program.name}.vfs`;
  writeFileSync(join(directory, image), await files.image(program, holds ? [HOLDER] : [], alone));
  await installBrowserMemoryBoundaryProbe(page);
  await page.goto(`/@fs${directory}/index.html`);
  return page.evaluate(async ({ root, directory, image, name, times, holds, endsAtOnce, inGroup }) => {
    const { BrowserComputer, internals } = await import(`/@fs${root}/host/src/owner/browser/computer.ts`);
    const { endsByItself, GROUPED_PROGRAMS, GroupedConsole, groupOf, groupsAfter } = await import(`/@fs${root}/host/test/support/grouped-programs.ts`);
    const program = GROUPED_PROGRAMS.find((program: GroupedProgram) => program.name === name);
    const load = async (name: string) => (await fetch(`/@fs${directory}/${name}`)).arrayBuffer();
    const output = new GroupedConsole(), diagnostics: unknown[] = [];
    const host = new BrowserComputer({
      maxProgramMemoryBytes: (program.maximumPages ?? 2048) * 64 * 1024,
      onStdout: (_pid: number, data: Uint8Array) => output.onStdout(data),
      onStderr: (_pid: number, data: Uint8Array) => output.onStderr(data),
      onHostDiagnostic: (event: unknown) => diagnostics.push(event),
    }, {
      kernelMaxPages: 1024,
      ...(program.fault ? { env: [`${program.fault}=once`] } : {}),
      ...(program.directSyscalls === false ? { directSyscalls: false } : {}),
    });
    try {
      await internals(host).start({ from: await load(image), kernel: await load("kernel.wasm"), transferImage: true });
      const memoryGroup = inGroup ? groupOf(program) : null;
      const members = holds ? 1 : 0;
      const alone = (groups: { admission: { images: number } }[]) =>
        members === 0 ? groups.length === 0 : groups.length === 1 && groups[0]!.admission.images === members;
      const held = holds && await output.hold(internals(host), memoryGroup);
      const before = await groupsAfter(internals(host), alone);
      const runs: unknown[] = [];
      for (let at = 0; at < times; at++) {
        const run = await output.run(internals(host), program, `/bin/${program.name}`, memoryGroup);
        if (endsAtOnce) return { before, runs: [run], diagnostics, byItself: await endsByItself(internals(host)) };
        const left = await groupsAfter(internals(host), (groups: typeof before) => alone(groups)
          && groups[0]?.backing?.allocatedBytes === before[0]?.backing?.allocatedBytes);
        runs.push({ ...run, left });
      }
      if (held) {
        host.appendStdinData(held.pid, new TextEncoder().encode("x"));
        await held.exit;
      }
      return { before, runs, diagnostics };
    } finally {
      await host.destroy();
    }
  }, { root, directory, image, name: program.name, times, holds, endsAtOnce, inGroup: !alone });
}

for (const program of GROUPED_PROGRAMS) {
  test(`runs ${program.name} and gets its group back`, async ({ page }) => {
    test.setTimeout(GROUPED_SDK_FIXTURE_TIMEOUT_MS + 90_000);
    const { runs: [only], diagnostics } = await run(page, program, 1) as { runs: [Record<string, any>]; diagnostics: unknown[] };
    expect(only, JSON.stringify(diagnostics)).toMatchObject({ status: program.status ?? 0, stderr: "", left: [] });
    for (const line of program.prints) expect(only.stdout).toContain(line);
    expect(await memoryBoundaryFailures(page)).toEqual([]);
  });
}

test("runs detached-threads in a memory of its own", async ({ page }) => {
  test.setTimeout(GROUPED_SDK_FIXTURE_TIMEOUT_MS + 90_000);
  const program = groupedProgram("detached-threads");
  const { runs: [only], diagnostics } = await run(page, program, 1, { alone: true });
  expect(only, JSON.stringify(diagnostics)).toMatchObject({ status: 0, stderr: "" });
  expect(only.stdout).toContain(program.prints[0]);
});

for (const name of ["pthread", "exit-busy-thread", "native-wait-exit", "anonymous-shared", "exec-with-threads"]) {
  test(`runs ${name} again and again in the same pages`, async ({ page }) => {
    test.setTimeout(GROUPED_SDK_FIXTURE_TIMEOUT_MS + 240_000);
    const program = groupedProgram(name);
    const { before: [before], runs, diagnostics } = await run(page, program, 12, { holds: true }) as {
      before: any[]; runs: Record<string, any>[]; diagnostics: unknown[] };
    for (const run of runs) {
      expect(run, JSON.stringify(diagnostics)).toMatchObject({ status: program.status ?? 0, stderr: "" });
      expect(run.left[0].admission).toEqual(before.admission);
      expect(run.left[0].backing).toMatchObject({ allocatedBytes: before.backing.allocatedBytes, quarantinedReplicas: 0 });
    }
    // The group may grow once more when an old image is still there while a new
    // one starts, or threads overlap, but not with each cycle.
    const { physicalExtentBytes: empty } = before.backing;
    const grown = runs.map((run) => run.left[0].backing.physicalExtentBytes - empty);
    expect(Math.max(...grown), grown.join()).toBeLessThanOrEqual(2 * grown[0]!);
  });
}

test("ends a thread that computes as soon as its program exits", async ({ page }) => {
  test.setTimeout(GROUPED_SDK_FIXTURE_TIMEOUT_MS + 90_000);
  const { runs, diagnostics, byItself } = await run(page, groupedProgram("exit-busy-thread"), 1, { endsAtOnce: true });
  expect(runs).toMatchObject([{ status: 0, stderr: "" }]);
  expect({ diagnostics, byItself }).toEqual({ diagnostics: [], byItself: true });
});
