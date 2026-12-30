/**
 * Vitest integration test for the dlopen example.
 *
 * Builds and runs the dlopen example, verifying that:
 * - hello-lib.so loads via dlopen
 * - Functions are callable via dlsym'd pointers
 * - Global state (call_count) works in shared library
 * - dlsym returns null for missing symbols
 */
import { describe, it, expect, beforeAll } from "vitest";
import { existsSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { resolve, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { runCentralizedProgram } from "../../host/test/centralized-test-helper";
import { tryResolveBinary } from "../../host/src/shared/binary-resolver";

const __dirname = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(__dirname, "../..");

const hasSysroot = existsSync(resolve(REPO_ROOT, "sysroot/lib/libc.a"));
const hasKernel = tryResolveBinary("kernel.wasm") !== null;
const guestLibrary = "/usr/lib/hello-lib.so";

describe.skipIf(!hasSysroot || !hasKernel)("dlopen example", () => {
  beforeAll(() => {
    // Build the example
    execFileSync("bash", [resolve(__dirname, "build.sh")], {
      stdio: "pipe",
      cwd: REPO_ROOT,
    });
  });

  it("loads shared library and calls functions via dlopen/dlsym", async () => {
    const result = await runCentralizedProgram({
      programPath: resolve(__dirname, "main.wasm"),
      argv: ["main", guestLibrary],
      useDefaultRootfs: false,
      execPrograms: new Map([[guestLibrary, resolve(__dirname, "hello-lib.so")]]),
      timeout: 10_000,
    });

    expect(result.exitCode, result.stdout + result.stderr).toBe(0);
    expect(result.stdout).toContain("Library loaded successfully");
    expect(result.stdout).toContain("add(3, 4) = 7");
    expect(result.stdout).toContain("add(100, 200) = 300");
    expect(result.stdout).toContain("multiply(5, 6) = 30");
    expect(result.stdout).toContain("call_count = 3");
    expect(result.stdout).toContain("Hello from a dynamically loaded library!");
    expect(result.stdout).toContain("Expected: symbol not found");
    expect(result.stdout).toContain("Library unloaded. Done.");
  });
});
