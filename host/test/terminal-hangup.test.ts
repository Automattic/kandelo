import { readFileSync } from "node:fs";
import { afterAll, beforeAll, expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { NodeComputer } from "../src/owner/node/computer";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

let program: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  program = compileSdkFixture(new URL("./fixtures/terminal-hangup.c", import.meta.url), [], { forkInstrument: true });
}, 600_000);
afterAll(() => program?.cleanup());

// macOS prints the same.
it("programs hear that their terminal is gone, or the leader of its session", async () => {
  const files = KandeloImageFs.create();
  files.writeFile("/program", readFileSync(program.programPath), 0o755);
  let output = "";
  const add = (_pid: number, data: Uint8Array) => { output += new TextDecoder().decode(data); };
  const host = new NodeComputer({ onStdout: add, onStderr: add });
  try {
    await host.start({ from: await files.saveImage() });
    const { exit } = await host.spawn("/program", ["terminal-hangup"]);
    expect({ status: await exit, output }).toEqual({ status: 0, output: `the leader ends
ready
the foreground job hung up
leader: 0
the terminal goes
ready
listening
the leader hung up: reads end, writes fail
the foreground job hung up
leader: 0
the leader ends, SIGHUP is ignored
ready
who ignores it lives: 0
leader: 0
PASS
` });
  } finally {
    await host.destroy();
  }
}, 60_000);
