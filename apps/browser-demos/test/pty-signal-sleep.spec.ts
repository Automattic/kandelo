import { expect, test } from "../playwright-test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { resolveBinary } from "../../../host/src/binary-resolver";
import { ABI_SYSCALLS, CH_DATA_SIZE } from "../../../host/src/generated/abi";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

// The ordinary interactive shell and coreutils, in a small real filesystem.
// The public shell demo is also checked manually; this keeps the regression
// independent of its service tree, gallery and terminal presentation.
test("PTY Bash runs external commands after repeated Ctrl-C at its prompt", async ({ page, baseURL }) => {
  test.setTimeout(180_000);
  const image = KandeloImageFs.create();
  image.mkdir("/bin", 0o755);
  image.mkdir("/tmp", 0o1777);
  image.writeFile("/bin/bash", readFileSync(resolveBinary("programs/bash/bash.wasm")), 0o755);
  image.writeFile("/bin/sleep", readFileSync(resolveBinary("programs/coreutils/coreutils.wasm")), 0o755);
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const result = await page.evaluate(async ({ moduleUrl, imageBytes }) => {
    const { BrowserKernel } = await import(/* @vite-ignore */ moduleUrl);
    let output = "";
    const diagnostics: string[] = [];
    const kernel = new BrowserKernel({
      onHostDiagnostic: (event: { message: string }) => diagnostics.push(event.message),
    });
    const waitUntil = async (condition: () => boolean) => {
      const deadline = performance.now() + 60_000;
      while (!condition()) {
        if (performance.now() >= deadline) throw new Error(`PTY recovery timed out: ${output}`);
        await new Promise((done) => setTimeout(done, 10));
      }
    };
    try {
      await kernel.initFromImage({ vfsImage: new Uint8Array(imageBytes) });
      const shell = await kernel.spawnFromVfs("/bin/bash", ["bash", "--noprofile", "--norc", "-i"], {
        pty: true,
        env: ["PATH=/bin", "HOME=/", "PS1=RECOVERY_PROMPT> ", "TERM=dumb"],
      });
      kernel.onPtyOutput(shell.pid, (data: Uint8Array) => { output += new TextDecoder().decode(data); });
      await waitUntil(() => output.includes("RECOVERY_PROMPT> "));
      const transcripts: string[] = [];
      for (let attempt = 0; attempt < 3; attempt++) {
        output = "";
        if (attempt === 1) {
          kernel.ptyWrite(shell.pid, new TextEncoder().encode("discard_this_line"));
          await waitUntil(() => output.includes("discard_this_line"));
          output = "";
        }
        kernel.ptyWrite(shell.pid, new Uint8Array([3]));
        await waitUntil(() => output.includes("RECOVERY_PROMPT> "));
        output = "";
        kernel.ptyWrite(shell.pid, new TextEncoder().encode(`sleep 0; printf 'RECOVERED_%s:%s\\n' ${attempt} "$?"\n`));
        await waitUntil(() => output.includes(`RECOVERED_${attempt}:0`));
        await waitUntil(() => output.includes("RECOVERY_PROMPT> "));
        transcripts.push(output);
      }
      kernel.ptyWrite(shell.pid, new TextEncoder().encode("exit\n"));
      await shell.exit;
      return { transcripts, diagnostics };
    } finally {
      await kernel.destroy();
    }
  }, {
    moduleUrl: new URL(`/@fs/${resolve(import.meta.dirname, "../../../host/src/browser-kernel-host.ts")}`, baseURL).href,
    imageBytes: Array.from(await image.saveImage()),
  });
  for (let attempt = 0; attempt < 3; attempt++) {
    expect(result.transcripts[attempt]).toContain(`RECOVERED_${attempt}:0`);
  }
  expect(result.diagnostics).toEqual([]);
});

test("PTY Ctrl-C interrupts a foreground kernel sleep with status 130", async ({ page, baseURL }) => {
  // Booting bash can take tens of seconds on a loaded machine; only the
  // Ctrl-C response below is timed strictly.
  test.setTimeout(180_000);
  const image = KandeloImageFs.create();
  image.mkdir("/bin", 0o755);
  image.mkdir("/tmp", 0o1777);
  image.writeFile("/bin/bash", readFileSync(resolveBinary("programs/bash/bash.wasm")), 0o755);
  image.writeFile("/bin/sleep", readFileSync(resolveBinary("programs/coreutils/coreutils.wasm")), 0o755);
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const result = await page.evaluate(async ({ moduleUrl, imageBytes, sleepCalls }) => {
    const { BrowserKernel } = await import(/* @vite-ignore */ moduleUrl);
    let output = "";
    let sleepingPid: number | undefined;
    const exits = new Map<number, number | undefined>();
    const diagnostics: string[] = [];
    const kernel = new BrowserKernel({
      onProcessEvent: (event: { kind: string; pid: number; exitStatus?: number }) => {
        if (event.kind === "exit") exits.set(event.pid, event.exitStatus);
      },
      onHostDiagnostic: (event: { message: string }) => diagnostics.push(event.message),
    });
    const waitUntil = async (condition: () => boolean, timeout = 60_000) => {
      const deadline = performance.now() + timeout;
      while (!condition()) {
        if (performance.now() >= deadline) throw new Error(`PTY wait timed out: ${output}`);
        await new Promise((done) => setTimeout(done, 10));
      }
    };
    try {
      await kernel.initFromImage({ vfsImage: new Uint8Array(imageBytes) });
      const unsubscribe = kernel.subscribeSyscalls((event: { nr: number; pid: number }) => {
        if (sleepCalls.includes(event.nr)) sleepingPid = event.pid;
      });
      const shell = await kernel.spawnFromVfs("/bin/bash", ["bash", "--noprofile", "--norc", "-i"], {
        pty: true,
        env: ["PATH=/bin", "HOME=/", "PS1=INTERRUPT_PROMPT> ", "TERM=dumb"],
      });
      kernel.onPtyOutput(shell.pid, (data: Uint8Array) => { output += new TextDecoder().decode(data); });
      await waitUntil(() => output.includes("INTERRUPT_PROMPT> "));
      output = "";
      kernel.ptyWrite(shell.pid, new TextEncoder().encode("sleep 30\n"));
      // The trace arrives after dispatch, so this observes a parked sleep.
      await waitUntil(() => sleepingPid !== undefined);
      const interruptedPid = sleepingPid!;
      const started = performance.now();
      kernel.ptyWrite(shell.pid, new Uint8Array([3]));
      await waitUntil(() => output.includes("INTERRUPT_PROMPT> "), 1_000);
      const elapsedMs = performance.now() - started;
      await waitUntil(() => exits.get(sleepingPid!) === 130);
      output = "";
      kernel.ptyWrite(shell.pid, new TextEncoder().encode("printf 'INTERRUPT_%s:%s\\n' STATUS \"$?\"\n"));
      await waitUntil(() => output.includes("INTERRUPT_STATUS:130"));
      kernel.ptyWrite(shell.pid, new TextEncoder().encode("sleep 0; printf 'AFTER_INTERRUPT_%s:%s\\n' RECOVERED \"$?\"\n"));
      await waitUntil(() => output.includes("AFTER_INTERRUPT_RECOVERED:0"));
      const transcript = output;
      kernel.ptyWrite(shell.pid, new TextEncoder().encode("exit\n"));
      await shell.exit;
      unsubscribe();
      return { elapsedMs, exitStatus: exits.get(interruptedPid), transcript, diagnostics };
    } finally {
      await kernel.destroy();
    }
  }, {
    moduleUrl: new URL(`/@fs/${resolve(import.meta.dirname, "../../../host/src/browser-kernel-host.ts")}`, baseURL).href,
    imageBytes: Array.from(await image.saveImage()),
    sleepCalls: [ABI_SYSCALLS.Nanosleep, ABI_SYSCALLS.ClockNanosleep],
  });
  expect(result.elapsedMs).toBeLessThan(1_000);
  expect(result.exitStatus).toBe(130);
  expect(result.transcript).toContain("INTERRUPT_STATUS:130");
  expect(result.transcript).toContain("AFTER_INTERRUPT_RECOVERED:0");
  expect(result.diagnostics).toEqual([]);
});

test("PTY Ctrl-Z stops a foreground kernel sleep; fg resumes it and kill ends it", async ({ page, baseURL }) => {
  test.setTimeout(180_000);
  const image = KandeloImageFs.create();
  image.mkdir("/bin", 0o755);
  image.mkdir("/tmp", 0o1777);
  image.writeFile("/bin/bash", readFileSync(resolveBinary("programs/bash/bash.wasm")), 0o755);
  image.writeFile("/bin/sleep", readFileSync(resolveBinary("programs/coreutils/coreutils.wasm")), 0o755);
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const result = await page.evaluate(async ({ moduleUrl, imageBytes, sleepCalls, killCall }) => {
    const { BrowserKernel } = await import(/* @vite-ignore */ moduleUrl);
    const SIGCONT = 18;
    let output = "";
    let sleepingPid: number | undefined;
    let shellPid: number | undefined;
    let shellSentSigcont = false;
    const exits = new Map<number, number | undefined>();
    const diagnostics: string[] = [];
    const kernel = new BrowserKernel({
      onProcessEvent: (event: { kind: string; pid: number; exitStatus?: number }) => {
        if (event.kind === "exit") exits.set(event.pid, event.exitStatus);
      },
      onHostDiagnostic: (event: { message: string }) => diagnostics.push(event.message),
    });
    const waitUntil = async (condition: () => boolean, timeout = 60_000) => {
      const deadline = performance.now() + timeout;
      while (!condition()) {
        if (performance.now() >= deadline) throw new Error(`PTY wait timed out: ${output}`);
        await new Promise((done) => setTimeout(done, 10));
      }
    };
    const write = (text: string | number) => kernel.ptyWrite(
      shellPid!,
      typeof text === "number" ? new Uint8Array([text]) : new TextEncoder().encode(text),
    );
    const suspendParkedSleep = async () => {
      output = "";
      sleepingPid = undefined;
      write("sleep 30\n");
      await waitUntil(() => sleepingPid !== undefined);
      const started = performance.now();
      write(0x1a);
      await waitUntil(() => /Stopped[\s\S]*SUSPEND_PROMPT> /.test(output), 1_000);
      return { pid: sleepingPid!, elapsedMs: performance.now() - started, exitedWhileStopped: exits.has(sleepingPid!) };
    };
    try {
      await kernel.initFromImage({ vfsImage: new Uint8Array(imageBytes) });
      const unsubscribe = kernel.subscribeSyscalls((event: { nr: number; pid: number; args: unknown[] }) => {
        if (sleepCalls.includes(event.nr)) sleepingPid = event.pid;
        if (event.pid === shellPid && event.nr === killCall && Number(event.args[1]) === SIGCONT) {
          shellSentSigcont = true;
        }
      });
      const shell = await kernel.spawnFromVfs("/bin/bash", ["bash", "--noprofile", "--norc", "-i"], {
        pty: true,
        env: ["PATH=/bin", "HOME=/", "PS1=SUSPEND_PROMPT> ", "TERM=dumb"],
      });
      shellPid = shell.pid;
      kernel.onPtyOutput(shell.pid, (data: Uint8Array) => { output += new TextDecoder().decode(data); });
      await waitUntil(() => output.includes("SUSPEND_PROMPT> "));

      // fg continues the stopped sleep in the foreground: once the shell
      // has sent SIGCONT, Ctrl-C reaches the sleep and ends it.
      const resumed = await suspendParkedSleep();
      output = "";
      shellSentSigcont = false;
      write("fg\n");
      await waitUntil(() => shellSentSigcont);
      const interrupted = performance.now();
      write(3);
      await waitUntil(() => output.includes("SUSPEND_PROMPT> "), 1_000);
      const interruptMs = performance.now() - interrupted;
      await waitUntil(() => exits.get(resumed.pid) === 130);

      // kill %1 ends a stopped job: SIGTERM, then the SIGCONT that lets a
      // stopped process act on it.
      const killed = await suspendParkedSleep();
      output = "";
      write("kill %1; wait %1; printf 'SUSPEND_%s:%s\\n' STATUS \"$?\"\n");
      await waitUntil(() => output.includes("SUSPEND_STATUS:143"));
      await waitUntil(() => exits.get(killed.pid) === 143);

      write("exit\n");
      await shell.exit;
      unsubscribe();
      return { resumed, killed, interruptMs, diagnostics };
    } finally {
      await kernel.destroy();
    }
  }, {
    moduleUrl: new URL(`/@fs/${resolve(import.meta.dirname, "../../../host/src/browser-kernel-host.ts")}`, baseURL).href,
    imageBytes: Array.from(await image.saveImage()),
    sleepCalls: [ABI_SYSCALLS.Nanosleep, ABI_SYSCALLS.ClockNanosleep],
    killCall: ABI_SYSCALLS.Kill,
  });
  for (const stop of [result.resumed, result.killed]) {
    expect(stop.elapsedMs).toBeLessThan(1_000);
    expect(stop.exitedWhileStopped).toBe(false);
  }
  expect(result.interruptMs).toBeLessThan(1_000);
  expect(result.diagnostics).toEqual([]);
});

test("PTY Ctrl-Z and fg leave a blocked pipe read inside cat", async ({ page, baseURL }) => {
  test.setTimeout(180_000);
  const image = KandeloImageFs.create();
  image.mkdir("/bin", 0o755);
  image.mkdir("/tmp", 0o1777);
  const coreutils = readFileSync(resolveBinary("programs/coreutils/coreutils.wasm"));
  image.writeFile("/bin/bash", readFileSync(resolveBinary("programs/bash/bash.wasm")), 0o755);
  image.writeFile("/bin/sleep", coreutils, 0o755);
  image.writeFile("/bin/cat", coreutils, 0o755);
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const result = await page.evaluate(async ({ moduleUrl, imageBytes, sleepCalls, readCall, channelDataSize }) => {
    const { BrowserKernel } = await import(/* @vite-ignore */ moduleUrl);
    let output = "";
    let transcript = "";
    let sleepingPid: number | undefined;
    let catPid: number | undefined;
    const exits: Array<{ pid: number; exitStatus?: number }> = [];
    const diagnostics: string[] = [];
    const kernel = new BrowserKernel({
      onProcessEvent: (event: { kind: string; pid: number; exitStatus?: number }) => {
        if (event.kind === "exit") exits.push(event);
      },
      onHostDiagnostic: (event: { message: string }) => diagnostics.push(event.message),
    });
    const waitUntil = async (condition: () => boolean, timeout = 20_000) => {
      const deadline = performance.now() + timeout;
      while (!condition()) {
        if (performance.now() >= deadline) throw new Error(`PTY pipe wait timed out: ${transcript}`);
        await new Promise((done) => setTimeout(done, 10));
      }
    };
    const write = (text: string | number) => kernel.ptyWrite(
      shellPid,
      typeof text === "number" ? new Uint8Array([text]) : new TextEncoder().encode(text),
    );
    let shellPid = 0;
    try {
      await kernel.initFromImage({ vfsImage: new Uint8Array(imageBytes) });
      const unsubscribe = kernel.subscribeSyscalls((event: { nr: number; pid: number; args: unknown[] }) => {
        if (event.pid === shellPid) return;
        if (sleepCalls.includes(event.nr)) sleepingPid = event.pid;
        if (event.nr === readCall && Number(event.args[0]) === 0 && Number(event.args[2]) > channelDataSize) {
          catPid = event.pid;
        }
      });
      const shell = await kernel.spawnFromVfs("/bin/bash", ["bash", "--noprofile", "--norc", "-i"], {
        pty: true,
        env: ["PATH=/bin", "HOME=/", "PS1=PIPE_PROMPT> ", "TERM=dumb"],
      });
      shellPid = shell.pid;
      kernel.onPtyOutput(shell.pid, (data: Uint8Array) => {
        const text = new TextDecoder().decode(data);
        output += text;
        transcript += text;
      });
      await waitUntil(() => output.includes("PIPE_PROMPT> "));
      output = "";
      write("/bin/sleep 4 | /bin/cat\n");
      await waitUntil(() => sleepingPid !== undefined && catPid !== undefined);
      write(0x1a);
      await waitUntil(() => /Stopped[\s\S]*PIPE_PROMPT> /.test(output));
      const exitedBeforeContinue = exits.some(({ pid }) => pid === sleepingPid || pid === catPid);
      output = "";
      write("fg\n");
      await waitUntil(() => output.includes("PIPE_PROMPT> "), 15_000);
      output = "";
      write("printf 'PIPE_%s:%s\\n' STATUS \"$?\"\n");
      await waitUntil(() => /PIPE_STATUS:\d+/.test(output));
      await waitUntil(() => exits.some(({ pid }) => pid === catPid));
      write("exit\n");
      await shell.exit;
      unsubscribe();
      const sleepExit = exits.findIndex(({ pid }) => pid === sleepingPid);
      const catExit = exits.findIndex(({ pid }) => pid === catPid);
      return {
        transcript,
        status: output,
        exitedBeforeContinue,
        catExitedAfterSleep: sleepExit >= 0 && catExit > sleepExit,
        catStatus: exits[catExit]?.exitStatus,
        diagnostics,
      };
    } finally {
      await kernel.destroy();
    }
  }, {
    moduleUrl: new URL(`/@fs/${resolve(import.meta.dirname, "../../../host/src/browser-kernel-host.ts")}`, baseURL).href,
    imageBytes: Array.from(await image.saveImage()),
    sleepCalls: [ABI_SYSCALLS.Nanosleep, ABI_SYSCALLS.ClockNanosleep],
    readCall: ABI_SYSCALLS.Read,
    channelDataSize: CH_DATA_SIZE,
  });
  expect(result.transcript, result.transcript).toContain("Stopped");
  expect(result.transcript, result.transcript).not.toContain("Resource busy");
  expect(result.status, result.transcript).toContain("PIPE_STATUS:0");
  expect(result.exitedBeforeContinue, result.transcript).toBe(false);
  expect(result.catExitedAfterSleep, result.transcript).toBe(true);
  expect(result.catStatus, result.transcript).toBe(0);
  expect(result.diagnostics).toEqual([]);
});
