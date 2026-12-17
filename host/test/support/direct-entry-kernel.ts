import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "../../..");
// The cargo-workspace CI suite builds the same kernel into the same
// directory, so this build is a no-op there and after a first run.
const target = join(repoRoot, "target", "direct-entry");

/** Build (or reuse) the kernel with the in-thread `direct-entry` feature. */
export function directEntryKernel(): Uint8Array {
  execFileSync("cargo", [
    "build", "--release", "-p", "kandelo", "-Z", "build-std=core,alloc",
    "--features", "direct-entry",
  ], { cwd: repoRoot, env: { ...process.env, CARGO_TARGET_DIR: target }, stdio: "inherit" });
  return new Uint8Array(readFileSync(join(target, "wasm32-unknown-unknown", "release", "kandelo_kernel.wasm")));
}
