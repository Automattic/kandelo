/**
 * What execve and execveat accept and refuse, by a real program.
 * apps/browser-demos/test/exec-request.spec.ts is the browser half, and
 * crates/runtime-core/src/exec_request/tests.rs has the exact limits.
 */
import { afterAll, beforeAll, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { resolveBinary } from "../src/shared/binary-resolver";
import { NodeComputer } from "../src/owner/node/computer";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

let probe: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  probe = compileSdkFixture(new URL("./fixtures/exec-request.c", import.meta.url));
}, 600_000);
afterAll(() => probe?.cleanup());

it("refuses a bad request with its errno and passes a good one on unchanged", async () => {
  const fs = KandeloImageFs.create();
  let image: Uint8Array;
  try {
    fs.mkdir("/bin", 0o755);
    fs.writeFile("/bin/probe", new Uint8Array(readFileSync(probe.programPath)), 0o755);
    image = await fs.saveImage();
  } finally {
    fs.reset();
  }
  let stdout = "";
  const host = new NodeComputer({
    onStdout: (_pid, data) => { stdout += new TextDecoder().decode(data); },
  });
  try {
    await host.start({
      from: image,
      kernel: Uint8Array.from(readFileSync(resolveBinary("kernel.wasm"))).buffer,
    });
    const program = await host.spawn("/bin/probe", ["probe"]);
    const status = await program.exit;
    expect(stdout).toBe("refusals ok\nfrom a directory\nfrom a descriptor\nfrom here\nfrom a script\n");
    expect(status).toBe(0);
  } finally {
    await host.destroy();
  }
}, 30_000);
