import { afterEach, describe, expect, it, vi } from "vitest";
import { compileSyscallSubmitModules } from "../src/program/syscall-submit";

// The kernel worker compiles the memory64 submit module only on an engine
// with memory64 (host/src/program/syscall-submit.ts). Bun's JavaScriptCore has none,
// and its kernel must still start for memory32 programs.
const EMPTY_MODULE = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);
const NOT_A_MODULE = new Uint8Array([0x01, 0x02, 0x03]);

afterEach(() => {
  vi.restoreAllMocks();
});

describe("compileSyscallSubmitModules", () => {
  it("carries no memory64 module on an engine without memory64", () => {
    vi.spyOn(WebAssembly, "validate").mockReturnValue(false);
    const modules = compileSyscallSubmitModules(EMPTY_MODULE, NOT_A_MODULE);
    expect(modules.memory32).toBeInstanceOf(WebAssembly.Module);
    expect(modules.memory64).toBeNull();
  });

  it("still refuses a malformed memory64 module on an engine with memory64", () => {
    vi.spyOn(WebAssembly, "validate").mockReturnValue(true);
    expect(() => compileSyscallSubmitModules(EMPTY_MODULE, NOT_A_MODULE)).toThrow(WebAssembly.CompileError);
  });

  it("finds memory64 on this engine", () => {
    // Node's V8 has memory64; the probe must say so, or every memory64
    // program here would lose its submit module.
    const modules = compileSyscallSubmitModules(EMPTY_MODULE, EMPTY_MODULE);
    expect(modules.memory64).toBeInstanceOf(WebAssembly.Module);
  });
});
