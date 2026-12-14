import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

// Count the host's stat calls; everything else is the real `node:fs`.
const calls = vi.hoisted(() => ({ count: 0 }));
vi.mock("node:fs", async (importOriginal) => {
  const actual = await importOriginal<typeof import("node:fs")>();
  const counted = <F extends (...args: any[]) => any>(fn: F): F =>
    ((...args: Parameters<F>) => {
      calls.count++;
      return fn(...args);
    }) as F;
  return {
    ...actual,
    lstatSync: counted(actual.lstatSync),
    statSync: counted(actual.statSync),
  };
});

const { mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } = await import("node:fs");
const { tmpdir } = await import("node:os");
const { join } = await import("node:path");
const { HostFileSystem } = await import("../../src/vfs/host-fs");

describe("HostFileSystem lookup cost", () => {
  let top: string;
  let hostFs: InstanceType<typeof HostFileSystem>;

  beforeEach(() => {
    top = mkdtempSync(join(tmpdir(), "kandelo-host-fs-cost-"));
    mkdirSync(join(top, "a", "b", "c"), { recursive: true });
    writeFileSync(join(top, "a", "b", "c", "file"), "data");
    symlinkSync("file", join(top, "a", "b", "c", "link"));
    hostFs = new HostFileSystem(top, "/mnt");
    // Walk the directories once, as the kernel's lookup of their parents has.
    hostFs.stat("/a/b/c");
  });

  afterEach(() => {
    rmSync(top, { recursive: true, force: true });
  });

  function statCalls(lookup: () => unknown): number {
    calls.count = 0;
    try { lookup(); } catch { /* a failed lookup costs the same calls */ }
    return calls.count;
  }

  // One stat confirms the walked parent is still the directory it was;
  // the walk's stat of the final component is the answer.
  it("stats a file under a walked directory with two host calls", () => {
    expect(statCalls(() => hostFs.lstat("/a/b/c/file"))).toBe(2);
    expect(statCalls(() => hostFs.stat("/a/b/c/file"))).toBe(2);
  });

  it("fails a missing name under a walked directory with two host calls", () => {
    expect(() => hostFs.lstat("/a/b/c/missing")).toThrow(/ENOENT/);
    expect(statCalls(() => hostFs.lstat("/a/b/c/missing"))).toBe(2);
    expect(statCalls(() => hostFs.stat("/a/b/c/missing"))).toBe(2);
  });

  it("stats a walked directory with one host call", () => {
    expect(statCalls(() => hostFs.stat("/a/b/c"))).toBe(1);
  });

  it("still reports a final symlink itself to lstat and its target to stat", () => {
    expect(hostFs.lstat("/a/b/c/link").mode & 0o170000).toBe(0o120000);
    expect(hostFs.stat("/a/b/c/link").size).toBe(4);
  });

  it("asks the host again when a trailing slash changes the lookup", () => {
    expect(() => hostFs.stat("/a/b/c/file/")).toThrow(/ENOTDIR/);
  });
});
