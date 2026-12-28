import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../../../", import.meta.url));

/** Build a test's WASI program, which no SDK is needed for. */
export function compileWasiFixture(source: URL) {
  const base = join(root, "target", "host-fs-test-scratch");
  mkdirSync(base, { recursive: true });
  const scratch = mkdtempSync(join(base, "wasi-fixture-"));
  const cleanup = () => rmSync(scratch, { recursive: true, force: true });
  const programPath = join(scratch, "program.wasm");
  try {
    execFileSync(fileURLToPath(new URL("./compile-wasi-fixture.sh", import.meta.url)), [
      fileURLToPath(source), programPath,
    ], { cwd: root, stdio: "pipe" });
    return { programPath, cleanup };
  } catch (error) { cleanup(); throw error; }
}
