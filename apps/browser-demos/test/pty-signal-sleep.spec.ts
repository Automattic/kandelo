import { expect, test } from "../playwright-test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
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
    const { BrowserComputer } = await import(/* @vite-ignore */ moduleUrl);
    let output = "";
    const diagnostics: string[] = [];
    const kernel = new BrowserComputer({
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
      await kernel.start({ from: new Uint8Array(imageBytes) });
      const shell = await kernel.spawn("/bin/bash", ["bash", "--noprofile", "--norc", "-i"], {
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
    moduleUrl: new URL(`/@fs/${resolve(import.meta.dirname, "../../../host/src/owner/browser/computer.ts")}`, baseURL).href,
    imageBytes: Array.from(await image.saveImage()),
  });
  for (let attempt = 0; attempt < 3; attempt++) {
    expect(result.transcripts[attempt]).toContain(`RECOVERED_${attempt}:0`);
  }
  expect(result.diagnostics).toEqual([]);
});

// host/test/close-terminal.test.ts has more of it, on Node.
test("closing a terminal ends its shell and the shell's jobs, but not a disowned one", async ({ page, baseURL }) => {
  test.setTimeout(180_000);
  const image = KandeloImageFs.create();
  image.mkdir("/bin", 0o755);
  image.mkdir("/tmp", 0o1777);
  image.writeFile("/bin/bash", readFileSync(resolveBinary("programs/bash/bash.wasm")), 0o755);
  image.writeFile("/bin/sleep", readFileSync(resolveBinary("programs/coreutils/coreutils.wasm")), 0o755);
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const result = await page.evaluate(async ({ moduleUrl, imageBytes }) => {
    const { BrowserComputer, internals } = await import(/* @vite-ignore */ moduleUrl);
    const diagnostics: string[] = [];
    const kernel = new BrowserComputer({
      onHostDiagnostic: (event: { message: string }) => diagnostics.push(event.message),
    });
    const sleeps = async (wanted: string) => {
      const deadline = performance.now() + 60_000;
      for (;;) {
        const processes: { cmdline: string }[] = await internals(kernel).enumProcs();
        const now = processes.flatMap(({ cmdline }) => /^sleep (\d+)/.exec(cmdline)?.[1] ?? []).sort().join();
        if (now === wanted) return now;
        if (performance.now() >= deadline) throw new Error(`These sleep: ${now}, not ${wanted}`);
        await new Promise((done) => setTimeout(done, 10));
      }
    };
    try {
      await kernel.start({ from: new Uint8Array(imageBytes) });
      const shell = await kernel.spawn("/bin/bash", ["bash", "--noprofile", "--norc", "-i"], {
        pty: true,
        env: ["PATH=/bin", "HOME=/", "PS1=> ", "TERM=dumb"],
      });
      kernel.ptyWrite(shell.pid, new TextEncoder().encode("sleep 1001 &\nsleep 1002 & disown\nsleep 1003\n"));
      await sleeps("1001,1002,1003");
      kernel.ptyClose(shell.pid);
      return { status: await shell.exit, left: await sleeps("1002"), diagnostics };
    } finally {
      await kernel.destroy();
    }
  }, {
    moduleUrl: new URL(`/@fs/${resolve(import.meta.dirname, "../../../host/src/owner/browser/computer.ts")}`, baseURL).href,
    imageBytes: Array.from(await image.saveImage()),
  });
  expect(result).toEqual({ status: 129, left: "1002", diagnostics: [] });
});

test("PTY Ctrl-C interrupts a foreground kernel sleep with status 130", async ({ page, baseURL }) => {
  // Booting bash can take tens of seconds on a busy host system; only the
  // Ctrl-C response below is timed strictly.
  test.setTimeout(180_000);
  const image = KandeloImageFs.create();
  image.mkdir("/bin", 0o755);
  image.mkdir("/tmp", 0o1777);
  image.writeFile("/bin/bash", readFileSync(resolveBinary("programs/bash/bash.wasm")), 0o755);
  image.writeFile("/bin/sleep", readFileSync(resolveBinary("programs/coreutils/coreutils.wasm")), 0o755);
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const result = await page.evaluate(async ({ moduleUrl, imageBytes, sleepCalls }) => {
    const { BrowserComputer, internals } = await import(/* @vite-ignore */ moduleUrl);
    let output = "";
    let sleepingPid: number | undefined;
    const exits = new Map<number, number | undefined>();
    const diagnostics: string[] = [];
    const kernel = new BrowserComputer({
      onHostDiagnostic: (event: { message: string }) => diagnostics.push(event.message),
    }, {
      onProcessEvent: (event: { kind: string; pid: number; exitStatus?: number }) => {
        if (event.kind === "exit") exits.set(event.pid, event.exitStatus);
      },
    });
    const waitUntil = async (condition: () => boolean, timeout = 60_000) => {
      const deadline = performance.now() + timeout;
      while (!condition()) {
        if (performance.now() >= deadline) throw new Error(`PTY wait timed out: ${output}`);
        await new Promise((done) => setTimeout(done, 10));
      }
    };
    try {
      await kernel.start({ from: new Uint8Array(imageBytes) });
      const unsubscribe = internals(kernel).subscribeSyscalls((event: { nr: number; pid: number }) => {
        if (sleepCalls.includes(event.nr)) sleepingPid = event.pid;
      });
      const shell = await kernel.spawn("/bin/bash", ["bash", "--noprofile", "--norc", "-i"], {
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
    moduleUrl: new URL(`/@fs/${resolve(import.meta.dirname, "../../../host/src/owner/browser/computer.ts")}`, baseURL).href,
    imageBytes: Array.from(await image.saveImage()),
    sleepCalls: [ABI_SYSCALLS.Nanosleep, ABI_SYSCALLS.ClockNanosleep],
  });
  expect(result.elapsedMs).toBeLessThan(1_000);
  expect(result.exitStatus).toBe(130);
  expect(result.transcript).toContain("INTERRUPT_STATUS:130");
  expect(result.transcript).toContain("AFTER_INTERRUPT_RECOVERED:0");
  expect(result.diagnostics).toEqual([]);
});

for (const [pipeline, title] of [
  [false, "PTY Ctrl-Z stops a foreground kernel sleep; fg resumes it and kill ends it"],
  [true, "PTY Ctrl-Z and fg leave a blocked pipe read inside cat"],
] as const) {
  test(title, async ({ page, baseURL }) => {
    test.setTimeout(180_000);
    const image = KandeloImageFs.create();
    image.mkdir("/bin", 0o755);
    image.mkdir("/tmp", 0o1777);
    image.writeFile("/bin/bash", readFileSync(resolveBinary("programs/bash/bash.wasm")), 0o755);
    const coreutils = readFileSync(resolveBinary("programs/coreutils/coreutils.wasm"));
    image.writeFile("/bin/sleep", coreutils, 0o755);
    if (pipeline) image.writeFile("/bin/cat", coreutils, 0o755);

    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const result = await page.evaluate(async ({ moduleUrl, imageBytes, calls, channelDataSize, pipeline }) => {
      const { BrowserComputer, internals } = await import(/* @vite-ignore */ moduleUrl);
      const SIGCONT = 18;
      const prompt = "SUSPEND_PROMPT> ";
      let output = "";
      let sleepPid: number | undefined;
      let catPid: number | undefined;
      let shellPid: number;
      let continued = false;
      const exits = new Map<number, number | undefined>();
      const diagnostics: string[] = [];
      const kernel = new BrowserComputer({
        onHostDiagnostic: (event: { message: string }) => diagnostics.push(event.message),
      }, {
        onProcessEvent: (event: { kind: string; pid: number; exitStatus?: number }) => {
          if (event.kind === "exit") exits.set(event.pid, event.exitStatus);
        },
      });
      const waitUntil = async (condition: () => boolean, timeout = 60_000) => {
        const deadline = performance.now() + timeout;
        while (!condition()) {
          if (performance.now() >= deadline) throw new Error("PTY wait timed out: " + output);
          await new Promise((done) => setTimeout(done, 10));
        }
      };
      const write = (input: string | number) => kernel.ptyWrite(
        shellPid,
        typeof input === "number" ? new Uint8Array([input]) : new TextEncoder().encode(input),
      );
      const suspend = async (command: string) => {
        output = "";
        sleepPid = undefined;
        write(command + "\n");
        await waitUntil(() => sleepPid !== undefined && (!pipeline || catPid !== undefined));
        const start = performance.now();
        write(0x1a);
        await waitUntil(() => /Stopped[\s\S]*SUSPEND_PROMPT> /.test(output), 1_000);
        return {
          pid: sleepPid!,
          elapsedMs: performance.now() - start,
          exitedWhileStopped: exits.has(sleepPid!) || (catPid !== undefined && exits.has(catPid)),
        };
      };
      try {
        await kernel.start({ from: new Uint8Array(imageBytes) });
        const unsubscribe = internals(kernel).subscribeSyscalls(({ nr, pid, args }: { nr: number; pid: number; args: unknown[] }) => {
          if (pid === shellPid) {
            if (nr === calls.kill && Number(args[1]) === SIGCONT) continued = true;
          } else if (calls.sleep.includes(nr)) {
            sleepPid = pid;
          } else if (pipeline && nr === calls.read && Number(args[0]) === 0 && Number(args[2]) > channelDataSize) {
            catPid = pid;
          }
        });
        const shell = await kernel.spawn("/bin/bash", ["bash", "--noprofile", "--norc", "-i"], {
          pty: true,
          env: ["PATH=/bin", "HOME=/", "PS1=" + prompt, "TERM=dumb"],
        });
        shellPid = shell.pid;
        kernel.onPtyOutput(shell.pid, (data: Uint8Array) => { output += new TextDecoder().decode(data); });
        await waitUntil(() => output.includes(prompt));

        const resumed = await suspend(pipeline ? "/bin/sleep 4 | /bin/cat" : "sleep 30");
        output = "";
        continued = false;
        write("fg\n");
        await waitUntil(() => continued);
        let killed: typeof resumed | undefined;
        let interruptMs: number | undefined;
        if (pipeline) {
          await waitUntil(() => output.includes(prompt) && exits.has(catPid!));
          write("printf 'PIPE_%s:%s\\n' STATUS \"$?\"\n");
          await waitUntil(() => /PIPE_STATUS:\d+/.test(output));
        } else {
          const start = performance.now();
          write(3);
          await waitUntil(() => output.includes(prompt), 1_000);
          interruptMs = performance.now() - start;
          await waitUntil(() => exits.get(resumed.pid) === 130);

          killed = await suspend("sleep 30");
          output = "";
          write("kill %1; wait %1; printf 'SUSPEND_%s:%s\\n' STATUS \"$?\"\n");
          await waitUntil(() => output.includes("SUSPEND_STATUS:143"));
          await waitUntil(() => exits.get(killed!.pid) === 143);
        }

        write("exit\n");
        await shell.exit;
        unsubscribe();
        return { resumed, killed, interruptMs, output, catPid, exits: Array.from(exits), diagnostics };
      } finally {
        await kernel.destroy();
      }
    }, {
      moduleUrl: new URL("/@fs/" + resolve(import.meta.dirname, "../../../host/src/owner/browser/computer.ts"), baseURL).href,
      imageBytes: Array.from(await image.saveImage()),
      calls: { sleep: [ABI_SYSCALLS.Nanosleep, ABI_SYSCALLS.ClockNanosleep], kill: ABI_SYSCALLS.Kill, read: ABI_SYSCALLS.Read },
      channelDataSize: CH_DATA_SIZE,
      pipeline,
    });
    for (const stop of [result.resumed, result.killed]) {
      if (!stop) continue;
      expect(stop.elapsedMs).toBeLessThan(1_000);
      expect(stop.exitedWhileStopped).toBe(false);
    }
    if (pipeline) {
      expect(result.output).not.toContain("Resource busy");
      expect(result.output).toContain("PIPE_STATUS:0");
      const sleepExit = result.exits.findIndex(([pid]) => pid === result.resumed.pid);
      const catExit = result.exits.findIndex(([pid]) => pid === result.catPid);
      expect(sleepExit).toBeGreaterThanOrEqual(0);
      expect(catExit).toBeGreaterThan(sleepExit);
      expect(result.exits[catExit][1]).toBe(0);
    } else {
      expect(result.interruptMs).toBeLessThan(1_000);
    }
    expect(result.diagnostics).toEqual([]);
  });
}
