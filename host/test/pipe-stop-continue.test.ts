import { readFileSync } from "node:fs";
import { expect, it } from "vitest";
import { ABI_SYSCALLS, WAIT_WUNTRACED } from "../src/generated/abi";
import { NodeKernelHost, internals } from "../src/node-kernel-host";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

const fixture = compileSdkFixture(
  new URL("./fixtures/pipe-stop-continue.c", import.meta.url),
  [],
  { forkInstrument: true },
);

it.each([
  "kill-stop", "kill-tstp", "kill-write", "kill-poll", "kill-socket",
  "pty-susp", "pty-write", "pty-tty",
])("%s lets the blocked call finish", async (mode) => {
  let output = "";
  let stderr = "";
  let pid = 0;
  let suspended = false;
  let resumed = false;
  const pty = mode.startsWith("pty-");
  const decoder = new TextDecoder();
  const host = new NodeKernelHost({
    onStdout: (_pid, data) => { output += decoder.decode(data); },
    onStderr: (_pid, data) => { stderr += decoder.decode(data); },
  }, {
    onPtyOutput: (_pid, data) => {
      output += decoder.decode(data);
      if (mode === "pty-tty" && !resumed && output.includes("RESUME")) {
        resumed = true;
        host.ptyWrite(pid, new Uint8Array([0x41, 0x0a]));
      }
    },
  });
  await host.start({ from: "host" });
  const unsubscribe = pty ? internals(host).subscribeSyscalls(({ pid: caller, nr, args }) => {
    // Ctrl-Z must wake a parent already parked in waitpid, even if the
    // child's terminal read has no data.
    if (!suspended && caller === pid && nr === ABI_SYSCALLS.Wait4 && Number(args[2]) === WAIT_WUNTRACED) {
      suspended = true;
      host.ptyWrite(pid, new Uint8Array([0x1a]));
    }
  }) : undefined;

  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    const bytes = readFileSync(fixture.programPath);
    const program = bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer;
    const exit = host.spawn(program, ["pipe-stop-continue", mode], { pty }).then((started) => {
      pid = started.pid;
      return started.exit;
    });
    const timeout = new Promise<never>((_resolve, reject) => {
      timer = setTimeout(() => reject(new Error(`fixture timed out\n${output}\n${stderr}`)), 20_000);
    });
    const exitCode = await Promise.race([exit, timeout]);
    expect(exitCode, `${output}\n${stderr}`).toBe(0);
    expect(output).toContain(`pipe-stop-continue: PASS ${mode}`);
    if (pty) expect(suspended).toBe(true);
  } finally {
    clearTimeout(timer);
    unsubscribe?.();
    await host.destroy();
  }
}, 60_000);
