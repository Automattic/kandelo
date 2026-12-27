import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

import { HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS } from "../src/generated/abi";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "..", "..");

describe("the kernel exports that a host needs", () => {
  it("are the same in packaging and host initialization", () => {
    const buildGuard = readFileSync(
      join(repoRoot, "packages", "registry", "kernel", "build-kernel.sh"),
      "utf8",
    );
    expect(buildGuard).toMatch(/^wasm_require_kernel_host_exports "\$OUT" "\$REPO_ROOT\/abi\/snapshot\.json"$/m);

    // Capture the package guard's decoded inventory without a Wasm product.
    const required = execFileSync("bash", [
      "-c",
      'source "$1"; wasm_require_exports() { shift; printf "%s\\n" "$@"; }; wasm_require_kernel_host_exports fixture.wasm "$2"',
      "kernel-export-contract",
      join(repoRoot, "packages", "registry", "kernel", "required-host-exports.sh"),
      join(repoRoot, "abi", "snapshot.json"),
    ], { encoding: "utf8" }).trimEnd().split("\n");

    expect(required).toEqual([...HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS]);
  });
});
