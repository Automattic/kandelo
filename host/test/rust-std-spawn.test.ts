import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";

import { afterAll, beforeAll, describe, expect, it } from "vitest";

import { runCentralizedProgram } from "./centralized-test-helper";
import {
  buildRustSpawnDemo,
  RUST_SPAWN_DEMO_GUEST_PATH,
  type RustSpawnDemo,
} from "./fixtures/rust-spawn-demo";

// WHY: Kandelo's std launches commands with posix_spawn
// (sdk/rust/std-kandelo.patch, "Process spawning"). The ordinary std keeps
// fork for what posix_spawn cannot express; std built with
// `--cfg kandelo_spawn_only` has no fork call, which is how rustc avoids
// fork instrumentation. The browser twin is
// apps/browser-demos/test/rust-std-spawn.spec.ts.
function hasToolchain(): boolean {
  for (const tool of ["cargo", "wasm32-kandelo-cc"]) {
    try {
      execFileSync(tool, ["--version"], { stdio: "ignore" });
    } catch {
      return false;
    }
  }
  return true;
}

function imports(path: string): string[] {
  const module = new WebAssembly.Module(readFileSync(path));
  return WebAssembly.Module.imports(module).map((imp) => `${imp.module}.${imp.name}`);
}

describe.skipIf(!hasToolchain())("Rust std::process::Command through posix_spawn", () => {
  let demo: RustSpawnDemo;
  beforeAll(() => {
    demo = buildRustSpawnDemo();
  }, 1_800_000);
  afterAll(() => demo?.cleanup());

  async function run(path: string, mode: string) {
    const result = await runCentralizedProgram({
      programPath: path,
      argv: [RUST_SPAWN_DEMO_GUEST_PATH, mode],
      execPrograms: new Map([[RUST_SPAWN_DEMO_GUEST_PATH, path]]),
      useDefaultRootfs: false,
      captureForkCount: true,
      timeout: 60_000,
    });
    return { result, dump: `exit=${result.exitCode}\nstdout=${result.stdout}\nstderr=${result.stderr}` };
  }

  it("keeps fork only in the ordinary std", () => {
    expect(imports(demo.forkFallback)).toContain("kernel.kernel_fork");
    expect(imports(demo.spawnOnly)).not.toContain("kernel.kernel_fork");
  });

  it("spawns without fork and forks only for pre_exec", async () => {
    const { result, dump } = await run(demo.forkFallback, "fork-fallback");
    expect(result.exitCode, dump).toBe(0);
    expect(result.stdout, dump).toContain("SPAWN DEMO OK (fork-fallback)");
    // One sample per child: three spawned children, then the pre_exec fork.
    expect(result.forkCountSamples, dump).toEqual([0n, 0n, 0n, 1n]);
  }, 120_000);

  it("refuses pre_exec when std has no fork", async () => {
    const { result, dump } = await run(demo.spawnOnly, "spawn-only");
    expect(result.exitCode, dump).toBe(0);
    expect(result.stdout, dump).toContain("SPAWN DEMO OK (spawn-only)");
    expect(result.forkCountSamples, dump).toEqual([0n, 0n, 0n]);
  }, 120_000);
});
