import { readFileSync } from "node:fs";
import { afterAll, beforeAll, expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { NodeComputer } from "../src/owner/node/computer";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

let program: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  program = compileSdkFixture(new URL("./fixtures/terminal-keys.c", import.meta.url), [], { forkInstrument: true });
}, 600_000);
afterAll(() => program?.cleanup());

// macOS prints the same.
it("Ctrl+C that a terminal program types interrupts the job in its terminal", async () => {
  const files = KandeloImageFs.create();
  files.writeFile("/program", readFileSync(program.programPath), 0o755);
  let output = "";
  const add = (_pid: number, data: Uint8Array) => { output += new TextDecoder().decode(data); };
  const host = new NodeComputer({ onStdout: add, onStderr: add });
  try {
    await host.start({ from: await files.saveImage() });
    const { exit } = await host.spawn("/program", ["terminal-keys"]);
    expect({ status: await exit, output }).toEqual({ status: 0, output: `ended by SIGINT
ended by SIGINT
ended by SIGQUIT
without signals: 3
PASS
` });
  } finally {
    await host.destroy();
  }
}, 60_000);
