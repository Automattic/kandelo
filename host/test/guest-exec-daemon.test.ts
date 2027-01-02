/**
 * The CI image's guest daemon against a fake computer: what it asks the
 * computer to run, how it routes output by process ancestry, and how it
 * relays input, signals, terminal sizes and exit statuses to a shim.
 * guest-exec-daemon-shim.test.ts drives the real shim and a real computer.
 */
import { afterEach, describe, expect, it, vi } from "vitest";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createConnection, type Socket } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { GuestExecDaemon, type GuestExecHost } from "../src/owner/node/guest-exec-daemon";
import {
  FrameKind,
  FrameReader,
  decodeExit,
  encodeFrame,
  encodeResize,
  encodeSignal,
  encodeStart,
  type GuestExecFrame,
} from "../src/owner/node/guest-exec-protocol";

const encoder = new TextEncoder();
const decoder = new TextDecoder();
const bytes = (value: string) => encoder.encode(value);

type SpawnOptions = Parameters<GuestExecHost["spawn"]>[2];

class FakeProcess {
  readonly stdin: Uint8Array[] = [];
  stdinEnded = false;
  readonly signals: number[] = [];
  readonly ptyInput: Uint8Array[] = [];
  readonly resizes: Array<[number, number]> = [];
  onInput = () => {};
  onSignal = (_signal: number) => {};
  private finish!: (status: number) => void;
  readonly exit = new Promise<number>((resolve) => { this.finish = resolve; });

  constructor(
    readonly computer: FakeComputer,
    readonly pid: number,
    readonly path: string,
    readonly argv: string[],
    readonly options: SpawnOptions,
  ) {}

  write(kind: "stdout" | "stderr" | "pty", value: string, pid = this.pid): void {
    const callbacks = this.computer.daemon.hostCallbacks;
    const callback = kind === "stdout" ? callbacks.onStdout : kind === "stderr" ? callbacks.onStderr : callbacks.onPtyOutput;
    callback(pid, bytes(value));
  }

  /** A child the kernel forked: the computer reports it with its parent. */
  fork(parent = this.pid): number {
    const pid = this.computer.nextPid++;
    this.computer.daemon.hostCallbacks.onProcessEvent({ kind: "spawn", pid, ppid: parent });
    return pid;
  }

  end(status: number): void {
    this.finish(status);
  }
}

type Program = (process: FakeProcess) => void | Promise<void>;

class FakeComputer implements GuestExecHost {
  nextPid = 100;
  readonly processes = new Map<number, FakeProcess>();
  /** Output written before the process is reported started. */
  earlyOutput: string | undefined;
  /** The process does not start before this. */
  starts: Promise<void> | undefined;

  constructor(readonly daemon: GuestExecDaemon, readonly programs: Record<string, Program>) {}

  async spawn(path: string, argv: string[], options: SpawnOptions) {
    const program = this.programs[path];
    if (program === undefined) throw new Error("ENOENT: no such file or directory");
    const pid = this.nextPid++;
    const process = new FakeProcess(this, pid, path, argv, options);
    this.processes.set(pid, process);
    if (this.earlyOutput !== undefined) process.write("stdout", this.earlyOutput);
    await this.starts;
    setImmediate(() => void program(process));
    return { pid, exit: process.exit };
  }

  appendStdinData(pid: number, data: Uint8Array): void {
    const process = this.processes.get(pid)!;
    process.stdin.push(data.slice());
    process.onInput();
  }

  setStdinData(pid: number, data: Uint8Array): void {
    const process = this.processes.get(pid)!;
    if (data.byteLength > 0) process.stdin.push(data.slice());
    process.stdinEnded = true;
    process.onInput();
  }

  ptyWrite(pid: number, data: Uint8Array): void {
    const process = this.processes.get(pid)!;
    process.ptyInput.push(data.slice());
    process.onInput();
  }

  ptyResize(pid: number, rows: number, cols: number): void {
    this.processes.get(pid)!.resizes.push([rows, cols]);
  }

  async signalProcess(pid: number, signal: number): Promise<boolean> {
    const process = this.processes.get(pid);
    if (process === undefined) return false;
    process.signals.push(signal);
    process.onSignal(signal);
    return true;
  }
}

const cleanups: Array<() => void | Promise<void>> = [];
afterEach(async () => {
  for (const cleanup of cleanups.splice(0).reverse()) await cleanup();
});

async function serve(programs: Record<string, Program>) {
  const dir = mkdtempSync(join(tmpdir(), "kgd-"));
  const socketPath = join(dir, "guest.sock");
  // A socket a dead daemon left behind is replaced.
  writeFileSync(socketPath, "");
  const lines: string[] = [];
  const daemon = new GuestExecDaemon({ uid: 1000, gid: 1000, groups: [10, 29], log: (line) => lines.push(line) });
  const computer = new FakeComputer(daemon, programs);
  daemon.attach(computer);
  await daemon.listen(socketPath);
  cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
  cleanups.push(() => daemon.close());
  return { socketPath, computer, lines };
}

interface Run {
  socket: Socket;
  frames: GuestExecFrame[];
  /** Resolves with every frame once the daemon closes the connection. */
  done: Promise<GuestExecFrame[]>;
  send(kind: number, payload?: Uint8Array): void;
  /** Resolves when a frame of `kind` has arrived. */
  next(kind: number): Promise<GuestExecFrame>;
}

function run(
  socketPath: string,
  argv: string[],
  options: { path?: string; env?: string[]; cwd?: string; tty?: { rows: number; cols: number } | null; input?: Uint8Array[] } = {},
): Run {
  const socket = createConnection(socketPath);
  const reader = new FrameReader();
  const frames: GuestExecFrame[] = [];
  const waiters: Array<{ kind: number; resolve: (frame: GuestExecFrame) => void }> = [];
  socket.on("data", (chunk: Buffer) => {
    for (const frame of reader.push(new Uint8Array(chunk))) {
      frames.push(frame);
      for (const waiter of waiters.filter((w) => w.kind === frame.kind)) {
        waiters.splice(waiters.indexOf(waiter), 1);
        waiter.resolve(frame);
      }
    }
  });
  const done = new Promise<GuestExecFrame[]>((resolve) => socket.on("close", () => resolve(frames)));
  const start = encodeStart({
    path: bytes(options.path ?? `/usr/bin/${argv[0]}`),
    argv: argv.map(bytes),
    env: (options.env ?? ["PATH=/usr/bin:/bin"]).map(bytes),
    cwd: bytes(options.cwd ?? "/__w/repo"),
    tty: options.tty ?? null,
  });
  // START and any input go out in one write, as a shim with input ready
  // sends them before the daemon has started the program.
  const first = [encodeFrame(FrameKind.START, start), ...(options.input ?? []).map((data) =>
    data.byteLength === 0 ? encodeFrame(FrameKind.STDIN_EOF) : encodeFrame(FrameKind.STDIN, data))];
  socket.write(Buffer.concat(first));
  return {
    socket,
    frames,
    done,
    send: (kind, payload) => socket.write(encodeFrame(kind, payload)),
    next: (kind) => {
      const seen = frames.find((frame) => frame.kind === kind);
      if (seen) return Promise.resolve(seen);
      return new Promise((resolve) => waiters.push({ kind, resolve }));
    },
  };
}

function streams(frames: GuestExecFrame[]) {
  const take = (kind: number) => frames.filter((f) => f.kind === kind).map((f) => decoder.decode(f.payload)).join("");
  const exit = frames.find((f) => f.kind === FrameKind.EXIT);
  return {
    stdout: take(FrameKind.STDOUT),
    stderr: take(FrameKind.STDERR),
    error: take(FrameKind.ERROR),
    exit: exit === undefined ? undefined : decodeExit(exit.payload),
    kinds: frames.map((f) => f.kind),
  };
}

describe("guest exec daemon", () => {
  it("runs the named program as the guest user and relays its output and status", async () => {
    const { socketPath, computer } = await serve({
      "/usr/bin/report": (p) => {
        p.write("stdout", `${p.argv.join(" ")}\n`);
        p.write("stderr", `${p.options.env.find((e) => e.startsWith("FOO="))}\n`);
        p.write("stdout", `cwd ${p.options.cwd}\n`);
        p.end(3);
      },
    });
    const frames = await run(socketPath, ["report", "a b", "ü"], { env: ["FOO=bar=baz"], cwd: "/__w/x" }).done;
    const result = streams(frames);
    expect(result.stdout).toBe("report a b ü\ncwd /__w/x\n");
    expect(result.stderr).toBe("FOO=bar=baz\n");
    expect(result.exit).toEqual({ status: 3, signal: 0 });
    expect(result.kinds[0]).toBe(FrameKind.STARTED);
    const process = [...computer.processes.values()][0]!;
    expect(process.path).toBe("/usr/bin/report");
    expect(process.options).toMatchObject({ uid: 1000, gid: 1000, groups: [10, 29], pty: false, cwd: "/__w/x" });
  });

  it("routes a descendant's output to the session it belongs to", async () => {
    const children: Record<string, number> = {};
    const { socketPath } = await serve({
      "/bin/sh": async (p) => {
        const child = p.fork();
        const grandchild = p.fork(child);
        children[p.argv[1]!] = grandchild;
        await new Promise((resolve) => setTimeout(resolve, 20));
        p.write("stdout", `${p.argv[1]} from grandchild\n`, grandchild);
        p.write("stderr", `${p.argv[1]} from child\n`, child);
        p.end(0);
      },
    });
    const [one, two] = await Promise.all([
      run(socketPath, ["sh", "one"], { path: "/bin/sh" }).done,
      run(socketPath, ["sh", "two"], { path: "/bin/sh" }).done,
    ]);
    expect(streams(one)).toMatchObject({ stdout: "one from grandchild\n", stderr: "one from child\n" });
    expect(streams(two)).toMatchObject({ stdout: "two from grandchild\n", stderr: "two from child\n" });
  });

  it("holds output written before the program is reported started", async () => {
    const { socketPath, computer } = await serve({ "/usr/bin/early": (p) => { p.write("stdout", "late\n"); p.end(0); } });
    computer.earlyOutput = "early\n";
    expect(streams(await run(socketPath, ["early"]).done).stdout).toBe("early\nlate\n");
  });

  it("relays standard input, including input sent before the program started, and its end", async () => {
    const { socketPath } = await serve({
      "/usr/bin/cat": (p) => {
        const check = () => {
          if (!p.stdinEnded) return;
          p.write("stdout", p.stdin.map((chunk) => decoder.decode(chunk)).join(""));
          p.end(0);
        };
        p.onInput = check;
        check();
      },
    });
    const job = run(socketPath, ["cat"], { input: [bytes("before ")] });
    await job.next(FrameKind.STARTED);
    job.send(FrameKind.STDIN, bytes("after"));
    job.send(FrameKind.STDIN_EOF);
    expect(streams(await job.done)).toMatchObject({ stdout: "before after", exit: { status: 0, signal: 0 } });
  });

  it("delivers a relayed signal and reports a death by it as a signal", async () => {
    const { socketPath, computer } = await serve({
      "/usr/bin/sleep": (p) => { p.onSignal = (signal) => p.end(128 + signal); },
      "/usr/bin/trap": (p) => { p.onSignal = () => p.end(1); },
      "/usr/bin/exit130": (p) => p.end(130),
    });
    const sleep = run(socketPath, ["sleep"]);
    await sleep.next(FrameKind.STARTED);
    sleep.send(FrameKind.SIGNAL, encodeSignal(15));
    expect(streams(await sleep.done).exit).toEqual({ status: 143, signal: 15 });

    const trap = run(socketPath, ["trap"]);
    await trap.next(FrameKind.STARTED);
    trap.send(FrameKind.SIGNAL, encodeSignal(2));
    expect(streams(await trap.done).exit).toEqual({ status: 1, signal: 0 });

    // A status above 128 is a signal death only for a signal that was sent.
    expect(streams(await run(socketPath, ["exit130"]).done).exit).toEqual({ status: 130, signal: 0 });
    expect([...computer.processes.values()].map((p) => p.signals)).toEqual([[15], [2], []]);
  });

  it("reports a program that cannot start", async () => {
    const { socketPath } = await serve({});
    const result = streams(await run(socketPath, ["missing"]).done);
    expect(result.error).toContain("/usr/bin/missing: ENOENT");
    expect(result.exit).toBeUndefined();
  });

  it("kills the program when its shim goes away", async () => {
    const { socketPath, computer } = await serve({ "/usr/bin/sleep": (p) => { p.onSignal = (s) => p.end(128 + s); } });
    const job = run(socketPath, ["sleep"]);
    await job.next(FrameKind.STARTED);
    job.socket.destroy();
    const process = [...computer.processes.values()][0]!;
    expect(await process.exit).toBe(137);
    expect(process.signals).toEqual([9]);
  });

  it.each(["a signal", "the end of its shim"])("tells a program that starts late of %s", async (what) => {
    const { socketPath, computer } = await serve({ "/usr/bin/sleep": () => {}, "/usr/bin/true": (p) => p.end(0) });
    const start = Promise.withResolvers<void>();
    computer.starts = start.promise;
    const job = run(socketPath, ["sleep"]);
    await vi.waitFor(() => expect(computer.processes.size).toBe(1));
    const process = [...computer.processes.values()][0]!;
    if (what === "a signal") job.send(FrameKind.SIGNAL, encodeSignal(15));
    else job.socket.destroy();
    // The daemon served a shim that came after that.
    computer.starts = undefined;
    await run(socketPath, ["true"]).done;
    expect(process.signals).toEqual([]);
    start.resolve();
    await vi.waitFor(() => expect(process.signals).toEqual([what === "a signal" ? 15 : 9]));
    process.end(0);
  });

  it("gives a terminal shim a terminal, its input and its size", async () => {
    const { socketPath } = await serve({
      "/bin/bash": (p) => {
        p.onInput = () => {
          if (p.ptyInput.length === 0 || p.resizes.length === 0) return;
          p.write("pty", `got ${decoder.decode(p.ptyInput[0])} ${p.resizes[0]!.join("x")}\r\n`);
          p.end(0);
        };
      },
    });
    const job = run(socketPath, ["bash"], { path: "/bin/bash", tty: { rows: 30, cols: 100 } });
    await job.next(FrameKind.STARTED);
    job.send(FrameKind.RESIZE, encodeResize(40, 120));
    // A terminal has no end of file: STDIN_EOF changes nothing.
    job.send(FrameKind.STDIN_EOF);
    job.send(FrameKind.STDIN, bytes("x"));
    const result = streams(await job.done);
    expect(result.stdout).toBe("got x 40x120\r\n");
  });

  it("passes the terminal size to the program", async () => {
    let seen: SpawnOptions | undefined;
    const { socketPath } = await serve({ "/bin/bash": (p) => { seen = p.options; p.end(0); } });
    await run(socketPath, ["bash"], { path: "/bin/bash", tty: { rows: 30, cols: 100 } }).done;
    expect(seen).toMatchObject({ pty: true, ptyRows: 30, ptyCols: 100 });
  });
});
