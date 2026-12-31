import { fstatSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { Worker } from "node:worker_threads";
import { afterAll, beforeAll, beforeEach, expect, it, vi } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { NodeComputer } from "../src/owner/node/computer";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

/** The Workers that this thread made and that have not ended: the kernel's and the supervisor. */
const workers = vi.hoisted(() => ({ alive: [] as unknown[], made: 0, refuse: 0, failToEnd: false }));
vi.mock("node:worker_threads", async (original) => {
  const actual = await original<typeof import("node:worker_threads")>();
  return {
    ...actual,
    Worker: class extends actual.Worker {
      constructor(...how: ConstructorParameters<typeof actual.Worker>) {
        if (++workers.made === workers.refuse) throw new Error("no thread is left");
        super(...how);
        workers.alive.push(this);
        this.on("exit", () => { workers.alive.splice(workers.alive.indexOf(this), 1); });
      }

      async terminate(): Promise<number> {
        const code = await super.terminate();
        if (workers.failToEnd) throw new Error("the end went wrong");
        return code;
      }
    },
  };
});
beforeEach(() => { Object.assign(workers, { alive: [], made: 0, refuse: 0, failToEnd: false }); });

let program: ReturnType<typeof compileSdkFixture>;
beforeAll(() => { program = compileSdkFixture(new URL("./fixtures/hold-file.c", import.meta.url)); }, 600_000);
afterAll(() => program?.cleanup());

function image(): Uint8Array {
  const fs = KandeloImageFs.create();
  for (const directory of ["/bin", "/mnt", "/tmp"]) fs.mkdir(directory, 0o755);
  fs.writeFile("/bin/hold", readFileSync(program.programPath), 0o755);
  return fs.exportImage();
}

it.each([["kernel", 1], ["supervisor", 2]])("a refused Worker for the %s leaves no other behind", async (_whose, refuse) => {
  workers.refuse = refuse;
  const computer = new NodeComputer();
  await expect(computer.start({ from: image() })).rejects.toThrow("no thread is left");
  await computer.destroy();
  expect(workers.alive).toEqual([]);
  // The computer can be started later.
  await computer.start({ from: image() });
  await computer.destroy();
});

it("a computer whose Workers did not end well can start again", async () => {
  const computer = new NodeComputer();
  await computer.start({ from: image() });
  workers.failToEnd = true;
  await computer.destroy();
  workers.failToEnd = false;
  await computer.destroy();
  await computer.start({ from: image() });
  await computer.destroy();
  expect(workers.alive).toEqual([]);
});

it.each([["kernel worker", 0], ["worker supervisor", 1]])("the application hears that the %s ended by itself, and the files that programs held are closed", async (whose, which) => {
  const hostPath = mkdtempSync(join(tmpdir(), "held-"));
  writeFileSync(join(hostPath, "file"), "text");
  const { ino } = statSync(join(hostPath, "file"));
  const held = () => readdirSync("/dev/fd").filter((fd) => {
    try { return fstatSync(Number(fd)).ino === ino; } catch { return false; }
  }).length;
  try {
    const sources: string[] = [];
    let heard = (): void => {};
    const open = new Promise<void>((resolve) => { heard = resolve; });
    const computer = new NodeComputer({ extraMounts: [{ mountPoint: "/mnt/host", hostPath }], onStdout: () => heard(),
      onHostDiagnostic: ({ source }) => sources.push(source) });
    await computer.start({ from: image() });
    const { exit } = await computer.spawn("/bin/hold", ["hold", "/mnt/host/file"]);
    const failed = expect(exit).rejects.toThrow("unexpectedly");
    await open;
    expect(held()).toBe(1);
    await (workers.alive[which] as Worker).terminate();
    await failed;
    await computer.destroy();
    expect(held()).toBe(0);
    expect(sources).toEqual([whose]);
    expect(workers.alive).toEqual([]);
  } finally {
    rmSync(hostPath, { recursive: true, force: true });
  }
}, 60_000);
