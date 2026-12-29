import { describe, expect, it } from "vitest";
import { tryResolveBinary } from "../src/binary-resolver";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { runCentralizedProgram } from "../../test/centralized-test-helper";

const script = `
  const assert = require("node:assert/strict");
  const { spawn } = require("node:child_process");
  const { once } = require("node:events");
  const { setTimeout } = require("node:timers/promises");

  (async () => {
    const child = spawn("/bin/sh", ["-c", "echo hi; exit 17"], {
      stdio: ["ignore", "pipe", "inherit"],
    });
    assert.ok(child.pid > 0);
    const exit = once(child, "exit");
    const close = once(child, "close");
    const chunks = [];
    for await (const chunk of child.stdout) chunks.push(chunk);
    assert.equal(Buffer.concat(chunks).toString(), "hi\\n");
    assert.deepEqual(await exit, [17, null]);
    assert.deepEqual(await close, [17, null]);
    assert.equal(await setTimeout(50, "fired"), "fired");
    console.log("SUBPROCESS OK");
  })().catch(error => {
    console.error(error);
    process.exitCode = 1;
  });
`;

describe("spidermonkey-node native subprocesses", () => {
  const override = process.env.WASM_POSIX_ESM_PROBE_NODE;
  const nodeWasm = override ?? tryResolveBinary("programs/spidermonkey-node/spidermonkey-node.wasm");
  const shWasm = tryResolveBinary("programs/sh.wasm");

  it.runIf(nodeWasm != null && shWasm != null)(
    "spawns a real process, drains its pipe, reaps its exit, and delivers a timer",
    async () => {
      const image = KandeloImageFs.create();
      image.writeFile("/subprocess.cjs", new TextEncoder().encode(script), 0o644);
      const result = await runCentralizedProgram({
        programPath: nodeWasm!,
        argv: ["node", "/subprocess.cjs"],
        rootfsImage: await image.saveImage(),
        useDefaultRootfs: false,
        execPrograms: new Map([["/bin/sh", shWasm!]]),
        timeout: 60_000,
      });
      expect(result.exitCode, result.stderr).toBe(0);
      expect(result.stdout).toBe("SUBPROCESS OK\n");
    },
    90_000,
  );
});
