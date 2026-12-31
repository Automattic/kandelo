import { readFileSync } from "node:fs";
import { afterAll, beforeAll, expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { NodeComputer } from "../src/owner/node/computer";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

let program: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  program = compileSdkFixture(new URL("./fixtures/semaphore-undo.c", import.meta.url), ["-pthread"], { forkInstrument: true });
}, 600_000);
afterAll(() => program?.cleanup());

it("the end of a process takes back what it did with SEM_UNDO", async () => {
  const files = KandeloImageFs.create();
  files.writeFile("/program", readFileSync(program.programPath), 0o755);
  let output = "";
  const add = (_pid: number, data: Uint8Array) => { output += new TextDecoder().decode(data); };
  const host = new NodeComputer({ onStdout: add, onStderr: add });
  try {
    await host.start({ from: await files.saveImage() });
    const { exit } = await host.spawn("/program", ["semaphore-undo", "/program"]);
    expect({ status: await exit, output }).toEqual({ status: 0, output:
      "a killed process gave the semaphore back\n"
      + "fork left it, exec kept it, exit gave it back\n"
      + "the end of a thread did not, the end of its process did\nPASS\n" });
  } finally {
    await host.destroy();
  }
}, 60_000);
