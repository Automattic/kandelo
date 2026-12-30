/**
 * A program may keep Wasm GC objects as long as it cannot fork: a child would
 * need copies of them (docs/future-improvements.md, "Let programs with Wasm GC
 * objects fork"). apps/browser-demos/test/fork-continuation.spec.ts runs the
 * same program in the browsers.
 */
import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { writeGcProgram } from "./support/gc-program";

const instrumenter = fileURLToPath(new URL("../../tools/bin/wasm-fork-instrument", import.meta.url));

describe("a program with Wasm GC objects", () => {
  let directory = "", programPath = "", forkingPath = "";
  beforeAll(() => {
    directory = mkdtempSync(join(tmpdir(), "kandelo-gc-program-"));
    programPath = join(directory, "gc.wasm");
    forkingPath = join(directory, "gc-fork.wasm");
    writeGcProgram(programPath);
    writeGcProgram(forkingPath, { fork: true });
  });
  afterAll(() => rmSync(directory, { recursive: true, force: true }));

  const run = (path: string) =>
    runCentralizedProgram({ programPath: path, argv: ["gc"], timeout: 30_000, useDefaultRootfs: false });

  it("runs", async () => {
    expect(await run(programPath)).toMatchObject({ exitCode: 42, stderr: "" });
  });

  it("cannot be built if it can fork", () => {
    const { status, stderr } = spawnSync(instrumenter, [forkingPath, "-o", `${forkingPath}.out`], { encoding: "utf8" });
    expect(status).not.toBe(0);
    expect(stderr).toContain("a program with Wasm GC objects cannot fork in Kandelo");
    expect(stderr).toMatch(/the module has the (struct|array) type \d+/);
  });

  it("does not start if it can fork", async () => {
    await expect(run(forkingPath)).rejects.toThrow(/can fork and has Wasm GC objects \(the (struct|array) type \d+\)/);
  });
});
