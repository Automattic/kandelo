import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { KandeloImageFs } from "../../../../images/vfs/lib/kandelo-image-fs";
import { tryResolveBinary } from "../../../../host/src/shared/binary-resolver";
import { writeVfsBinary } from "../../../../images/vfs/lib/image-helpers";
import { makeHostScratchTempRoot, runCentralizedProgram } from "../../../../host/test/centralized-test-helper";

const unzipBinary = tryResolveBinary("programs/unzip/unzip.wasm");

describe.skipIf(!unzipBinary)("unzip", () => {
  it("reports version", async () => {
    const result = await runCentralizedProgram({
      programPath: unzipBinary!,
      argv: ["unzip", "--version"],
      timeout: 10_000,
    });
    expect(result.stdout + result.stderr).toContain("UnZip");
  });

  it("extracts a Zstandard member through the guest CLI", async () => {
    const root = makeHostScratchTempRoot("unzip-zstd-");
    try {
      const stage = join(root, "stage");
      const zip = join(root, "fixture.zip");
      const payload = "Kandelo ZIP method 93\n".repeat(15_000);
      mkdirSync(stage);
      writeFileSync(join(stage, "payload"), payload);
      const helper = fileURLToPath(new URL("../../../../images/vfs/scripts/create-deterministic-zip.sh", import.meta.url));
      execFileSync("bash", [helper, stage, zip]);

      const image = KandeloImageFs.create();
      writeVfsBinary(image, "/fixture.zip", readFileSync(zip), 0o644);
      const result = await runCentralizedProgram({
        programPath: unzipBinary!,
        argv: ["unzip", "-p", "/fixture.zip", "payload"],
        rootfsImage: await image.saveImage(),
        timeout: 10_000,
      });
      expect(result.exitCode, result.stderr).toBe(0);
      expect(result.stdout).toBe(payload);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
});
