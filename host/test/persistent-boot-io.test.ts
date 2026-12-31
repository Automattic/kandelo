import { mkdirSync, mkdtempSync, readFileSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { getEnvironmentData, setEnvironmentData } from "node:worker_threads";
import type { WorkerOptions } from "node:worker_threads";
import { describe, expect, it, vi } from "vitest";
import { persistentBaseFixture, persistentColdPayloadRange } from "./fixtures/persistent-base-image";

vi.mock("node:worker_threads", async importOriginal => {
  const actual = await importOriginal<typeof import("node:worker_threads")>();
  return { ...actual, Worker: class extends actual.Worker {
    constructor(filename: string | URL, options: WorkerOptions = {}) {
      const inherited = (options.execArgv ?? process.execArgv).filter(argument => argument !== "--experimental-wasm-exnref");
      super(filename, { ...options, execArgv: [...inherited, "--import",
        new URL("./fixtures/persistent-io-preload.mjs", import.meta.url).href] });
    }
  } };
});

import { NodeComputer, internals } from "../src/owner/node/computer";
import { resolveBinary } from "../src/shared/binary-resolver";

const kernelBytes = readFileSync(resolveBinary("kernel.wasm"));

describe("the physical reads of a saved computer", () => {
  it("are little more than what is asked for", async () => {
    const directory = mkdtempSync(join(tmpdir(), "kandelo-file-read-io-"));
    const previous = getEnvironmentData("kandelo-persistent-io-probe");
    let host: NodeComputer | undefined;
    try {
      const fixture = await persistentBaseFixture(directory, 8 * 1024 * 1024 + 17);
      const disk = join(directory, "computer.g0.volume");
      const counts = new SharedArrayBuffer(32);
      const values = new BigUint64Array(counts);
      setEnvironmentData("kandelo-persistent-io-probe", { counts, path: disk, guard: { start: 0, end: 0 } });
      host = new NodeComputer({ maxProgramMemoryBytes: 64 * 1024 * 1024 }, { kernelMaxPages: 1024 });
      await host.start({
        from: { file: fixture.path },
        kernel: kernelBytes.buffer.slice(kernelBytes.byteOffset, kernelBytes.byteOffset + kernelBytes.byteLength) as ArrayBuffer,
        savedComputer: { name: join(directory, "computer") },
      });
      values.fill(0n);
      const offset = 5 * 1024 * 1024 + 37;
      const length = 1024 * 1024 - 257;
      const actual = await internals(host).readFileRangeFromVfs("/large", offset, length);
      const bytes = Number(Atomics.load(values, 0));
      const calls = Number(Atomics.load(values, 1));
      console.log("persistent positioned physical reads", JSON.stringify({ offset, length, bytes, calls }));
      expect(actual).toEqual(fixture.content.subarray(offset, offset + length));
      expect(bytes).toBeGreaterThan(0);
      expect(bytes).toBeLessThan(length * 5);
      expect(Number(Atomics.load(values, 2))).toBeLessThanOrEqual(65536);
      expect(await internals(host).getKernelMemoryPages()).toBeLessThanOrEqual(1024);
    } finally {
      await host?.destroy();
      setEnvironmentData("kandelo-persistent-io-probe", previous);
      rmSync(directory, { recursive: true, force: true });
    }
  }, 180_000);

  it("leave the contents of files alone at a start", async () => {
    const directory = mkdtempSync(join(tmpdir(), "kandelo-boot-io-"));
    const previous = getEnvironmentData("kandelo-persistent-io-probe");
    const measurements: Array<{ contentBytes: number; physicalBytes: number; bytes: number; calls: number; maxRequest: number; touchedPayload: boolean }> = [];
    try {
      for (const contentBytes of [512 * 1024, 32 * 1024 * 1024]) {
        const stage = join(directory, String(contentBytes));
        mkdirSync(stage);
        const fixture = await persistentBaseFixture(stage, contentBytes);
        const counts = new SharedArrayBuffer(32);
        const values = new BigUint64Array(counts);
        const disk = join(stage, "computer.g0.volume");
        const boot = async (existing: boolean) => {
          const host = new NodeComputer({
            maxProgramMemoryBytes: 64 * 1024 * 1024,
          }, {
            kernelMaxPages: 1024,
          });
          try { await host.start({
            from: { file: fixture.path },
            kernel: kernelBytes.buffer.slice(kernelBytes.byteOffset, kernelBytes.byteOffset + kernelBytes.byteLength) as ArrayBuffer,
            savedComputer: { name: join(stage, "computer"), mustExist: existing },
          }); }
          catch (error) { await host.destroy(); throw error; }
          return host;
        };
        const first = await boot(false);
        try { await first.writeFileToVfs("/state", new TextEncoder().encode("persisted"), 0o640); }
        finally { await first.destroy(); }
        setEnvironmentData("kandelo-persistent-io-probe", { counts, path: disk, guard: persistentColdPayloadRange(disk, fixture.content) });
        const second = await boot(true);
        try {
          expect(new TextDecoder().decode((await second.readFileFromVfs("/state"))!)).toBe("persisted");
          measurements.push({ contentBytes, physicalBytes: statSync(disk).size,
            bytes: Number(Atomics.load(values, 0)), calls: Number(Atomics.load(values, 1)), maxRequest: Number(Atomics.load(values, 2)),
            touchedPayload: Atomics.load(values, 3) !== 0n });
        } finally { await second.destroy(); }
      }
      const [small, large] = measurements;
      expect(small.bytes).toBeGreaterThan(0);
      expect(large.bytes).toBeGreaterThan(0);
      expect(large.bytes).toBeLessThan(large.physicalBytes / 4);
      // In a small one, a read of metadata reads what lies next to it too.
      expect(large.touchedPayload).toBe(false);
      expect(large.maxRequest).toBeLessThanOrEqual(65536);
      console.log("persistent boot physical reads", JSON.stringify({ measurements }));
    } finally {
      setEnvironmentData("kandelo-persistent-io-probe", previous);
      rmSync(directory, { recursive: true, force: true });
    }
  }, 180_000);
});
