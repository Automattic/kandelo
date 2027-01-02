import { readFileSync } from "node:fs";
import { afterAll, afterEach, beforeAll, expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { NodeComputer } from "../src/owner/node/computer";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

let program: ReturnType<typeof compileSdkFixture>;
let host: NodeComputer | undefined;
beforeAll(() => {
  program = compileSdkFixture(new URL("./fixtures/full-disk.c", import.meta.url), [], { forkInstrument: true });
}, 120_000);
afterEach(async () => { await host?.destroy(); host = undefined; });
afterAll(() => program?.cleanup());

// Files on `/` and `/tmp` live in the kernel's memory. When they could take all
// of it, the next allocation of the kernel ended the computer.
it.each([["/tmp/file", "/home/other"], ["/home/file", "/tmp/other"]])(
  "the computer goes on when %s fills the disk", async (path, other) => {
    const fs = KandeloImageFs.create();
    for (const directory of ["/bin", "/home", "/tmp"]) fs.mkdir(directory, 0o755);
    fs.writeFile("/bin/full-disk", readFileSync(program.programPath), 0o755);
    const rootfsImage = await fs.saveImage();
    let output = "";
    const append = (_pid: number, bytes: Uint8Array) => { output += new TextDecoder().decode(bytes); };
    // A small memory, 128 MiB, fills soon.
    host = new NodeComputer({ onStdout: append, onStderr: append }, { kernelMaxPages: 2048 });
    await host.start({ from: rootfsImage });
    for (let run = 0; run < 2; run++) {
      output = "";
      const { exit } = await host.spawn("/bin/full-disk", ["full-disk", path, other]);
      expect([await exit, output]).toEqual([0, `${path} ok\n`]);
    }
  }, 60_000);
