import { describe, expect, it } from "vitest";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { SubkernelLock } from "../src/subkernel";
import { runCentralizedProgram } from "./centralized-test-helper";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "../..");

describe("SubkernelLock", () => {
  it("marks the word held and frees it on release", () => {
    const memory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
    const word = new Int32Array(memory.buffer);
    const lock = new SubkernelLock(memory, 8);

    lock.acquire();
    expect(word[2]).toBe(1);
    lock.release();
    expect(word[2]).toBe(0);
  });

  it("wakes a waiter when a contended word is released", async () => {
    const memory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
    const word = new Int32Array(memory.buffer);
    const lock = new SubkernelLock(memory, 0);
    Atomics.store(word, 0, 2);
    const waiting = Atomics.waitAsync(word, 0, 2);

    lock.release();

    expect(word[0]).toBe(0);
    expect(waiting.async).toBe(true);
    await expect(waiting.value).resolves.toBe("ok");
  });
});

describe("kandelo.syscall.v1", () => {
  it.each([
    ["runs eligible calls on the process Worker", "on", true],
    ["declines every call without a subkernel", "off", false],
  ] as const)("%s", async (_name, mode, experimentalSubkernel) => {
    const result = await runCentralizedProgram({
      programPath: join(repoRoot, "examples/subkernel_syscall_test.wasm"),
      argv: ["subkernel_syscall_test", mode],
      timeout: 30_000,
      experimentalSubkernel,
    });

    expect(result.exitCode, result.stderr).toBe(0);
    expect(result.stdout).toContain("SUBKERNEL_PASS");
    expect(result.stderr).toBe("");
  });
});
