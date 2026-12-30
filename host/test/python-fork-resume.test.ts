import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { findRepoRoot, tryResolveBinary } from "../src/shared/binary-resolver";
import { NodeComputer } from "../src/owner/node/computer";
import { pythonForkExpected, pythonForkScript } from "./fixtures/python-fork-resume";

// CPython from the worktree's partial image (`./run.sh partial shell
// python-browser-bundle`), forking through whichever resume mode its package
// profile chose (docs/package-management.md).
const partialDir = join(findRepoRoot(), "local-binaries/partial");
const partial = existsSync(join(partialDir, "partial.json"))
  ? JSON.parse(readFileSync(join(partialDir, "partial.json"), "utf8")) as {
    file: string;
    selection: string[];
  }
  : null;
const kernelPath = tryResolveBinary("kernel.wasm");

describe.skipIf(
  !partial?.selection.includes("python-browser-bundle") || kernelPath === null,
)("CPython forks", () => {
  it("resumes os.fork and subprocess children and parents", async () => {
    let stdout = "";
    let stderr = "";
    const host = new NodeComputer({
      onStdout: (_pid, data) => { stdout += new TextDecoder().decode(data); },
      onStderr: (_pid, data) => { stderr += new TextDecoder().decode(data); },
    });
    const kernel = new Uint8Array(readFileSync(kernelPath!));
    await host.start({
      from: new Uint8Array(readFileSync(join(partialDir, partial!.file))),
      kernel: kernel.buffer.slice(kernel.byteOffset, kernel.byteOffset + kernel.byteLength),
    });
    try {
      const python = await host.spawn("/usr/bin/python3", ["python3", "-c", pythonForkScript], {
        stdin: new Uint8Array(),
        env: ["PATH=/usr/bin:/bin", "HOME=/tmp", "TMPDIR=/tmp"],
      });
      expect(await python.exit, stdout + stderr).toBe(0);
      expect(stdout.trimEnd()).toBe(pythonForkExpected);
      expect(stderr).toBe("");
    } finally {
      await host.destroy();
    }
  }, 300_000);
});
