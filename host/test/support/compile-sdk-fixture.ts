import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { sdkTool } from "./sdk-tool";
import { stampFixtureAbiContract } from "./stamp-abi-contract";

export { stampFixtureAbiContract };

interface FixtureOptions {
  forkInstrument?: boolean;
  /** Extra wasm-fork-instrument arguments, such as `--keep-names`. */
  forkInstrumentArgs?: string[];
  arch?: "wasm32" | "wasm64";
  timeout?: number;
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

/** Build and stamp a test-owned guest using the current SDK and ABI contract. */
export function compileSdkFixture(
  source: URL, linkArgs: string[] = [],
  { forkInstrument = false, forkInstrumentArgs = [], arch = "wasm32", timeout }: FixtureOptions = {},
) {
  const scratch = makeFixtureScratch();
  const cleanup = () => rmSync(scratch, { recursive: true, force: true });
  const programPath = join(scratch, "probe.wasm");
  try {
    const linked = forkInstrument ? `${programPath}.linked` : programPath;
    execFileSync(join(root, "sdk/bin", sdkTool(arch, "cc")), [
      fileURLToPath(source), "-O2", ...linkArgs, "-o", linked,
    ], { cwd: root, stdio: "pipe", timeout });
    if (forkInstrument) execFileSync("bash", [
      join(root, "scripts/run-wasm-fork-instrument.sh"), linked, "-o", programPath,
      ...forkInstrumentArgs,
    ], { cwd: root, stdio: "pipe", timeout });
    stampFixtureAbiContract(programPath);
    return { programPath, cleanup };
  } catch (error) { cleanup(); throw error; }
}

interface GroupedSdkFixture {
  ordinary: ReturnType<typeof compileSdkFixture>;
  groupedPath: string;
  ordinaryBytes: Uint8Array;
  groupedBytes: Uint8Array;
}

const groupedToolTimeoutMs = 120_000;
// A probe can build an executable and a distinct exec target. Each build
// runs the compiler, the fork instrumenter and the grouped conversion.
export const GROUPED_SDK_FIXTURE_TIMEOUT_MS = 6 * groupedToolTimeoutMs;

/** Reuse one compiled pair for probe variants with the same source and link flags. */
export function createGroupedSdkFixtures() {
  const cache = new Map<string, GroupedSdkFixture>();
  return {
    build(source: URL, flags: string[] = []): GroupedSdkFixture {
      const key = JSON.stringify([source.href, flags]);
      const cached = cache.get(key);
      if (cached !== undefined) return cached;
      const ordinary = compileSdkFixture(source, flags, { forkInstrument: true, timeout: groupedToolTimeoutMs });
      const groupedPath = `${ordinary.programPath}.grouped.wasm`;
      try {
        execFileSync(join(root, "sdk/bin/wasm32-kandelo-shared-memory"), [ordinary.programPath, "-o", groupedPath],
          { cwd: root, stdio: "pipe", timeout: groupedToolTimeoutMs });
        const fixture = { ordinary, groupedPath,
          ordinaryBytes: readFileSync(ordinary.programPath), groupedBytes: readFileSync(groupedPath) };
        cache.set(key, fixture);
        return fixture;
      } catch (error) {
        ordinary.cleanup();
        throw error;
      }
    },
    cleanup() {
      for (const fixture of cache.values()) fixture.ordinary.cleanup();
      cache.clear();
    },
  };
}
