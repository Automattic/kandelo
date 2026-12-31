/**
 * On-demand fork resume across dlopened side modules, run in both
 * instrumentation modes like host/test/fork-on-demand-resume.test.ts. Each
 * module instance saves its frames in its own chain; the host generates one
 * module whose continuations span the instances, so a library frame calls
 * the next frame in the main program directly, and the reverse.
 * The grouped cases run the program and library as their shared-memory
 * translations (wasm32posix-shared-memory), as a memory group launches them.
 * See docs/plans/2026-12-18-on-demand-fork-resume-design.md (Side modules).
 */
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { ensureDirRecursive } from "../../images/vfs/scripts/vfs-image-helpers";
import { resolveBinary } from "../src/shared/binary-resolver";
import { readLibrary, readProgramFacts } from "./support/wasm-reader";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { sharedMemoryProgramPath } from "../src/program/shared-memory-program";
import { makeHostScratchTempRoot, runCentralizedProgram } from "./centralized-test-helper";
import { TEST_MEMORY_GROUPS, memoryGroupOfPages } from "./support/memory-group";
import {
  FORK_ON_DEMAND_ARGS,
  FORK_SIDE_CASES,
  FORK_SIDE_LIBRARY_PATH,
  buildForkSideFixture,
  type ForkSideFixture,
} from "./support/fork-side-module-fixtures";

const scratch = makeHostScratchTempRoot("kandelo-fork-on-demand-side-");
const TIMEOUT_MS = 150_000;
const translator = join(import.meta.dirname, "../../sdk/bin/wasm32posix-shared-memory");
const GUEST_PROGRAM = "/usr/bin/fork-side";
const sha256 = (bytes: Uint8Array) => createHash("sha256").update(bytes).digest("hex");

/**
 * Run the fixture in a memory group: each file at its guest path with its
 * translated variant at its content address, as the shell composer installs
 * them.
 */
async function runGrouped(fixture: ForkSideFixture) {
  const fs = KandeloImageFs.create();
  let image: Uint8Array;
  try {
    for (const path of ["/tmp", "/usr", "/usr/bin", "/lib"]) fs.mkdir(path, path === "/tmp" ? 0o1777 : 0o755);
    const install = (guest: string, host: string, sideModule: boolean) => {
      const bytes = new Uint8Array(readFileSync(host));
      fs.writeFile(guest, bytes, 0o755);
      execFileSync(translator, [...(sideModule ? ["--side-module"] : []), host, "-o", `${host}.grouped`], {
        stdio: "pipe",
      });
      const variant = sharedMemoryProgramPath(sha256(bytes));
      ensureDirRecursive(fs, variant.slice(0, variant.lastIndexOf("/")));
      fs.writeFile(variant, new Uint8Array(readFileSync(`${host}.grouped`)), 0o755);
    };
    install(GUEST_PROGRAM, fixture.programPath, false);
    install(FORK_SIDE_LIBRARY_PATH, fixture.libraryPath, true);
    image = await fs.saveImage();
  } finally {
    fs.reset();
  }
  let stdout = "";
  let stderr = "";
  const host = new NodeComputer({
    maxProgramMemoryBytes: 1024 * 1024 * 1024,
    onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
    onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
  }, {
    memoryGroups: TEST_MEMORY_GROUPS,
  });
  try {
    await host.start({
      from: image,
      kernel: Uint8Array.from(readFileSync(resolveBinary("kernel.wasm"))).buffer,
    });
    const { exit } = await internals(host).spawn(GUEST_PROGRAM, ["fork-side", FORK_SIDE_LIBRARY_PATH], {
      memoryGroup: memoryGroupOfPages(16384),
    });
    return { status: await exit, stdout, stderr };
  } finally {
    await host.destroy();
  }
}

function run(fixture: ForkSideFixture) {
  return runCentralizedProgram({
    programPath: fixture.programPath,
    argv: ["fork-side", FORK_SIDE_LIBRARY_PATH],
    execPrograms: new Map([[FORK_SIDE_LIBRARY_PATH, fixture.libraryPath]]),
    useDefaultRootfs: false,
    timeout: 30_000,
  });
}

const modes = [
  { mode: "replay", args: ["--resume", "replay"] },
  { mode: "on-demand", args: FORK_ON_DEMAND_ARGS },
] as const;

describe.each(modes)("$mode side-module fork resume", ({ mode, args }) => {
  it.each(FORK_SIDE_CASES)("$name", async ({ library, main, contains }) => {
    const fixture = buildForkSideFixture(library, main, args, args, scratch);
    try {
      expect(readLibrary(readFileSync(fixture.libraryPath)).resumesOnDemand).toBe(mode === "on-demand");
      expect(readProgramFacts(readFileSync(fixture.programPath)).resumesOnDemand).toBe(mode === "on-demand");
      const result = await run(fixture);
      expect(result.exitCode, `stdout:\n${result.stdout}\nstderr:\n${result.stderr}`).toBe(0);
      for (const fragment of contains) expect(result.stdout).toContain(fragment);
      expect(result.hostDiagnostics).toEqual([]);
    } finally {
      fixture.cleanup();
    }
  }, TIMEOUT_MS);

  it.each(FORK_SIDE_CASES)("grouped: $name", async ({ library, main, contains }) => {
    const fixture = buildForkSideFixture(library, main, args, args, scratch);
    try {
      const result = await runGrouped(fixture);
      expect(result.status, `stdout:\n${result.stdout}\nstderr:\n${result.stderr}`).toBe(0);
      for (const fragment of contains) expect(result.stdout).toContain(fragment);
    } finally {
      fixture.cleanup();
    }
  }, TIMEOUT_MS);
});

describe("mixed side-module fork resume", () => {
  it("refuses to resume a stack that crosses a replay library from an on-demand program", async () => {
    const { library, main } = FORK_SIDE_CASES[0]!;
    const fixture = buildForkSideFixture(library, main, FORK_ON_DEMAND_ARGS, ["--resume", "replay"], scratch);
    try {
      expect(readLibrary(readFileSync(fixture.libraryPath)).resumesOnDemand).toBe(false);
      expect(readProgramFacts(readFileSync(fixture.programPath)).resumesOnDemand).toBe(true);
      const result = await run(fixture);
      const output = `stdout:\n${result.stdout}\nstderr:\n${result.stderr}\n${JSON.stringify(result.hostDiagnostics)}`;
      expect(result.exitCode, output).not.toBe(0);
      expect(result.stdout, output).not.toContain("SIDE_FORK 1");
      expect(output).toContain("a stack crosses modules that resume in different ways (0x0, 0x1)");
    } finally {
      fixture.cleanup();
    }
  }, TIMEOUT_MS);
});
