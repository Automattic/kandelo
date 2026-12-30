import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

const root = fileURLToPath(new URL("../../", import.meta.url));

/**
 * Translate one small program with `wasm32-kandelo-shared-memory` before any test
 * runs. The tool has Cargo build its Rust parts on every call. After a change
 * to one of them that takes minutes, which would otherwise count against the
 * time limit of the first test that translates a program.
 *
 * There is no time limit here, and a build error stops the run. Without the dev
 * shell or the SDK's libc no test can translate a program, so then there is
 * nothing to prepare: some browser checks run that way.
 *
 * WHY TypeScript: Vitest and Playwright call it as a global setup.
 */
export function setup(): void {
  if (!process.env.KANDELO_DEV_SHELL_TOOL_PATH || !existsSync(join(root, "sysroot/lib/libc.a"))) return;
  console.log("[shared-memory-tool] Preparing wasm32-kandelo-shared-memory...");
  // It forks, so that the fork instrumenter is built here too.
  const { programPath, cleanup } = compileSdkFixture(
    new URL("./fixtures/fork-memory-clone.c", import.meta.url), [], { forkInstrument: true },
  );
  try {
    execFileSync(join(root, "sdk/bin/wasm32-kandelo-shared-memory"), [programPath, "-o", `${programPath}.grouped.wasm`],
      { cwd: root, stdio: "pipe" });
  } finally {
    cleanup();
  }
}
