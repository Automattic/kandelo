import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

interface FixtureOptions {
  forkInstrument?: boolean;
  arch?: "wasm32" | "wasm64";
}

const root = fileURLToPath(new URL("../../../", import.meta.url));

/** The same git-ignored scratch root as centralized-test-helper's
 * makeHostScratchTempRoot. Kept here, not imported: Playwright specs load
 * this module, and the helper's import graph reaches host/src/linux/engine,
 * whose JSON import Playwright's loader refuses without an import attribute,
 * so every spec importing this module failed to load ("No tests found"). */
function makeFixtureScratch(): string {
  const base = join(root, "target", "host-fs-test-scratch");
  mkdirSync(base, { recursive: true });
  return mkdtempSync(join(base, "sdk-fixture-"));
}

/** Apply the same ABI digest as the normal package and fixture builders. */
export function stampFixtureAbiContract(programPath: string): void {
  const configured = process.env.WASM_POSIX_XTASK_BIN;
  const target = configured ? undefined
    : execFileSync("rustc", ["-vV"], { encoding: "utf8" }).match(/^host: (.+)$/m)![1];
  execFileSync(configured ?? "cargo", [
    ...(configured ? [] : ["run", "-p", "xtask", "--target", target!, "--quiet", "--"]),
    "stamp-abi-contract", programPath,
  ], { cwd: root, stdio: "pipe" });
}

/** Build and stamp a test-owned guest using the current SDK and ABI contract. */
export function compileSdkFixture(
  source: URL, linkArgs: string[] = [],
  { forkInstrument = false, arch = "wasm32" }: FixtureOptions = {},
) {
  const scratch = makeFixtureScratch();
  const cleanup = () => rmSync(scratch, { recursive: true, force: true });
  const programPath = join(scratch, "probe.wasm");
  try {
    const linked = forkInstrument ? `${programPath}.linked` : programPath;
    execFileSync(join(root, `sdk/bin/${arch}posix-cc`), [
      fileURLToPath(source), "-O2", ...linkArgs, "-o", linked,
    ], { cwd: root, stdio: "pipe" });
    if (forkInstrument) execFileSync("bash", [
      join(root, "scripts/run-wasm-fork-instrument.sh"), linked, "-o", programPath,
    ], { cwd: root, stdio: "pipe" });
    stampFixtureAbiContract(programPath);
    return { programPath, cleanup };
  } catch (error) { cleanup(); throw error; }
}
