/**
 * Programs that run in a Worker another program ran in, on Node: the same
 * program as apps/browser-demos/test/worker-reuse.spec.ts.
 */
import { afterAll, beforeAll, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { resolveBinary } from "../src/binary-resolver";
import { NodeKernelHost } from "../src/node-kernel-host";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

let probe: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  probe = compileSdkFixture(new URL("./fixtures/worker-reuse.c", import.meta.url), ["-pthread"], { forkInstrument: true });
}, 600_000);
afterAll(() => probe?.cleanup());

it.each([true, false])("nothing carries over between programs, with direct syscalls %s", async (directSyscalls) => {
  const fs = KandeloImageFs.create();
  let image: Uint8Array;
  try {
    fs.mkdir("/bin", 0o755);
    fs.mkdir("/tmp", 0o1777);
    fs.writeFile("/bin/probe", new Uint8Array(readFileSync(probe.programPath)), 0o755);
    image = await fs.saveImage();
  } finally {
    fs.reset();
  }
  let stdout = "";
  let stderr = "";
  const host = new NodeKernelHost({
    rootfsImage: image,
    directSyscalls,
    onStdout: (_pid, data) => { stdout += new TextDecoder().decode(data); },
    onStderr: (_pid, data) => { stderr += new TextDecoder().decode(data); },
  });
  try {
    await host.init(Uint8Array.from(readFileSync(resolveBinary("kernel.wasm"))).buffer);
    const { exit } = await host.spawnFromVfs("/bin/probe", ["probe"]);
    expect({ status: await exit, stdout, stderr }).toEqual({ status: 0, stdout: "60 programs ran\n", stderr: "" });
  } finally {
    await host.destroy();
  }
}, 60_000);
