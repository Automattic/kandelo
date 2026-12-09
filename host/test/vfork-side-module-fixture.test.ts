import { execFileSync } from "node:child_process";
import {
  existsSync,
  mkdtempSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { buildVforkSideModuleFixture } from "./vfork-side-module-fixture";

vi.mock("node:child_process", () => ({ execFileSync: vi.fn() }));

beforeEach(() => {
  vi.mocked(execFileSync).mockReset();
});

function writeToolOutput(args: readonly string[]): Buffer {
  const output = args[args.indexOf("-o") + 1];
  if (!output || !args.includes("-o")) throw new Error("fixture tool needs an output");
  writeFileSync(output, "");
  return Buffer.alloc(0);
}

function withOutputRoot(operation: (outputRoot: string) => void): void {
  const outputRoot = mkdtempSync(join(tmpdir(), "kandelo-vfork-side-test-"));
  try {
    operation(outputRoot);
  } finally {
    rmSync(outputRoot, { recursive: true, force: true });
  }
}

describe("vfork side-module fixture lifecycle", () => {
  it("removes its build directory idempotently", () => {
    // The fork end-to-end suite exercises the compiler and instrumenter.
    // Here the real filesystem operations are the subject of the test.
    vi.mocked(execFileSync).mockImplementation((_command, args) =>
      writeToolOutput(Array.isArray(args) ? args : []));
    withOutputRoot((outputRoot) => {
      const fixture = buildVforkSideModuleFixture({ outputRoot });
      const buildDir = dirname(fixture.programPath);
      expect(existsSync(buildDir)).toBe(true);

      fixture.cleanup();
      expect(existsSync(buildDir)).toBe(false);
      expect(() => fixture.cleanup()).not.toThrow();
      expect(readdirSync(outputRoot)).toEqual([]);
    });
  });

  it("removes its build directory when compilation fails", () => {
    vi.mocked(execFileSync).mockImplementation((_command, args) => {
      writeToolOutput(Array.isArray(args) ? args : []);
      throw new Error("compiler failed after writing an output");
    });
    withOutputRoot((outputRoot) => {
      expect(() => buildVforkSideModuleFixture({ outputRoot }))
        .toThrow("compiler failed after writing an output");
      expect(readdirSync(outputRoot)).toEqual([]);
    });
  });
});
