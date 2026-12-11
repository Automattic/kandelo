import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

// Kept free of host runtime imports so Playwright specs can build fixtures
// with it; compile-sdk-fixture.ts re-exports it.
const root = fileURLToPath(new URL("../../../", import.meta.url));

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
