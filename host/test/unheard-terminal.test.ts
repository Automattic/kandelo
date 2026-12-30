import { readFileSync } from "node:fs";
import { afterAll, beforeAll, expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { NodeComputer } from "../src/owner/node/computer";
import { compileSdkFixture } from "./support/compile-sdk-fixture";
import { everyLine, unheardTerminals } from "./support/unheard-terminal";

let program: ReturnType<typeof compileSdkFixture>;
beforeAll(() => { program = compileSdkFixture(new URL("./fixtures/terminal-output.c", import.meta.url)); }, 120_000);
afterAll(() => program?.cleanup());

// A browser runs the same in apps/browser-demos/test/unheard-terminal.spec.ts.
it("keeps what a program writes until somebody listens, and lets the program wait", async () => {
  const image = KandeloImageFs.create();
  image.mkdir("/bin", 0o755);
  image.mkdir("/tmp", 0o1777);
  image.writeFile("/bin/terminal-output", readFileSync(program.programPath), 0o755);
  const computer = new NodeComputer();
  await computer.start({ from: await image.saveImage() });
  let result: Awaited<ReturnType<typeof unheardTerminals>>;
  try {
    result = await unheardTerminals(computer);
  } finally {
    await computer.destroy();
  }
  const all = everyLine();
  expect(result.late).toEqual({ status: 0, output: all });
  const { status, output } = result.interrupted, kept = output.slice(0, output.indexOf("^C"));
  expect({ status, killed: result.killed }).toEqual({ status: 130, killed: 137 });
  expect(kept.length).toBeGreaterThanOrEqual(64 * 1024);
  expect(kept.length).toBeLessThan(all.length);
  expect(all.startsWith(kept)).toBe(true);
}, 60_000);
