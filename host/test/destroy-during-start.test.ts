import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { beforeEach, expect, it, vi } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { NodeComputer } from "../src/owner/node/computer";

/** How many Workers this thread has made. */
const made = vi.hoisted(() => ({ count: 0 }));
vi.mock("node:worker_threads", async (original) => {
  const actual = await original<typeof import("node:worker_threads")>();
  return {
    ...actual,
    Worker: class extends actual.Worker {
      constructor(...how: ConstructorParameters<typeof actual.Worker>) {
        super(...how);
        made.count++;
      }
    },
  };
});
beforeEach(() => { made.count = 0; });

function image(): Uint8Array {
  const fs = KandeloImageFs.create();
  for (const directory of ["/bin", "/tmp", "/data"]) fs.mkdir(directory, 0o755);
  fs.writeFile("/data/file", "from the image", 0o644);
  return fs.exportImage();
}

const outcome = (start: Promise<void>) => start.then(() => "started", (error: Error) => error.message);

it("a computer destroyed while it starts makes no Workers, and can start later", async () => {
  const computer = new NodeComputer();
  const start = outcome(computer.start({ from: image() }));
  await computer.destroy();
  expect(await start).toBe("kernel host destroyed");
  expect(made.count).toBe(0);

  await computer.start({ from: image() });
  expect(made.count).toBe(2);
  await computer.destroy();
});

it("destroy() waits for a start that seeds a directory, and ends its helper", async () => {
  const parent = mkdtempSync(join(tmpdir(), "seed-"));
  const hostPath = join(parent, "data");
  const computer = new NodeComputer({ extraMounts: [{ mountPoint: "/data", hostPath, seedFromImage: true }] });
  try {
    const start = outcome(computer.start({ from: image() }));
    await computer.destroy();
    // The helper that reads the image began with the start; the computer itself did not.
    expect(made.count).toBe(2);
    expect(existsSync(hostPath)).toBe(false);
    expect(await start).toBe("kernel host destroyed");
  } finally {
    rmSync(parent, { recursive: true, force: true });
  }
});

it("a second start is refused, also in the same turn", async () => {
  const computer = new NodeComputer();
  const first = computer.start({ from: image() });
  await expect(computer.start({ from: image() })).rejects.toThrow("already running");
  await first;
  await computer.destroy();
  expect(made.count).toBe(2);
});
