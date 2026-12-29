/**
 * Node's native code may build an error value while another exception is
 * already pending, for example when URLPattern turns a failed RegExp
 * compilation into its own TypeError. V8 allows that construction. The
 * SpiderMonkey bridge must too, instead of returning an empty value that
 * aborts the process. Reduced from the upstream WPT URLPattern fixture
 * `{"pathname": "/(\\m)"}`, which expects a TypeError.
 */
import { existsSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { tryResolveBinary } from "../src/binary-resolver";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { ensureDirRecursive, writeVfsBinary } from "../../../images/vfs/lib/image-helpers";
import { runCentralizedProgram } from "../../test/centralized-test-helper";

const MAIN = [
  "try {",
  "  new URLPattern({ pathname: '/(\\\\m)' });",
  "  console.log('NO-THROW');",
  "} catch (error) {",
  "  console.log('CAUGHT', error.constructor.name);",
  "}",
  "console.log('VALID', new URLPattern({ pathname: '/:id([0-9]+)' }).test({ pathname: '/42' }));",
].join("\n");

function stage(): Uint8Array | Promise<Uint8Array> {
  const fs = KandeloImageFs.create();
  fs.setImageCapacity(1024 * 1024);
  ensureDirRecursive(fs, "/app");
  writeVfsBinary(fs, "/app/main.cjs", new TextEncoder().encode(MAIN), 0o644);
  return fs.saveImage();
}

describe("Node native error construction", () => {
  const nodeWasm = tryResolveBinary("programs/spidermonkey-node/spidermonkey-node.wasm");
  it.runIf(nodeWasm != null && existsSync(nodeWasm!))(
    "URLPattern reports an invalid pattern RegExp as a catchable TypeError",
    async () => {
      const r = await runCentralizedProgram({
        programPath: nodeWasm!,
        argv: ["node", "/app/main.cjs"],
        rootfsImage: await stage(),
        useDefaultRootfs: false,
        timeout: 60_000,
      });
      expect(r.stderr).not.toContain("FATAL ERROR");
      expect(r.stdout).toContain("CAUGHT TypeError");
      expect(r.stdout).toContain("VALID true");
      expect(r.exitCode).toBe(0);
    },
    90_000,
  );
});
