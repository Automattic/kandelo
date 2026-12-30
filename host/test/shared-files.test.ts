import { mkdtempSync, mkdirSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vitest";

import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { resolveBinary } from "../src/shared/binary-resolver";
import { NodeComputer } from "../src/owner/node/computer";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

// scripts/test-wasmtime-smoke.sh runs the same program on the Wasmtime host,
// and apps/browser-demos/test/shared-files.spec.ts in browsers.
let program: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  program = compileSdkFixture(new URL("./fixtures/shared-files.c", import.meta.url), [], { forkInstrument: true });
}, 600_000);
afterAll(() => program?.cleanup());

describe("a shared mapping of a file", () => {
  it.each(["/tmp", "/shared/mapped"])("agrees with descriptors and other processes in %s", async (directory) => {
    const bytes = readFileSync(program.programPath);
    const files = KandeloImageFs.create(readFileSync(resolveBinary("kandelo_image_module32.wasm")));
    files.mkdir("/shared", 0o755);
    files.writeFile("/program", bytes, 0o755);
    const rootfsImage = await files.saveImage();
    files.reset();
    const shared = mkdtempSync(join(tmpdir(), "kandelo-shared-files-"));
    mkdirSync(join(shared, "mapped"));
    let output = "";
    const collect = (_pid: number, text: Uint8Array) => { output += new TextDecoder().decode(text); };
    const host = new NodeComputer({ extraMounts: [{ mountPoint: "/shared", hostPath: shared }], onStdout: collect, onStderr: collect,
    });
    try {
      await host.start({ from: rootfsImage });
      const status = await (await host.spawn(new Uint8Array(bytes).buffer, ["shared-files", directory, "/program"])).exit;
      expect({ status, output }).toEqual({ status: 0, output: "SHARED_FILES_PASS\n" });
      if (directory === "/tmp") return;
      const found = ["kept", "exited", "execed"].map((name) => readFileSync(join(shared, "mapped", name), "utf8"));
      expect(found).toEqual(["pPcCmain", "done", "done"]);
    } finally {
      await host.destroy();
      rmSync(shared, { recursive: true, force: true });
    }
  }, 120_000);
});
