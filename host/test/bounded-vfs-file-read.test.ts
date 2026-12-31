import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { getEnvironmentData, setEnvironmentData } from "node:worker_threads";
import type { WorkerOptions } from "node:worker_threads";
import { expect, it, vi } from "vitest";
import { hostFileReadImage } from "./fixtures/host-file-read-image";
import { resolveBinary } from "../src/shared/binary-resolver";

vi.mock("node:worker_threads", async importOriginal => {
  const actual = await importOriginal<typeof import("node:worker_threads")>();
  return { ...actual, Worker: class extends actual.Worker {
    constructor(filename: string | URL, options: WorkerOptions = {}) {
      const inherited = (options.execArgv ?? process.execArgv).filter(argument => argument !== "--experimental-wasm-exnref");
      super(filename, { ...options, execArgv: [...inherited, "--import",
        new URL("./fixtures/short-file-read-preload.mjs", import.meta.url).href] });
    }
  } };
});

import { NodeComputer, internals } from "../src/owner/node/computer";

const kernelBytes = readFileSync(resolveBinary("kernel.wasm"));

it("bounds whole-file reads without truncating links, short reads or executable loading", async () => {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-read-budget-"));
  const previous = getEnvironmentData("kandelo-short-file-read");
  let active: NodeComputer | undefined;
  try {
    const fixture = hostFileReadImage(directory);
    const foreign = join(directory, "foreign");
    mkdirSync(foreign);
    const shortFile = join(foreign, "short");
    writeFileSync(shortFile, new Uint8Array(0));
    const counts = new SharedArrayBuffer(16);
    const measured = new Int32Array(counts);
    setEnvironmentData("kandelo-short-file-read", { path: shortFile, bytes: fixture.value, counts });
    const boot = async (existing: boolean) => {
      active = new NodeComputer({
        maxProgramMemoryBytes: 64 * 1024 * 1024,
        maxWorkers: 1,
        extraMounts: [{ mountPoint: "/foreign", hostPath: foreign }],
      }, {
        kernelMaxPages: 1024,
        maxVfsFileReadBytes: 1024,
      });
      await active.start({
        from: { file: fixture.path },
        kernel: kernelBytes.buffer.slice(kernelBytes.byteOffset, kernelBytes.byteOffset + kernelBytes.byteLength) as ArrayBuffer,
        savedComputer: { name: join(directory, "journal"), mustExist: existing },
      });
      return active;
    };
    const first = await boot(false);
    expect(await first.readFileFromVfs("/a")).toEqual(fixture.value);
    const foreignValue = await first.readFileFromVfs("/foreign/short");
    expect(Atomics.load(measured, 0)).toBe(1);
    expect(Atomics.load(measured, 1)).toBe(0);
    expect(Atomics.load(measured, 2)).toBeGreaterThan(1);
    expect(Atomics.load(measured, 3)).toBeGreaterThan(0);
    expect(foreignValue).toEqual(fixture.value);
    console.log("bounded file-read transport", JSON.stringify({ growths: Atomics.load(measured, 0),
      sizeBeforeRead: Atomics.load(measured, 1), shortReads: Atomics.load(measured, 2) }));
    expect(await first.readFileFromVfs("/empty")).toHaveLength(0);
    expect(await first.readFileFromVfs("/absent")).toBeNull();
    expect(await first.readFileFromVfs("/bin")).toBeNull();
    await expect(first.readFileFromVfs("/blocked")).rejects.toThrow(
      /rootfs read failed: \/blocked \(errno 27\): .*1024-byte memory allowance/,
    );
    expect(await internals(first).readFileRangeFromVfs("/blocked", 0, fixture.large.length)).toEqual(fixture.large);
    await expect(first.readFileFromVfs("/bin/probe")).rejects.toThrow(
      /rootfs read failed: \/bin\/probe \(errno 27\): .*1024-byte memory allowance/,
    );
    const process = await first.spawn("/bin/probe", ["persistence-overwrite"]);
    expect(await process.exit).toBe(0);
    expect(new TextDecoder().decode((await first.readFileFromVfs("/state"))!)).toBe("XYcdefgh");
    await first.destroy();
    expect(first.getPersistenceShutdownFailure()).toBeNull();
    active = undefined;
    const second = await boot(true);
    expect(new TextDecoder().decode((await second.readFileFromVfs("/state"))!)).toBe("XYcdefgh");
    expect(await second.readFileFromVfs("/a")).toEqual(fixture.value);
    await second.destroy();
    expect(second.getPersistenceShutdownFailure()).toBeNull();
    active = undefined;
  } finally {
    await active?.destroy();
    setEnvironmentData("kandelo-short-file-read", previous);
    rmSync(directory, { recursive: true, force: true });
  }
}, 120_000);
