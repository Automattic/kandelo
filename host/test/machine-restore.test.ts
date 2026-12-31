import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { ensureDirRecursive, writeVfsBinary } from "../../images/vfs/lib/image-helpers";
import { NodeKernelHost } from "../src/node-kernel-host";
import { compileSdkFixture } from "./support/compile-sdk-fixture";
import { groupedFixture } from "./support/grouped-fixture";
import { assertFreshGpuExecutor } from "./support/kgpu-executor-fresh";
import { TEST_MEMORY_GROUPS, memoryGroupOfPages } from "./support/memory-group";

// A frozen machine (docs/architecture.md, "Machine freeze") copied out of
// one host and run again in another, through the normal SDK, libc glue,
// Node host and shipped kernel.
let timed: ReturnType<typeof compileSdkFixture>;
let ticker: ReturnType<typeof compileSdkFixture>;
let clock: ReturnType<typeof compileSdkFixture>;
let timer: ReturnType<typeof compileSdkFixture>;
let file: ReturnType<typeof compileSdkFixture>;
let input: ReturnType<typeof compileSdkFixture>;
let flipper: ReturnType<typeof compileSdkFixture>;
let painter: ReturnType<typeof compileSdkFixture>;
let readerImage: Uint8Array;
let groupedImage: Uint8Array;
const READER = "/bin/reader";
const READER_FILES = 2000;
const BETWEEN_HOSTS_MS = 1000;
const NO_HOST_INPUT = { ptys: [], requests: [] };

beforeAll(async () => {
  const reader = compileSdkFixture(new URL("./fixtures/machine-restore-reader.c", import.meta.url), [], { forkInstrument: true });
  try {
    const fs = KandeloImageFs.create();
    ensureDirRecursive(fs, "/bin");
    writeVfsBinary(fs, READER, new Uint8Array(readFileSync(reader.programPath)), 0o755);
    ensureDirRecursive(fs, "/foo");
    for (let index = 0; index < READER_FILES; index++) {
      writeVfsBinary(fs, `/foo/${index}`, new TextEncoder().encode(`bar ${index}`), 0o644);
    }
    readerImage = await fs.saveImage();
  } finally {
    reader.cleanup();
  }
  assertFreshGpuExecutor(fileURLToPath(new URL("../..", import.meta.url)));
  const image = KandeloImageFs.create();
  try {
    image.mkdir("/tmp", 0o1777);
    groupedImage = await image.saveImage();
  } finally {
    image.reset();
  }
  ticker = compileSdkFixture(new URL("./fixtures/machine-freeze-ticker.c", import.meta.url), ["-pthread"], { forkInstrument: true });
  timed = compileSdkFixture(new URL("./fixtures/machine-freeze-timed.c", import.meta.url), [], { forkInstrument: true });
  clock = compileSdkFixture(new URL("./fixtures/machine-restore-clock.c", import.meta.url), [], { forkInstrument: true });
  timer = compileSdkFixture(new URL("./fixtures/machine-restore-timer.c", import.meta.url), [], { forkInstrument: true });
  file = compileSdkFixture(new URL("./fixtures/machine-restore-file.c", import.meta.url), [], { forkInstrument: true });
  input = compileSdkFixture(new URL("./fixtures/machine-restore-input.c", import.meta.url), [], { forkInstrument: true });
  flipper = compileSdkFixture(new URL("../../programs/kgpu-kms-dumb.c", import.meta.url), [], { forkInstrument: true });
  painter = compileSdkFixture(
    new URL("./fixtures/machine-restore-gl.c", import.meta.url),
    ["libEGL.a", "libGLESv2.a", "libgbm.a", "libdrm.a"]
      .map((archive) => fileURLToPath(new URL(`../../sysroot/lib/${archive}`, import.meta.url))),
    { forkInstrument: true },
  );
}, 600_000);

afterAll(() => {
  timed?.cleanup();
  ticker?.cleanup();
  clock?.cleanup();
  timer?.cleanup();
  file?.cleanup();
  input?.cleanup();
  flipper?.cleanup();
  painter?.cleanup();
});

/** Each thread's counts, in the order printed. */
function counts(output: string, name: string): number[] {
  return output.split("\n").filter((line) => line.startsWith(`${name} `)).map((line) => Number(line.split(" ")[1]));
}

describe.each([
  ["with the in-thread kernel", true],
  ["on the channel alone", false],
])("a machine restore %s", (_label, directSyscalls) => {
  it.each([
    ["a frozen program", false],
    ["a frozen program in a memory group", true],
  ])("runs every thread of %s again in a new host, with no lost step", async (_name, grouped) => {
    const machine = grouped
      ? { rootfsImage: groupedImage, maxPages: 2048, kernelMaxPages: 1024, memoryGroups: TEST_MEMORY_GROUPS }
      : {};
    let first = "";
    const source = new NodeKernelHost({
      maxWorkers: 8, directSyscalls, ...machine,
      onStdout: (_pid, data) => { first += new TextDecoder().decode(data); },
    });
    await source.init();
    let checkpoint;
    try {
      // The host numbers the programs it runs, and a template ID holds that
      // number: the frozen program must not be the first of its host.
      const earlier = readFileSync(timed.programPath);
      await source.spawn(
        earlier.buffer.slice(earlier.byteOffset, earlier.byteOffset + earlier.byteLength), [timed.programPath],
      );
      const ordinary = readFileSync(ticker.programPath);
      const bytes = grouped ? groupedFixture(ordinary) : ordinary;
      void source.spawn(
        bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength), [ticker.programPath],
        {
          onStarted: () => {},
          ...(grouped ? { memoryGroup: memoryGroupOfPages(2048, { maximumProcesses: 8, maximumTasks: 16 }) } : {}),
        },
      ).catch(() => {});
      while (first.split("\n").length < 40) await new Promise((resolve) => setTimeout(resolve, 5));
      await source.freeze(20_000);
      checkpoint = await source.checkpoint();
    } finally {
      await source.destroy();
    }
    // No GPU worker ran, so the checkpoint holds nothing of a device.
    expect(checkpoint.device).toBeUndefined();

    let second = "";
    const target = new NodeKernelHost({
      maxWorkers: 8, directSyscalls, ...machine,
      restore: { checkpoint, timeoutMs: 20_000 },
      onStdout: (_pid, data) => { second += new TextDecoder().decode(data); },
    });
    await target.init();
    try {
      await target.thaw();
      while (second.split("\n").length < 40) await new Promise((resolve) => setTimeout(resolve, 5));
      await target.freeze(20_000);
    } finally {
      await target.destroy();
    }
    for (const name of ["main", "worker"]) {
      expect(counts(second, name).length, name).toBeGreaterThan(5);
      const seen = [...counts(first, name), ...counts(second, name)];
      expect(seen, name).toEqual(seen.map((_, index) => index));
    }
  }, 120_000);

  it.each([
    ["the signal of an alarm armed before the freeze", "alarm", /^signal after (\d+)\n$/, 2000, 3500],
    ["the signal of a POSIX timer armed before the freeze", "posix", /^signal after (\d+)\n$/, 2000, 3500],
    ["no second signal for an alarm that expired before the freeze", "expired", /^signals (\d+)\n$/, 1, 2],
  ])("delivers %s", async (_name, kind, output, least, below) => {
    let first = "";
    const source = new NodeKernelHost({
      maxWorkers: 8, directSyscalls,
      onStdout: (_pid, data) => { first += new TextDecoder().decode(data); },
    });
    await source.init();
    let checkpoint;
    let pid!: number;
    try {
      const bytes = readFileSync(timer.programPath);
      void source.spawn(
        bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength), [timer.programPath, kind],
        { onStarted: (started) => { pid = started; } },
      ).catch(() => {});
      while (!first.includes("\n")) await new Promise((resolve) => setTimeout(resolve, 5));
      await source.freeze(20_000);
      checkpoint = await source.checkpoint();
    } finally {
      await source.destroy();
    }
    expect(first).toBe("armed\n");

    let second = "";
    let exited!: (status: number) => void;
    const exit = new Promise<number>((resolve) => { exited = resolve; });
    const target = new NodeKernelHost({
      maxWorkers: 8, directSyscalls,
      restore: { checkpoint, timeoutMs: 20_000 },
      onStdout: (_pid, data) => { second += new TextDecoder().decode(data); },
      onProcessEvent: (event) => { if (event.kind === "exit" && event.pid === pid) exited(event.exitStatus!); },
    });
    await target.init();
    try {
      await target.thaw();
      expect(await exit).toBe(0);
      const printed = Number(output.exec(second)?.[1]);
      expect(printed).toBeGreaterThanOrEqual(least);
      expect(printed).toBeLessThan(below);
    } finally {
      await target.destroy();
    }
  }, 60_000);

  it("opens again the host directory and files a program held, each file at the offset it had reached", async () => {
    const directory = mkdtempSync(join(tmpdir(), "machine-restore-"));
    const extraMounts = [{ mountPoint: "/mnt", hostPath: directory }];
    writeFileSync(join(directory, "foo"), "quxbaz");
    let first = "";
    const source = new NodeKernelHost({
      maxWorkers: 8, directSyscalls, rootfsImage: readerImage, extraMounts,
      onStdout: (_pid, data) => { first += new TextDecoder().decode(data); },
    });
    await source.init();
    let checkpoint;
    let pid!: number;
    try {
      const bytes = readFileSync(file.programPath);
      void source.spawn(
        bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength), [file.programPath, "/mnt"],
        { onStarted: (started) => { pid = started; } },
      ).catch(() => {});
      while (!first.includes("\n")) await new Promise((resolve) => setTimeout(resolve, 5));
      await source.freeze(20_000);
      checkpoint = await source.checkpoint();
    } finally {
      await source.destroy();
    }
    expect(first).toBe("opened\n");

    let second = "";
    let exited!: (status: number) => void;
    const exit = new Promise<number>((resolve) => { exited = resolve; });
    const target = new NodeKernelHost({
      maxWorkers: 8, directSyscalls, rootfsImage: readerImage, extraMounts,
      restore: { checkpoint, timeoutMs: 20_000 },
      onStdout: (_pid, data) => { second += new TextDecoder().decode(data); },
      onProcessEvent: (event) => { if (event.kind === "exit" && event.pid === pid) exited(event.exitStatus!); },
    });
    try {
      await target.init();
      await target.thaw();
      expect(await exit).toBe(0);
      expect(second).toBe("baz\n");
      expect(readFileSync(join(directory, "bar"), "utf8")).toBe("quxbaz");
    } finally {
      await target.destroy();
      rmSync(directory, { recursive: true });
    }
  }, 60_000);

  const line = new TextEncoder().encode("foo\n");
  it.each<[string, string[], boolean, (host: NodeKernelHost, pid: number) => void, (host: NodeKernelHost, pid: number) => void, string]>([
    ["input and output of the PTY of a process", [], true, () => {}, (host, pid) => host.ptyWrite(pid, line), "got foo"],
    ["input to the host pipe on descriptor 0", [], false, () => {}, (host, pid) => host.appendStdinData(pid, line), "got foo"],
    ["input to a process that then forks", ["fork"], false, () => {}, (host, pid) => host.appendStdinData(pid, line), "child got foo"],
    [
      "the input that the host pipe had not accepted before the freeze", ["count"], false,
      (host, pid) => host.setStdinData(pid, new Uint8Array(200_000)),
      // The new owner's requests must not take the number of the kept one.
      (host) => { for (let request = 0; request < 16; request++) void host.statVfsPath("/"); }, "read 200000",
    ],
  ])("delivers %s", async (_name, args, pty, beforeFreeze, afterThaw, expected) => {
    let first = "";
    const source = new NodeKernelHost({
      maxWorkers: 8, directSyscalls,
      onStdout: (_pid, data) => { first += new TextDecoder().decode(data); },
      onPtyOutput: (_pid, data) => { first += new TextDecoder().decode(data); },
    });
    await source.init();
    let checkpoint;
    let pid!: number;
    try {
      const bytes = readFileSync(input.programPath);
      void source.spawn(
        bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength), [input.programPath, ...args],
        { pty, onStarted: (started) => { pid = started; } },
      ).catch(() => {});
      while (!first.includes("ready")) await new Promise((resolve) => setTimeout(resolve, 5));
      beforeFreeze(source, pid);
      await source.freeze(20_000);
      checkpoint = await source.checkpoint();
    } finally {
      await source.destroy();
    }

    let second = "";
    let exited!: (status: number) => void;
    const exit = new Promise<number>((resolve) => { exited = resolve; });
    const target = new NodeKernelHost({
      maxWorkers: 8, directSyscalls,
      restore: { checkpoint, timeoutMs: 20_000 },
      onStdout: (_pid, data) => { second += new TextDecoder().decode(data); },
      onPtyOutput: (_pid, data) => { second += new TextDecoder().decode(data); },
      onProcessEvent: (event) => { if (event.kind === "exit" && event.pid === pid) exited(event.exitStatus!); },
    });
    try {
      await target.init();
      await target.thaw();
      afterThaw(target, pid);
      expect(await exit).toBe(0);
      expect(second).toContain(expected);
    } finally {
      await target.destroy();
    }
  }, 60_000);

  it("continues the monotonic clock from its last reading, and does not count the time between the hosts", async () => {
    const readings = (output: string) => output.split("\n").slice(0, -1).map(Number);
    let first = "";
    const source = new NodeKernelHost({
      maxWorkers: 8, directSyscalls,
      onStdout: (_pid, data) => { first += new TextDecoder().decode(data); },
    });
    await source.init();
    let checkpoint;
    try {
      const bytes = readFileSync(clock.programPath);
      void source.spawn(
        bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength), [clock.programPath],
        { onStarted: () => {} },
      ).catch(() => {});
      while (readings(first).length < 20) await new Promise((resolve) => setTimeout(resolve, 5));
      await source.freeze(20_000);
      checkpoint = await source.checkpoint();
    } finally {
      await source.destroy();
    }
    // A copy of a copy carries the difference of the first restore.
    for (let copy = 0; copy < 2; copy++) {
      // The time under test: the machine must not count it.
      await new Promise((resolve) => setTimeout(resolve, BETWEEN_HOSTS_MS));

      let second = "";
      const restoreStart = performance.now();
      const target = new NodeKernelHost({
        maxWorkers: 8, directSyscalls,
        restore: { checkpoint, timeoutMs: 20_000 },
        onStdout: (_pid, data) => { second += new TextDecoder().decode(data); },
      });
      await target.init();
      let restoreToFirstReading: number;
      try {
        await target.thaw();
        while (readings(second).length < 1) await new Promise((resolve) => setTimeout(resolve, 5));
        restoreToFirstReading = performance.now() - restoreStart;
        while (readings(second).length < 20) await new Promise((resolve) => setTimeout(resolve, 5));
        await target.freeze(20_000);
        checkpoint = await target.checkpoint();
      } finally {
        await target.destroy();
      }
      const seen = [...readings(first), ...readings(second)];
      expect(seen).toEqual([...seen].sort((a, b) => a - b));
      const acrossHosts = readings(second)[0]! - readings(first).at(-1)!;
      expect(acrossHosts).toBeLessThan(restoreToFirstReading + BETWEEN_HOSTS_MS / 2);
      first = second;
    }
  }, 120_000);

  it("reads files of the root image that the new host supplies", async () => {
    let first = "";
    const source = new NodeKernelHost({
      maxWorkers: 8, directSyscalls, rootfsImage: readerImage,
      onStdout: (_pid, data) => { first += new TextDecoder().decode(data); },
    });
    await source.init();
    let checkpoint;
    try {
      void source.spawnFromVfs(READER, [READER]).then(({ exit }) => exit).catch(() => {});
      while (first.split("\n").length < 20) await new Promise((resolve) => setTimeout(resolve, 5));
      await source.freeze(20_000);
      checkpoint = await source.checkpoint();
    } finally {
      await source.destroy();
    }

    let second = "";
    const target = new NodeKernelHost({
      maxWorkers: 8, directSyscalls, rootfsImage: readerImage,
      restore: { checkpoint, timeoutMs: 20_000 },
      onStdout: (_pid, data) => { second += new TextDecoder().decode(data); },
    });
    await target.init();
    try {
      await target.thaw();
      while (second.split("\n").length < 20) await new Promise((resolve) => setTimeout(resolve, 5));
      await target.freeze(20_000);
    } finally {
      await target.destroy();
    }
    const seen = (first + second).trimEnd().split("\n");
    expect(second.split("\n").length).toBeGreaterThan(5);
    expect(seen).toEqual(seen.map((_, index) => `bar ${index}`));
  }, 120_000);

  it("runs a frozen program again in a new host, from the call the freeze ended", async () => {
    let first = "";
    const source = new NodeKernelHost({
      maxWorkers: 8, directSyscalls,
      onStdout: (_pid, data) => { first += new TextDecoder().decode(data); },
    });
    await source.init();
    let checkpoint;
    let pid!: number;
    try {
      const bytes = readFileSync(timed.programPath);
      void source.spawn(
        bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength), [timed.programPath],
        { onStarted: (started) => { pid = started; } },
      ).catch(() => {});
      while (!first.includes("\n")) await new Promise((resolve) => setTimeout(resolve, 5));
      await expect(source.checkpoint()).rejects.toThrow("the machine is not frozen");
      await source.freeze(20_000);
      checkpoint = await source.checkpoint();
    } finally {
      await source.destroy();
    }
    expect(first).toBe("polling\n");

    let second = "";
    let exited!: (status: number) => void;
    const exit = new Promise<number>((resolve) => { exited = resolve; });
    const target = new NodeKernelHost({
      maxWorkers: 8, directSyscalls,
      restore: { checkpoint, timeoutMs: 20_000 },
      onStdout: (_pid, data) => { second += new TextDecoder().decode(data); },
      onProcessEvent: (event) => { if (event.kind === "exit" && event.pid === pid) exited(event.exitStatus!); },
    });
    await target.init();
    try {
      await new Promise((resolve) => setTimeout(resolve, 150));
      expect(second).toBe("");
      await target.thaw();
      expect(await exit).toBe(0);
      expect(second).toMatch(/^poll 0 after \d+\n$/);
    } finally {
      await target.destroy();
    }
  }, 120_000);
});

it("refuses a kernel memory that is not a whole number of pages", async () => {
  const target = new NodeKernelHost({
    maxWorkers: 8, directSyscalls: false,
    restore: { checkpoint: { kernelMemory: new Uint8Array(1), hostInput: NO_HOST_INPUT, processes: [], groupMemories: [] }, timeoutMs: 20_000 },
  });
  try {
    await expect(target.init()).rejects.toThrow("cannot restore a 1-byte kernel memory");
  } finally {
    await target.destroy();
  }
}, 120_000);

it("refuses a machine whose root is a persistent volume", async () => {
  const directory = mkdtempSync(join(tmpdir(), "machine-restore-"));
  const target = new NodeKernelHost({
    maxWorkers: 8, directSyscalls: false, rootfsImage: readerImage,
    experimentalResizablePersistencePath: join(directory, "foo"),
    restore: { checkpoint: { kernelMemory: new Uint8Array(1), hostInput: NO_HOST_INPUT, processes: [], groupMemories: [] }, timeoutMs: 20_000 },
  });
  try {
    await expect(target.init()).rejects.toThrow("restoring a machine whose / is a persistent volume is not supported");
  } finally {
    await target.destroy();
    rmSync(directory, { recursive: true, force: true });
  }
}, 120_000);

it("runs a program that flips pages on the GPU display again in a new host, and it loses no flip", async () => {
  const machine = {
    maxWorkers: 8, directSyscalls: true, rootfsImage: groupedImage, maxPages: 2048, kernelMaxPages: 1024,
    memoryGroups: TEST_MEMORY_GROUPS,
  };
  let first = "";
  const source = new NodeKernelHost({
    ...machine, onStdout: (_pid, data) => { first += new TextDecoder().decode(data); },
  });
  await source.init();
  let checkpoint;
  let pid!: number;
  try {
    const bytes = groupedFixture(readFileSync(flipper.programPath));
    void source.spawn(
      bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength), [flipper.programPath, "120"],
      {
        onStarted: (started) => { pid = started; },
        memoryGroup: memoryGroupOfPages(2048, { maximumProcesses: 8, maximumTasks: 16, gpu: true }),
      },
    ).catch(() => {});
    while (first.split("\n").length < 6) await new Promise((resolve) => setTimeout(resolve, 5));
    await source.freeze(20_000);
    checkpoint = await source.checkpoint();
  } finally {
    await source.destroy();
  }
  // A host without a renderer stores no contents: the index names no BO.
  expect(checkpoint.device?.map((run) => run.byteLength)).toEqual([16]);

  let second = "";
  let exited!: (status: number) => void;
  const exit = new Promise<number>((resolve) => { exited = resolve; });
  const target = new NodeKernelHost({
    ...machine, restore: { checkpoint, timeoutMs: 20_000 },
    onStdout: (_pid, data) => { second += new TextDecoder().decode(data); },
    onProcessEvent: (event) => { if (event.kind === "exit" && event.pid === pid) exited(event.exitStatus!); },
  });
  try {
    await target.init();
    await target.thaw();
    expect(await exit, second).toBe(0);
  } finally {
    await target.destroy();
  }
  expect(second).toContain("kms ok");
  expect((first + second).split("\n").filter((line) => line.startsWith("flip "))).toHaveLength(120);
}, 120_000);

const GL_MACHINE = {
  maxWorkers: 8, directSyscalls: true, maxPages: 2048, kernelMaxPages: 1024, memoryGroups: TEST_MEMORY_GROUPS,
  kgpuWebGL2Factory: new URL("./support/kgpu-webgl2-double.ts", import.meta.url).href,
};

/** Run the GL fixture with `args` until it waits, freeze its machine and
 * copy it: the checkpoint and the pid of the program. */
async function paintedCheckpoint(args: string[]) {
  let first = "";
  const source = new NodeKernelHost({
    ...GL_MACHINE, rootfsImage: groupedImage, onStdout: (_pid, data) => { first += new TextDecoder().decode(data); },
  });
  await source.init();
  let pid!: number;
  try {
    const bytes = groupedFixture(readFileSync(painter.programPath));
    void source.spawn(
      bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength), [painter.programPath, ...args],
      {
        onStarted: (started) => { pid = started; },
        memoryGroup: memoryGroupOfPages(2048, { maximumProcesses: 8, maximumTasks: 16, gpu: true }),
      },
    ).catch(() => {});
    while (!first.includes("ready\n")) await new Promise((resolve) => setTimeout(resolve, 5));
    await source.freeze(20_000);
    const checkpoint = await source.checkpoint();
    expect(first).toBe("drawn 51 102 153 255\nready\n");
    return { checkpoint, pid };
  } finally {
    await source.destroy();
  }
}

/** What the GL fixture prints in a new host that restores `checkpoint`. */
async function paintedCopyPrints(checkpoint: Awaited<ReturnType<typeof paintedCheckpoint>>["checkpoint"], pid: number) {
  let second = "";
  let exited!: (status: number) => void;
  const exit = new Promise<number>((resolve) => { exited = resolve; });
  const target = new NodeKernelHost({
    ...GL_MACHINE, rootfsImage: groupedImage, restore: { checkpoint, timeoutMs: 20_000 },
    onStdout: (_pid, data) => { second += new TextDecoder().decode(data); },
    onProcessEvent: (event) => { if (event.kind === "exit" && event.pid === pid) exited(event.exitStatus!); },
  });
  try {
    await target.init();
    await target.thaw();
    target.appendStdinData(pid, new TextEncoder().encode("\n"));
    expect(await exit, second).toBe(0);
  } finally {
    await target.destroy();
  }
  return second;
}

it("keeps the GL context of a copy, and the pixels that it drew in a GPU buffer object", async () => {
  const { checkpoint, pid } = await paintedCheckpoint([]);
  // The index of the executor names the BO and one stream of each of the
  // two contexts.
  // Then the 64x64 BO, the color of the 64x64 pbuffer of the context, the
  // store of its GL buffer, the two sources and the interface table of its
  // program, the texel of its texture, the stream, and the record that
  // names it.
  expect(checkpoint.device?.map((run) => run.byteLength).slice(0, 4))
    .toEqual([16 + 20 + 12 + 12, 64 * 64 * 4, 64 * 64 * 4, 64 * 64 * 4]);
  expect(Array.from(new Float32Array(checkpoint.device![4]!.slice().buffer))).toEqual([-1, -1, 3, -1, -1, 3]);
  expect(checkpoint.device).toHaveLength(43);
  // The context reads the pixel it drew, and clears with the color it set
  // before the freeze. It then draws the triangle of its buffer with its
  // program, in the color of the uniform it set before the freeze, and
  // reads the texel it gave its texture.
  expect(await paintedCopyPrints(checkpoint, pid)).toBe(
    "status 0x0\nread 51 102 153 255\ncleared 102 153 204 255\ndrew 204 153 102 255\ntexel 10 20 30 40\nface 55 60 70 80\nrgb 90 91 92 255\npacked 132 130 255 255\nrenderbuffer 102 153 204 255\nfloats 0.400 0.600 0.800 1.000\nfarther 102 153 204 255\nnearer 204 153 102 255\nsurface-farther 102 153 204 255\nsurface-nearer 204 153 102 255\nother 102 153 204 255\nsame 204 153 102 255\nstencil-other 102 153 204 255\nstencil-same 204 153 102 255\nsampled 77 77 77 99\nhalf-float 51 102 153 255\n"
      + "multisample-status 0x0\nmultisample 102 153 204 255\nmultisample-farther 102 153 204 255\nmultisample-nearer 204 153 102 255\nmultisample-other 102 153 204 255\nmultisample-same 204 153 102 255\ndepth-texture-farther 102 153 204 255\ndepth-texture-nearer 204 153 102 255\nintegers 1 20 200 255\nlayer 21 22 23 24\nfloat-texel 0.250 100000.500 -3.000 1.000\ninteger-texel -1 2 -32768 32767\nten-bit-texel 1 1023 512 3\nsrgb-texel 10 128 200 77\n"
      + "kept 204 153 102 255\n",
  );

  // Two more copies start with an empty device, as after a reset: one has
  // no device contents, and the executor refuses the index of the other.
  // GL_CONTEXT_LOST_KHR: the program makes a new context.
  const { device, ...withoutDevice } = structuredClone(checkpoint);
  const withoutIndex = { ...structuredClone(withoutDevice), device: [device![0]!.subarray(1), ...device!.slice(1)] };
  for (const restored of [withoutDevice, withoutIndex]) {
    expect(await paintedCopyPrints(restored, pid)).toBe("status 0x507\nmultisample-status 0x507\nkept 0 0 0 0\n");
  }
}, 120_000);

it("loses a GL context that holds what the checkpoint does not carry, and keeps the GPU buffer object", async () => {
  const { checkpoint, pid } = await paintedCheckpoint(["image"]);
  // The index names the BO and the stream of the ES3 context, which is
  // carried: its eighteen runs follow the BO.
  expect(checkpoint.device?.map((run) => run.byteLength).slice(0, 2)).toEqual([16 + 20 + 12, 64 * 64 * 4]);
  expect(checkpoint.device).toHaveLength(20);
  expect(await paintedCopyPrints(checkpoint, pid)).toBe(
    "status 0x507\n"
      + "multisample-status 0x0\nmultisample 102 153 204 255\nmultisample-farther 102 153 204 255\nmultisample-nearer 204 153 102 255\nmultisample-other 102 153 204 255\nmultisample-same 204 153 102 255\ndepth-texture-farther 102 153 204 255\ndepth-texture-nearer 204 153 102 255\nintegers 1 20 200 255\nlayer 21 22 23 24\nfloat-texel 0.250 100000.500 -3.000 1.000\ninteger-texel -1 2 -32768 32767\nten-bit-texel 1 1023 512 3\nsrgb-texel 10 128 200 77\n"
      + "kept 51 102 153 255\n",
  );
}, 120_000);
