import { Worker } from "node:worker_threads";
import { describe, expect, it } from "vitest";
import {
  classifiedFailureCauseOrFallback,
  classifiedTrapExitStatus,
  classifyWasmCrashSignal,
  hostProcessFailureExitStatus,
  hostProcessFailureSignal,
  importFailureTrap,
  observeWasmIndirectCallTrap,
  signalExitStatus,
  SIGFPE,
  SIGILL,
  SIGKILL,
  SIGSEGV,
  unknownFailureNote,
} from "../src/trap-signals";
import { WASM_INDIRECT_CALL_TRAPS } from "../src/generated/abi";
import { crashSource, engineCrashes } from "./support/engine-crashes";

describe("Wasm trap signal classification", () => {
  // The browser half is apps/browser-demos/test/wasm-trap-signal.spec.ts.
  it("knows every crash of this engine", async () => {
    const worker = new Worker(`${crashSource}
      const { parentPort, workerData } = require("node:worker_threads");
      parentPort.postMessage(workerData.map(crash));
    `, { eval: true, workerData: engineCrashes.map(({ module }) => module) });
    const messages = await new Promise<string[]>((resolve, reject) => {
      worker.once("message", resolve);
      worker.once("error", reject);
    });
    await worker.terminate();
    expect(messages.map((message, at) => ({
      name: engineCrashes[at]!.name, message, signal: classifyWasmCrashSignal(message)?.signum ?? null,
    }))).toEqual(engineCrashes.map(({ name, signal }) => ({ name, message: expect.any(String), signal })));
  });

  it("tells a full stack from a failed platform when an import stops", () => {
    const overflow = new RangeError("Maximum call stack size exceeded");
    expect(importFailureTrap(overflow)).toBe("stack overflow");
    expect(importFailureTrap(new Error("too much recursion"))).toBe("stack overflow");
    const failure = new Error("no such service");
    failure.stack = "Error: no such service\n    at stack overflow";
    expect(importFailureTrap(failure)).toBe("unreachable");
    expect(classifiedTrapExitStatus(importFailureTrap(overflow))).toBe(signalExitStatus(SIGSEGV));
    expect(classifiedTrapExitStatus(importFailureTrap(failure))).toBe(signalExitStatus(SIGILL));
  });

  it("notes a failure it does not know, and only that", () => {
    expect(unknownFailureNote("RuntimeError: unreachable")).toBe("");
    expect(unknownFailureNote("RuntimeError: a new way to say it")).toContain("trap-signals.ts lacks it");
  });

  it("knows the words of engines that no test runs", () => {
    for (const [message, signum] of [
      // Firefox 162 and WebKit 27.2, 2026-12-27.
      ["index out of bounds", SIGSEGV],
      ["unaligned memory access", SIGSEGV],
      ["Unaligned memory access (evaluating 'f()')", SIGSEGV],
      ["invalid conversion to integer", SIGFPE],
      ["Out of bounds Trunc operation (evaluating 'f()')", SIGFPE],
      // V8.
      ["divide result unrepresentable", SIGFPE],
      ["float unrepresentable in integer range", SIGFPE],
    ] as const) {
      expect(classifyWasmCrashSignal(message)?.signum, message).toBe(signum);
    }
  });

  it("maps memory and stack traps to SIGSEGV", () => {
    expect(classifyWasmCrashSignal("RuntimeError: memory access out of bounds")).toMatchObject({
      category: "memory",
      signum: SIGSEGV,
      signalName: "SIGSEGV",
    });
    expect(classifyWasmCrashSignal("RuntimeError: Out of bounds memory access")).toMatchObject({
      category: "memory",
      signum: SIGSEGV,
    });
    expect(
      classifyWasmCrashSignal("RuntimeError: operation does not support unaligned accesses"),
    ).toMatchObject({
      category: "memory",
      signum: SIGSEGV,
    });
    expect(classifyWasmCrashSignal("RangeError: Maximum call stack size exceeded")).toMatchObject({
      category: "stack",
      signum: SIGSEGV,
    });
    expect(classifyWasmCrashSignal("RuntimeError: call stack exhausted")).toMatchObject({
      category: "stack",
      signum: SIGSEGV,
    });
    expect(classifyWasmCrashSignal("InternalError: too much recursion")).toMatchObject({
      category: "stack",
      signum: SIGSEGV,
    });
  });

  it("maps generic Wasm bounds traps to SIGSEGV", () => {
    for (const message of [
      "RuntimeError: index out of bounds",
      "RuntimeError: table index is out of bounds",
      "RuntimeError: Out of bounds call_indirect",
      // WebKit's text for table.get and table.set.
      "RuntimeError: Out of bounds table access (evaluating 'f(a)')",
    ]) {
      expect(classifyWasmCrashSignal(message), message).toMatchObject({
        category: "bounds",
        signum: SIGSEGV,
        signalName: "SIGSEGV",
      });
    }
  });

  it("maps arithmetic traps to SIGFPE", () => {
    for (const message of [
      "RuntimeError: divide by zero",
      "RuntimeError: integer divide by zero",
      "RuntimeError: integer overflow",
      "RuntimeError: remainder by zero",
    ]) {
      expect(classifyWasmCrashSignal(message), message).toMatchObject({
        category: "arithmetic",
        signum: SIGFPE,
        signalName: "SIGFPE",
      });
    }
  });

  it("maps illegal control-flow traps to SIGILL", () => {
    for (const message of [
      "RuntimeError: unreachable",
      "RuntimeError: unreachable executed",
      "RuntimeError: indirect call type mismatch",
      "RuntimeError: null function or function signature mismatch",
      "RuntimeError: call_indirect to a signature that does not match",
      "RuntimeError: call_indirect to a null table entry",
    ]) {
      expect(classifyWasmCrashSignal(message), message).toMatchObject({
        category: "illegal-instruction",
        signum: SIGILL,
        signalName: "SIGILL",
      });
    }
  });

  it("reports a typed observation only for an engine indirect-call trap", () => {
    const { signatureMismatch, nullOrSignatureMismatch } = WASM_INDIRECT_CALL_TRAPS;
    for (const [message, expected] of [
      ["indirect call type mismatch", signatureMismatch],
      ["call_indirect to a signature that does not match", signatureMismatch],
      ["null function or function signature mismatch", nullOrSignatureMismatch],
      ["call_indirect to a null table entry", undefined],
      ["unreachable\nfunction signature mismatch", undefined],
      ["type mismatch", undefined],
    ] as const) {
      expect(observeWasmIndirectCallTrap(new WebAssembly.RuntimeError(message))).toBe(expected);
      expect(observeWasmIndirectCallTrap(new Error(message))).toBeUndefined();
    }
  });

  it("does not classify loader and ABI errors as Wasm trap causes", () => {
    for (const message of [
      "CompileError: WebAssembly.compile(): expected magic word",
      "LinkError: WebAssembly.instantiate(): Import #0 module=\"env\" error",
      "ABI version mismatch: program=1 kernel=2",
    ]) {
      expect(classifyWasmCrashSignal(message), message).toBeNull();
      expect(classifiedTrapExitStatus(message), message).toBeNull();
    }
  });

  it("keeps call_indirect bounds traps separate from null indirect calls", () => {
    const classification = classifyWasmCrashSignal("RuntimeError: Out of bounds call_indirect");
    expect(classification).toMatchObject({
      category: "bounds",
      signum: SIGSEGV,
    });
    expect(classifyWasmCrashSignal("RuntimeError: call_indirect to a null table entry")).toMatchObject({
      category: "illegal-instruction",
      signum: SIGILL,
    });
  });

  it("returns POSIX-style signal exit statuses for classified traps", () => {
    expect(signalExitStatus(SIGILL)).toBe(132);
    expect(signalExitStatus(SIGFPE)).toBe(136);
    expect(signalExitStatus(SIGSEGV)).toBe(139);
    expect(classifiedTrapExitStatus("RuntimeError: divide by zero")).toBe(136);
    expect(classifiedFailureCauseOrFallback("not a wasm trap")).toBe("workerLost");
    expect(classifiedFailureCauseOrFallback("RuntimeError: unreachable")).toBe("illegalInstruction");
  });

  it("reads each cause's signal from the kernel's generated mapping", () => {
    // runtime_core::host_process_failure::signal decides these; the host only
    // reads them to report the status the kernel records.
    expect(hostProcessFailureSignal("workerStartRefused")).toBe(SIGKILL);
    expect(hostProcessFailureExitStatus("workerStartRefused")).toBe(137);
    expect(hostProcessFailureSignal("hostTeardown")).toBe(SIGKILL);
    expect(hostProcessFailureSignal("workerLost")).toBe(SIGSEGV);
    expect(hostProcessFailureSignal("memoryFault")).toBe(SIGSEGV);
    expect(hostProcessFailureSignal("arithmeticTrap")).toBe(SIGFPE);
    expect(hostProcessFailureSignal("illegalInstruction")).toBe(SIGILL);
    expect(classifyWasmCrashSignal("RuntimeError: divide by zero")).toMatchObject({
      cause: "arithmeticTrap",
      signum: SIGFPE,
    });
  });
});
