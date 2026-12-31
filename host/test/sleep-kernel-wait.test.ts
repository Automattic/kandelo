import { beforeAll, describe, expect, it } from "vitest";
import { existsSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { resolveBinary } from "../src/shared/binary-resolver";
import { ABI_SYSCALLS } from "../src/generated/abi";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { runCentralizedProgram } from "./centralized-test-helper";

/**
 * Wait for facts that callbacks bring about. They call `changed`. The limit is
 * that of the test: how long Bash takes says nothing about the kernel.
 */
function factWaiter(testEnds: AbortSignal) {
  let changed: () => void = () => {};
  return {
    changed: () => changed(),
    async when(fact: () => boolean): Promise<void> {
      while (!fact()) {
        testEnds.throwIfAborted();
        await new Promise<void>((resolve) => {
          changed = resolve;
          testEnds.addEventListener("abort", () => resolve(), { once: true });
        });
      }
    },
  };
}

/**
 * A sleep is a kernel park with a deadline.
 *
 * `nanosleep`, `clock_nanosleep` and `usleep` park the caller in the Rust
 * kernel (`crates/runtime-core/src/wait_park.rs`); the deadline, a caught
 * signal (with the `rem` write POSIX requires), and `pthread_cancel` are
 * kernel decisions the host only publishes. The native host runs the
 * signal-free cases from the same source
 * (`crates/host-native/fixtures/native_sleep.c`).
 */
const __dirname = dirname(fileURLToPath(import.meta.url));
const binary = join(__dirname, "../../examples/sleep-kernel-wait.wasm");

describe.skipIf(!existsSync(binary))("kernel-owned sleeps", () => {
  it("answers every way a sleep can end", async () => {
    const { exitCode, stdout, stderr } = await runCentralizedProgram({
      programPath: binary,
      argv: ["sleep-kernel-wait"],
      timeout: 30_000,
    });
    for (const name of [
      "duration",
      "zero",
      "invalid",
      "absolute",
      "usleep",
      "threads",
      "cancel",
      "signal-rem",
      "sleep-left",
      "signal-absolute",
      "blocked-signal",
    ]) {
      expect(stdout, stderr).toContain(`ok ${name}\n`);
    }
    expect(stdout).toContain("PASS");
    expect(exitCode).toBe(0);
  }, 40_000);
});

describe("PTY signals versus kernel-owned sleeps", () => {
  // Resolving the programs and composing the image take seconds under load;
  // keep them outside the timed interactive session.
  let rootfsImage: Uint8Array;
  beforeAll(async () => {
    const image = KandeloImageFs.create();
    image.mkdir("/bin", 0o755);
    image.mkdir("/tmp", 0o1777);
    image.writeFile("/bin/bash", readFileSync(resolveBinary("programs/bash/bash.wasm")), 0o755);
    image.writeFile("/bin/sleep", readFileSync(resolveBinary("programs/coreutils/coreutils.wasm")), 0o755);
    rootfsImage = await image.saveImage();
  }, 120_000);

  it("runs external commands after repeated Ctrl-C at the Bash prompt", async ({ signal }) => {
    const { changed, when } = factWaiter(signal);
    let output = "";
    const diagnostics: string[] = [];
    const host = new NodeComputer({
      onHostDiagnostic: (event) => diagnostics.push(event.message),
    }, {
      onPtyOutput: (_pid, data) => { output += new TextDecoder().decode(data); changed(); },
    });
    await host.start({ from: rootfsImage });
    try {
      const shell = await host.spawn("/bin/bash", ["bash", "--noprofile", "--norc", "-i"], {
        pty: true,
        env: ["PATH=/bin", "HOME=/", "PS1=RECOVERY_PROMPT> ", "TERM=dumb"],
      });
      await when(() => output.includes("RECOVERY_PROMPT> "));
      for (let attempt = 0; attempt < 3; attempt++) {
        output = "";
        host.ptyWrite(shell.pid, new Uint8Array([3]));
        await when(() => output.includes("RECOVERY_PROMPT> "));
        output = "";
        host.ptyWrite(shell.pid, new TextEncoder().encode(`sleep 0; printf 'RECOVERED_%s:%s\\n' ${attempt} "$?"\n`));
        await when(() => output.includes(`RECOVERED_${attempt}:0`));
        await when(() => output.includes("RECOVERY_PROMPT> "));
      }
      host.ptyWrite(shell.pid, new TextEncoder().encode("exit\n"));
      await shell.exit;
      expect(diagnostics).toEqual([]);
    } finally {
      await host.destroy();
    }
  }, 60_000);

  it("interrupts a foreground sleep and returns status 130 to the interactive shell", async ({ signal }) => {
    const { changed, when } = factWaiter(signal);
    let output = "";
    let sleepingPid: number | undefined;
    const exits = new Map<number, number | undefined>();
    const diagnostics: string[] = [];
    const host = new NodeComputer({
      onHostDiagnostic: (event) => diagnostics.push(event.message),
    }, {
      onPtyOutput: (_pid, data) => { output += new TextDecoder().decode(data); changed(); },
      onProcessEvent: (event) => {
        if (event.kind === "exit") exits.set(event.pid, event.exitStatus);
        changed();
      },
    });
    await host.start({ from: rootfsImage });
    const unsubscribe = internals(host).subscribeSyscalls((event) => {
      if (event.nr === ABI_SYSCALLS.Nanosleep || event.nr === ABI_SYSCALLS.ClockNanosleep) {
        sleepingPid = event.pid;
      }
      changed();
    });
    try {
      const shell = await host.spawn("/bin/bash", ["bash", "--noprofile", "--norc", "-i"], {
        pty: true,
        env: ["PATH=/bin", "HOME=/", "PS1=INTERRUPT_PROMPT> ", "TERM=dumb"],
      });
      await when(() => output.includes("INTERRUPT_PROMPT> "));
      output = "";
      host.ptyWrite(shell.pid, new TextEncoder().encode("sleep 600\n"));
      // Observe the syscall the kernel parked, not an arbitrary launch delay.
      await when(() => sleepingPid !== undefined);
      host.ptyWrite(shell.pid, new Uint8Array([3]));
      await when(() => output.includes("INTERRUPT_PROMPT> "));
      await when(() => exits.has(sleepingPid!));
      expect(exits.get(sleepingPid!)).toBe(130);
      output = "";
      host.ptyWrite(shell.pid, new TextEncoder().encode("printf 'INTERRUPT_%s:%s\\n' STATUS \"$?\"\n"));
      await when(() => output.includes("INTERRUPT_STATUS:130"));
      host.ptyWrite(shell.pid, new TextEncoder().encode("sleep 0; printf 'AFTER_INTERRUPT_%s:%s\\n' RECOVERED \"$?\"\n"));
      await when(() => output.includes("AFTER_INTERRUPT_RECOVERED:0"));
      host.ptyWrite(shell.pid, new TextEncoder().encode("exit\n"));
      await shell.exit;
      expect(diagnostics).toEqual([]);
    } finally {
      unsubscribe();
      await host.destroy();
    }
  }, 60_000);

  it("stops a foreground sleep with Ctrl-Z, then resumes it with fg or ends it with kill", async ({ signal }) => {
    const { changed, when } = factWaiter(signal);
    const SIGCONT = 18;
    let output = "";
    let sleepingPid: number | undefined;
    let shellPid: number | undefined;
    let shellSentSigcont = false;
    const exits = new Map<number, number | undefined>();
    const diagnostics: string[] = [];
    const host = new NodeComputer({
      onHostDiagnostic: (event) => diagnostics.push(event.message),
    }, {
      onPtyOutput: (_pid, data) => { output += new TextDecoder().decode(data); changed(); },
      onProcessEvent: (event) => {
        if (event.kind === "exit") exits.set(event.pid, event.exitStatus);
        changed();
      },
    });
    await host.start({ from: rootfsImage });
    const unsubscribe = internals(host).subscribeSyscalls((event) => {
      if (event.nr === ABI_SYSCALLS.Nanosleep || event.nr === ABI_SYSCALLS.ClockNanosleep) {
        sleepingPid = event.pid;
      }
      if (event.pid === shellPid && event.nr === ABI_SYSCALLS.Kill && Number(event.args[1]) === SIGCONT) {
        shellSentSigcont = true;
      }
      changed();
    });
    const suspendParkedSleep = async () => {
      output = "";
      sleepingPid = undefined;
      host.ptyWrite(shellPid!, new TextEncoder().encode("sleep 600\n"));
      await when(() => sleepingPid !== undefined);
      host.ptyWrite(shellPid!, new Uint8Array([0x1a]));
      // Job control reports the stop and the shell prompts again, long before
      // the sleep's deadline.
      await when(() => /Stopped[\s\S]*SUSPEND_PROMPT> /.test(output));
      expect(exits.has(sleepingPid!)).toBe(false);
      return sleepingPid!;
    };
    try {
      const shell = await host.spawn("/bin/bash", ["bash", "--noprofile", "--norc", "-i"], {
        pty: true,
        env: ["PATH=/bin", "HOME=/", "PS1=SUSPEND_PROMPT> ", "TERM=dumb"],
      });
      shellPid = shell.pid;
      await when(() => output.includes("SUSPEND_PROMPT> "));

      // fg continues the stopped sleep in the foreground: once the shell
      // has sent SIGCONT, Ctrl-C reaches the sleep and ends it.
      const resumed = await suspendParkedSleep();
      output = "";
      shellSentSigcont = false;
      host.ptyWrite(shell.pid, new TextEncoder().encode("fg\n"));
      await when(() => shellSentSigcont);
      host.ptyWrite(shell.pid, new Uint8Array([3]));
      await when(() => output.includes("SUSPEND_PROMPT> "));
      await when(() => exits.has(resumed));
      expect(exits.get(resumed)).toBe(130);

      // kill %1 ends a stopped job: SIGTERM, then the SIGCONT that lets a
      // stopped process act on it.
      const killed = await suspendParkedSleep();
      output = "";
      host.ptyWrite(shell.pid, new TextEncoder().encode("kill %1; wait %1; printf 'SUSPEND_%s:%s\\n' STATUS \"$?\"\n"));
      await when(() => output.includes("SUSPEND_STATUS:143"));
      await when(() => exits.has(killed));
      expect(exits.get(killed)).toBe(143);

      host.ptyWrite(shell.pid, new TextEncoder().encode("exit\n"));
      await shell.exit;
      expect(diagnostics).toEqual([]);
    } finally {
      unsubscribe();
      await host.destroy();
    }
  }, 60_000);
});
