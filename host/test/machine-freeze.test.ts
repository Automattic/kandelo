import { readFileSync } from "node:fs";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { NodeKernelHost } from "../src/node-kernel-host";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { compileSdkFixture } from "./support/compile-sdk-fixture";
import { groupedFixture } from "./support/grouped-fixture";
import { TEST_MEMORY_GROUPS, memoryGroupOfPages } from "./support/memory-group";

// A machine freeze (docs/architecture.md, "Machine freeze") through the
// normal SDK, libc glue, Node host and shipped kernel: every guest thread
// stores its stack in its own memory and parks, and a thaw rewinds each one
// in place. apps/browser-demos/test/machine-freeze.spec.ts runs the same
// programs in browsers.
let ticker: ReturnType<typeof compileSdkFixture>;
let blocked: ReturnType<typeof compileSdkFixture>;
let timed: ReturnType<typeof compileSdkFixture>;
let flipper: ReturnType<typeof compileSdkFixture>;

beforeAll(() => {
  ticker = compileSdkFixture(new URL("./fixtures/machine-freeze-ticker.c", import.meta.url), ["-pthread"], { forkInstrument: true });
  blocked = compileSdkFixture(new URL("./fixtures/machine-freeze-blocked.c", import.meta.url), ["-pthread"], { forkInstrument: true });
  timed = compileSdkFixture(new URL("./fixtures/machine-freeze-timed.c", import.meta.url), [], { forkInstrument: true });
  flipper = compileSdkFixture(new URL("../../programs/kgpu-kms-dumb.c", import.meta.url), [], { forkInstrument: true });
}, 600_000);

afterAll(() => {
  ticker?.cleanup();
  blocked?.cleanup();
  timed?.cleanup();
  flipper?.cleanup();
});

interface Machine {
  host: NodeKernelHost;
  pid: number;
  exit: Promise<number>;
  stdout(): string;
  /** Resolves once `count` more complete lines than now have been printed. */
  lines(count: number): Promise<void>;
}

async function start(
  programPath: string, argv: string[], directSyscalls: boolean, grouped: boolean, gpu = false,
): Promise<Machine> {
  let output = "";
  let rootfsImage: Uint8Array | undefined;
  if (grouped) {
    const image = KandeloImageFs.create();
    image.mkdir("/tmp", 0o1777);
    rootfsImage = await image.saveImage();
    image.reset();
  }
  const host = new NodeKernelHost({
    maxWorkers: 8,
    directSyscalls,
    ...(grouped ? { rootfsImage, maxPages: 2048, kernelMaxPages: 1024, memoryGroups: TEST_MEMORY_GROUPS } : {}),
    onStdout: (_pid, data) => { output += new TextDecoder().decode(data); },
  });
  await host.init();
  let started!: (pid: number) => void;
  const pid = new Promise<number>((resolve) => { started = resolve; });
  const ordinary = readFileSync(programPath);
  const bytes = grouped ? groupedFixture(ordinary) : ordinary;
  const exit = host.spawn(
    bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength),
    [programPath, ...argv],
    {
      onStarted: started,
      ...(grouped ? { memoryGroup: memoryGroupOfPages(2048, { maximumProcesses: 8, maximumTasks: 16, gpu }) } : {}),
    },
  );
  const count = (): number => output.split("\n").length - 1;
  return {
    host, pid: await pid, exit, stdout: () => output,
    lines: async (more) => {
      const target = count() + more;
      while (count() < target) await new Promise((resolve) => setTimeout(resolve, 5));
    },
  };
}

/** Each thread's counts, in the order printed. */
function counts(output: string, name: string): number[] {
  return output.split("\n").filter((line) => line.startsWith(`${name} `)).map((line) => Number(line.split(" ")[1]));
}

function expectContiguous(output: string): void {
  for (const name of ["main", "worker"]) {
    const seen = counts(output, name);
    expect(seen.length).toBeGreaterThan(0);
    expect(seen, name).toEqual(seen.map((_, index) => index));
  }
}

describe.each([
  ["with the in-thread kernel", true, false],
  ["on the channel alone", false, false],
  ["in a memory group", true, true],
])("a machine freeze %s", (_label, directSyscalls, grouped) => {
  it("parks every thread, runs nothing while frozen, and loses no step after the thaw", async () => {
    const machine = await start(ticker.programPath, [], directSyscalls, grouped);
    try {
      await machine.lines(20);
      for (let round = 0; round < 3; round++) {
        await machine.host.freeze(20_000);
        const frozen = machine.stdout();
        await new Promise((resolve) => setTimeout(resolve, 150));
        expect(machine.stdout()).toBe(frozen);
        await expect(machine.host.freeze(1_000)).rejects.toThrow("a machine freeze is already in progress");
        await machine.host.thaw();
        await machine.lines(20);
      }
      expectContiguous(machine.stdout());
    } finally {
      await machine.host.destroy();
    }
  }, 120_000);

  it("reaches threads blocked without a timeout, and each blocked call runs again unseen", async () => {
    const machine = await start(blocked.programPath, [], directSyscalls, grouped);
    try {
      await machine.lines(1);
      // Let every thread, and the child, block.
      await new Promise((resolve) => setTimeout(resolve, 200));
      await machine.host.freeze(20_000);
      await machine.host.thaw();
      await machine.host.freeze(20_000);
      await machine.host.thaw();
      machine.host.appendStdinData(machine.pid, new TextEncoder().encode("go\n"));
      expect(await machine.exit).toBe(0);
      expect(machine.stdout()).toBe("blocked\nreleased\n");
    } finally {
      await machine.host.destroy();
    }
  }, 120_000);

  it("keeps the deadline of a timed poll that it ends and runs again", async () => {
    const machine = await start(timed.programPath, [], directSyscalls, grouped);
    try {
      await machine.lines(1);
      await new Promise((resolve) => setTimeout(resolve, 200));
      await machine.host.freeze(20_000);
      await new Promise((resolve) => setTimeout(resolve, 1_500));
      await machine.host.thaw();
      expect(await machine.exit).toBe(0);
      const [, result, elapsed] = /^poll (-?\d+) after (\d+)$/m.exec(machine.stdout())!;
      expect(result).toBe("0");
      expect(Number(elapsed)).toBeGreaterThanOrEqual(3_000);
      // A poll that started its timeout again would take 4.7 s or longer.
      expect(Number(elapsed)).toBeLessThan(4_200);
    } finally {
      await machine.host.destroy();
    }
  }, 120_000);

  it("names a thread that makes no syscall, thaws, and leaves the machine running", async () => {
    const machine = await start(ticker.programPath, ["spin"], directSyscalls, grouped);
    try {
      await machine.lines(20);
      await expect(machine.host.freeze(1_000)).rejects.toThrow(
        /machine freeze timed out; threads that did not park: pid=\d+ tid=\d+ \(running\)$/,
      );
      await machine.lines(20);
      expectContiguous(machine.stdout());
      await expect(machine.host.thaw()).rejects.toThrow("the machine is not frozen");
    } finally {
      await machine.host.destroy();
    }
  }, 120_000);

  it("completes when the last thread it waits for ends", async () => {
    const machine = await start(ticker.programPath, ["spin"], directSyscalls, grouped);
    try {
      await machine.lines(20);
      const frozen = machine.host.freeze(20_000);
      expect(await machine.host.signalProcess(machine.pid, 9)).toBe(true);
      await frozen;
      await machine.exit;
      await machine.host.thaw();
    } finally {
      await machine.host.destroy();
    }
  }, 120_000);
});

it("parks a program that flips pages on the GPU display, and it loses no flip", async () => {
  const machine = await start(flipper.programPath, ["120"], true, true, true);
  try {
    await machine.lines(5);
    for (let round = 0; round < 2; round++) {
      await machine.host.freeze(20_000);
      const frozen = machine.stdout();
      await new Promise((resolve) => setTimeout(resolve, 300));
      expect(machine.stdout()).toBe(frozen);
      await machine.host.thaw();
      await machine.lines(5);
    }
    expect(await machine.exit, machine.stdout()).toBe(0);
    expect(machine.stdout()).toContain("kms ok");
    expect(machine.stdout().split("\n").filter((line) => line.startsWith("flip "))).toHaveLength(120);
  } finally {
    await machine.host.destroy();
  }
}, 120_000);
