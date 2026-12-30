/**
 * What a key does to a program that draws on /dev/fb0 and reads its terminal:
 * reportInput() → a request to the kernel → the terminal, in the mode the program
 * chose with KDSKBMODE, and /dev/input/event0.
 */
import { readFileSync } from "node:fs";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { HOST_INPUT_WIRE } from "../src/generated/abi";
import { hostKeyPress, hostKeyRecord } from "../src/input/host-input";
import { NodeKernelHost, internals } from "../src/node-kernel-host";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

let fixture: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  fixture = compileSdkFixture(new URL("./fixtures/keyboard-console.c", import.meta.url));
}, 120_000);
afterAll(() => fixture?.cleanup());

const { keyFlags } = HOST_INPUT_WIRE;
const typed = (code: string, key: string) =>
  hostKeyRecord(keyFlags.down | keyFlags.modifiersKnown, code, key);

describe("the keyboard of a framebuffer program", () => {
  it.each([
    ["K_RAW", 0, 4, "e0 48 e0 c8"],
    ["K_XLATE", 1, 4, "1b 5b 41 e8"],
    ["K_MEDIUMRAW", 2, 4, "67 e7 08 88"],
    ["K_UNICODE", 3, 5, "1b 5b 41 c3 a8"],
  ])("%s", async (_name, mode, count, bytes) => {
    const program = readFileSync(fixture.programPath);
    let out = "";
    let ready = () => {};
    const isReady = new Promise<void>((resolve) => { ready = resolve; });
    const host = new NodeKernelHost({}, {
      onPtyOutput: (_pid, data) => {
        out += new TextDecoder().decode(data);
        if (out.includes("READY")) ready();
      },
    });
    try {
      await host.start({ from: "host" });
      const exit = host.spawn(
        program.buffer.slice(program.byteOffset, program.byteOffset + program.byteLength) as ArrayBuffer,
        ["keyboard-console", String(mode), String(count)],
        { pty: true },
      ).then(({ exit }) => exit);
      await Promise.race([isReady, exit]);
      expect(out).toContain("READY");
      internals(host).reportInput(hostKeyPress("ArrowUp", true));
      internals(host).reportInput(hostKeyPress("ArrowUp", false));
      internals(host).reportInput(typed("Digit7", "è"));
      internals(host).reportInput(hostKeyPress("Digit7", false));
      expect(await exit, out).toBe(0);
      expect(out).toContain(`tty ${bytes}\r\n`);
      // The keyboard device has the keys in every mode.
      expect(out).toMatch(/keys 103:1 103:0 8:1/);
    } finally {
      await host.destroy().catch(() => {});
    }
  }, 60_000);
});
