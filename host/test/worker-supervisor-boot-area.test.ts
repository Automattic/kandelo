import { readFileSync } from "node:fs";
import { afterAll, afterEach, beforeAll, describe, expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

// A Worker that attaches to the kernel borrows one stack that the computer has
// for this, under a lock word of its own, and waits for the kernel lock while
// it holds that word. A program that is killed there, or whose Worker dies
// there, must not keep the word: every later program would wait for it for
// ever. KANDELO_TEST_DIRECT_HOLD_BOOT_AREA, a test-only fault boundary in
// host/src/direct/direct-kernel-instance.ts, holds the first Worker there.
const HOLD = "KANDELO_TEST_DIRECT_HOLD_BOOT_AREA";
const previous = process.env[HOLD];
let program: ReturnType<typeof compileSdkFixture>;
let host: NodeComputer | undefined;

beforeAll(() => {
  program = compileSdkFixture(new URL("./fixtures/direct-attach.c", import.meta.url), []);
}, 600_000);

afterAll(() => program?.cleanup());

afterEach(async () => {
  if (previous === undefined) delete process.env[HOLD];
  else process.env[HOLD] = previous;
  await host?.destroy().catch(() => {});
  host = undefined;
});

async function start(hold: "wait" | "exit"): Promise<NodeComputer> {
  process.env[HOLD] = hold;
  const image = KandeloImageFs.create();
  image.mkdir("/tmp", 0o1777);
  const rootfsImage = await image.saveImage();
  image.reset();
  host = new NodeComputer();
  await host.start({ from: rootfsImage });
  return host;
}

const spawn = (computer: NodeComputer) =>
  computer.spawn(Uint8Array.from(readFileSync(program.programPath)).buffer, ["direct-attach"], { stdin: new Uint8Array() });

/** `step`, or the name of the step that never ended. */
async function within<T>(name: string, step: Promise<T>): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    return await Promise.race([step, new Promise<never>((_, reject) => {
      timer = setTimeout(() => reject(new Error(`${name} hung`)), 20_000);
    })]);
  } finally {
    clearTimeout(timer);
  }
}

describe("a Worker that ends while it attaches to the kernel", () => {
  it("lets later programs attach when its program is killed", async () => {
    const channel = new BroadcastChannel("kandelo-test-boot-area");
    try {
      const held = new Promise<void>((resolve) => { channel.onmessage = () => resolve(); });
      const computer = await start("wait");
      const first = await spawn(computer);
      await within("the first program, on its way to the kernel,", held);
      await within("the end of the first program", internals(computer).terminateProcess(first.pid));
      const second = await spawn(computer);
      expect(await within("the later program", second.exit)).toBe(0);
    } finally {
      channel.close();
    }
  }, 60_000);

  it("lets later programs attach when the Worker dies by itself", async () => {
    const computer = await start("exit");
    const first = await spawn(computer);
    expect(await within("the first program", first.exit)).not.toBe(0);
    const second = await spawn(computer);
    expect(await within("the later program", second.exit)).toBe(0);
  }, 60_000);
});
