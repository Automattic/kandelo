/**
 * A blocked pipe read must continue after stop and continue. POSIX gives
 * read() no EBUSY on a pipe: after the writer closes, the reader sees EOF.
 */
import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { ABI_SYSCALLS, WAIT_WUNTRACED } from "../src/generated/abi";
import { NodeKernelHost } from "../src/node-kernel-host";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

const fixture = compileSdkFixture(
  new URL("./fixtures/pipe-stop-continue.c", import.meta.url),
  [],
  { forkInstrument: true },
);

function programBytes(): ArrayBuffer {
  const bytes = readFileSync(fixture.programPath);
  return bytes.buffer.slice(
    bytes.byteOffset,
    bytes.byteOffset + bytes.byteLength,
  ) as ArrayBuffer;
}

describe("blocked pipe read across stop and continue", () => {
  it.each(["kill-stop", "kill-tstp", "kill-write", "kill-poll", "kill-socket"] as const)(
    "%s lets the blocked call finish",
    async (mode) => {
      const result = await runCentralizedProgram({
        programPath: fixture.programPath,
        argv: ["pipe-stop-continue", mode],
        timeout: 20_000,
        useDefaultRootfs: false,
      });
      const diagnostic = `${result.stdout}\n${result.stderr}`;
      expect(result.exitCode, diagnostic).toBe(0);
      expect(result.stdout, diagnostic).toContain(`pipe-stop-continue: PASS ${mode}`);
    },
    60_000,
  );

  it.each(["pty-susp", "pty-write", "pty-tty"] as const)(
    "%s does not fail the foreground blocked call",
    async (mode) => {
      let output = "";
      let stderr = "";
      let pid = 0;
      let waitingForStop = false;
      let suspended = false;
      let resumed = false;
      const suspendWhenReady = () => {
        // The stop must wake an already parked parent, including when the
        // terminal reader's host retry still has no data after Ctrl-Z.
        if (!suspended && waitingForStop && output.includes("READY")) {
          suspended = true;
          host.ptyWrite(pid, new Uint8Array([0x1a]));
        }
      };
      const host = new NodeKernelHost({
        maxWorkers: 4,
        onPtyOutput: (_pid, data) => {
          output += new TextDecoder().decode(data);
          suspendWhenReady();
          if (mode === "pty-tty" && !resumed && output.includes("RESUME")) {
            resumed = true;
            host.ptyWrite(pid, new Uint8Array([0x41, 0x0a]));
          }
        },
        onStderr: (_pid, data) => {
          stderr += new TextDecoder().decode(data);
        },
      });
      await host.init();
      const unsubscribe = host.subscribeSyscalls((event) => {
        if (
          event.pid === pid
          && event.nr === ABI_SYSCALLS.Wait4
          && Number(event.args[2]) === WAIT_WUNTRACED
        ) {
          waitingForStop = true;
          suspendWhenReady();
        }
      });
      let timeout: ReturnType<typeof setTimeout> | undefined;
      try {
        const exitCode = await Promise.race([
          host.spawn(programBytes(), ["pipe-stop-continue", mode], {
            pty: true,
            onStarted: (started) => {
              pid = started;
            },
          }),
          new Promise<never>((_resolve, reject) => {
            timeout = setTimeout(
              () => reject(new Error(`pty fixture timed out; output=${output}; stderr=${stderr}`)),
              20_000,
            );
          }),
        ]);
        const diagnostic = `${output}\n${stderr}`;
        expect(suspended, diagnostic).toBe(true);
        expect(exitCode, diagnostic).toBe(0);
        expect(output, diagnostic).toContain(`pipe-stop-continue: PASS ${mode}`);
      } finally {
        if (timeout !== undefined) clearTimeout(timeout);
        unsubscribe();
        await host.destroy().catch(() => {});
      }
    },
    60_000,
  );
});
