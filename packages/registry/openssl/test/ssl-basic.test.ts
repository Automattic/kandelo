import { execFileSync } from "node:child_process";
import { rmSync } from "node:fs";
import { join } from "node:path";
import { expect, it } from "vitest";
import { findRepoRoot } from "../../../../host/src/shared/binary-resolver";
import {
  makeHostScratchTempRoot,
  runCentralizedProgram,
} from "../../../../host/test/centralized-test-helper";

it("creates and frees an OpenSSL context linked through the guest SDK", async () => {
  const root = findRepoRoot();
  // Resolving the pinned library can build it on a cold cache.
  const args = ["build-deps", "resolve", "openssl", "--arch", "wasm32"];
  const xtask = process.env.WASM_POSIX_XTASK_BIN;
  if (!xtask) {
    const host = execFileSync("rustc", ["-vV"], { encoding: "utf8" }).match(/^host: (.+)$/m)![1];
    args.unshift("run", "-p", "xtask", "--target", host, "--quiet", "--");
  }
  const prefix = execFileSync(xtask ?? "cargo", args, {
    cwd: root, encoding: "utf8", stdio: ["ignore", "pipe", "inherit"], timeout: 900_000,
  }).trim().split("\n").at(-1)!;

  const directory = makeHostScratchTempRoot("openssl-basic-");
  try {
    const program = join(directory, "ssl_basic.wasm");
    execFileSync(join(root, "sdk/bin/wasm32posix-cc"), [
      "-O2", "-I", join(prefix, "include"),
      join(import.meta.dirname, "ssl_basic.c"),
      "-L", join(prefix, "lib"), "-lssl", "-lcrypto", "-o", program,
    ], { cwd: root, stdio: "pipe" });
    const result = await runCentralizedProgram({
      programPath: program,
      argv: ["ssl_basic"],
      useDefaultRootfs: false,
    });
    expect(result.exitCode, result.stderr).toBe(0);
    expect(result.stdout).toContain("OK: SSL_CTX_new succeeded");
    expect(result.stdout).toContain("OpenSSL version:");
    expect(result.stdout).toContain("OK: SSL_CTX_free succeeded");
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}, 960_000);
