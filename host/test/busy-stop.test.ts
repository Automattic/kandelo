/** Stopping and ending, with signals, a program that computes and makes no call. */
import { readFileSync } from "node:fs";
import { afterAll, expect, it } from "vitest";
import { ABI_SYSCALLS, WAIT_WUNTRACED } from "../src/generated/abi";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

const CTRL_C = 0x03, CTRL_Z = 0x1a;
const fixture = compileSdkFixture(new URL("./fixtures/busy-stop.c", import.meta.url), [], { forkInstrument: true });
afterAll(() => fixture.cleanup());

it.concurrent.each([
  ["kill-stop", []],
  ["pty-stop", [CTRL_Z]],
  ["pty-interrupt", [CTRL_C]],
  // It computes on after the first, so it never stops. The second still ends it.
  ["pty-stop-interrupt", [CTRL_Z, CTRL_C]],
])("%s", async (mode, typed) => {
  let output = "", pid = 0;
  const decoder = new TextDecoder(), take = (_pid: number, data: Uint8Array) => { output += decoder.decode(data); };
  const host = new NodeComputer({ onStdout: take, onStderr: take }, { onPtyOutput: take });
  await host.start({ from: "host" });
  const keys = [...typed];
  const unsubscribe = internals(host).subscribeSyscalls(({ pid: caller, nr, args }) => {
    if (caller !== pid || nr !== ABI_SYSCALLS.Wait4 || Number(args[2]) !== WAIT_WUNTRACED) return;
    for (const key of keys.splice(0)) host.ptyWrite(pid, new Uint8Array([key]));
  });
  try {
    const program = Uint8Array.from(readFileSync(fixture.programPath)).buffer;
    const started = await host.spawn(program, ["busy-stop", mode], { pty: typed.length > 0 });
    pid = started.pid;
    expect(await started.exit, output).toBe(0);
    expect(output).toContain(`busy-stop: PASS ${mode}`);
  } finally {
    unsubscribe();
    await host.destroy();
  }
}, 20_000);
