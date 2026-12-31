/**
 * Host-initiated signal delivery: `NodeComputer.signalProcess`.
 *
 * This is the Node half of a capability the browser host exposes identically
 * (`BrowserComputer.signalProcess`), used by the browser demos' dock actions
 * to stop the process holding a single-owner device before relaunching it.
 *
 * Unlike `terminateProcess`, which tears the wasm worker down from the host,
 * this routes through the kernel's SYS_KILL path, so the target's signal
 * disposition applies and the kernel's own exit cleanup runs.
 */
import { describe, it, expect } from "vitest";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { NodeComputer } from "../src/owner/node/computer";
import { findRepoRoot } from "../src/shared/binary-resolver";

const SIGTERM = 15;

function programBytes(name: string): ArrayBuffer {
  const bytes = readFileSync(join(findRepoRoot(), "examples", name));
  return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer;
}

describe("host-initiated signal delivery", () => {
  it("SIGTERM terminates a process blocked in pause()", { timeout: 30_000 }, async () => {
    const exited = new Map<number, number | undefined>();
    const host = new NodeComputer({}, {
      onProcessEvent: (event) => {
        if (event.kind === "exit") exited.set(event.pid, event.exitStatus);
      },
    });
    await host.start({ from: "host" });
    try {
      // signal-wait never exits on its own, so do not wait for its exit.
      const { pid } = await host.spawn(programBytes("signal-wait.wasm"), ["signal-wait"], { stdin: "open" });
      expect(pid).toBeGreaterThan(0);

      // Give the guest time to reach pause().
      await new Promise((r) => setTimeout(r, 300));
      expect(exited.has(pid)).toBe(false);

      // Signal 0 is the POSIX existence probe. It must consult kernel state
      // without applying a disposition or waking the blocked process.
      expect(await host.signalProcess(pid, 0)).toBe(true);
      expect(exited.has(pid)).toBe(false);

      expect(await host.signalProcess(pid, SIGTERM)).toBe(true);

      await expect.poll(() => exited.has(pid), { timeout: 10_000 }).toBe(true);
    } finally {
      await host.destroy();
    }
  });

  it("signalling an unknown pid reports ESRCH rather than pretending", async () => {
    const host = new NodeComputer();
    await host.start({ from: "host" });
    try {
      expect(await host.signalProcess(999_999, SIGTERM)).toBe(false);
      expect(await host.signalProcess(999_999, 0)).toBe(false);
      await expect(host.signalProcess(999_999, 65)).rejects.toThrow(
        "signal failed (errno 22)",
      );
    } finally {
      await host.destroy();
    }
  });
});
