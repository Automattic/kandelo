import { describe, expect, it } from "vitest";
import { ActiveComputer } from "../src/kernel-host";
import type { KernelLike, ComputerProgress } from "../src/kernel-host";

function loadingImage(overrides: Partial<ComputerProgress> = {}): ComputerProgress {
  return {
    phase: "image",
    label: "wordpress-sqlite.kandelo-disk",
    completed: 1024,
    total: 4096,
    unit: "bytes",
    status: "loading",
    ...overrides,
  };
}

function unloading(overrides: Partial<ComputerProgress> = {}): ComputerProgress {
  return {
    phase: "destroying",
    label: "Bare shell",
    completed: 3,
    total: 7,
    totalProvisional: true,
    unit: "processes",
    status: "loading",
    ...overrides,
  };
}

function stubKernel(): KernelLike {
  return {} as KernelLike;
}

describe("ActiveComputer computer progress", () => {
  it("reports nothing before a switch starts", () => {
    expect(new ActiveComputer().getComputerProgress()).toBeNull();
  });

  it("carries image progress in bytes", () => {
    const host = new ActiveComputer({ status: "booting" });
    host.setComputerProgress(loadingImage());
    expect(host.getComputerProgress()).toEqual(loadingImage());
  });

  it("keeps decompression separate and copies its counters", () => {
    const host = new ActiveComputer({ status: "booting" });
    const progress = loadingImage({
      operation: "download",
      decompression: { completed: 8192, status: "loading" },
    });
    host.setComputerProgress(progress);
    progress.decompression!.completed = 0;
    const stored = host.getComputerProgress()!;
    expect(stored.completed).toBe(1024);
    expect(stored.decompression?.completed).toBe(8192);
    stored.decompression!.completed = 1;
    expect(host.getComputerProgress()?.decompression?.completed).toBe(8192);
  });

  it("carries teardown progress in processes", () => {
    const host = new ActiveComputer({ status: "running" });
    host.setComputerProgress(unloading());
    expect(host.getComputerProgress()).toEqual(unloading());
  });

  it("keeps a provisional total distinguishable from a final one", () => {
    const host = new ActiveComputer({ status: "running" });
    host.setComputerProgress(unloading({ totalProvisional: true }));
    expect(host.getComputerProgress()?.totalProvisional).toBe(true);
    host.setComputerProgress(unloading({
      completed: 9, total: 9, totalProvisional: false,
    }));
    expect(host.getComputerProgress()?.totalProvisional).toBe(false);
  });

  it("treats an absent total as indeterminate", () => {
    // Review Focus 1: a teardown with nothing to reap must not read as 100%.
    const host = new ActiveComputer({ status: "running" });
    host.setComputerProgress(unloading({ completed: 0, total: undefined }));
    expect(host.getComputerProgress()?.total).toBeUndefined();
  });

  it("fans out each update to subscribers", () => {
    const host = new ActiveComputer({ status: "booting" });
    const seen: Array<ComputerProgress | null> = [];
    host.subscribeComputerProgress((p) => seen.push(p));
    host.setComputerProgress(loadingImage({ completed: 1024 }));
    host.setComputerProgress(loadingImage({ completed: 2048 }));
    expect(seen.map((p) => p?.completed)).toEqual([1024, 2048]);
  });

  it("stops notifying an unsubscribed listener", () => {
    const host = new ActiveComputer({ status: "booting" });
    const seen: Array<ComputerProgress | null> = [];
    const off = host.subscribeComputerProgress((p) => seen.push(p));
    off();
    host.setComputerProgress(loadingImage());
    expect(seen).toEqual([]);
  });

  it("survives attachKernel, which clears the kernel-lifecycle ledger", () => {
    const host = new ActiveComputer({ status: "booting" });
    host.setComputerProgress(loadingImage({ status: "complete" }));
    host.attachKernel(stubKernel());
    expect(host.getComputerProgress()).toEqual(loadingImage({ status: "complete" }));
  });

  it("survives the whole teardown, when status is still running", () => {
    // Teardown publishes while the outgoing computer is still `running`; the
    // clear must not fire until the switch finishes.
    const host = new ActiveComputer({ status: "running" });
    host.setComputerProgress(unloading());
    host.setStatus("booting");
    expect(host.getComputerProgress()).toEqual(unloading());
  });

  it("clears once the computer finishes booting", () => {
    const host = new ActiveComputer({ status: "booting" });
    const seen: Array<ComputerProgress | null> = [];
    host.subscribeComputerProgress((p) => seen.push(p));
    host.setComputerProgress(loadingImage());
    host.setStatus("running");
    expect(host.getComputerProgress()).toBeNull();
    expect(seen.at(-1)).toBeNull();
  });

  it("stores only scalars, so no computer memory is retained", () => {
    const host = new ActiveComputer({ status: "booting" });
    host.setComputerProgress(loadingImage());
    for (const value of Object.values(host.getComputerProgress()!)) {
      expect(["string", "number", "boolean"]).toContain(typeof value);
    }
  });
});
