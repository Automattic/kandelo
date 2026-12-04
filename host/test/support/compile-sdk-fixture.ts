import { execFileSync } from "node:child_process";
import { rmSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { makeHostScratchTempRoot } from "../centralized-test-helper";
import { stampFixtureAbiContract } from "./stamp-abi-contract";

export { stampFixtureAbiContract };

interface FixtureOptions {
  forkInstrument?: boolean;
  arch?: "wasm32" | "wasm64";
}

const root = fileURLToPath(new URL("../../../", import.meta.url));


/** Build and stamp a test-owned guest using the current SDK and ABI contract. */
export function compileSdkFixture(
  source: URL, linkArgs: string[] = [],
  { forkInstrument = false, arch = "wasm32" }: FixtureOptions = {},
) {
  const scratch = makeHostScratchTempRoot("sdk-fixture-");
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
