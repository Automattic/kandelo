import { describe, expect, it, beforeAll, afterAll } from "vitest";
import { mkdtempSync, writeFileSync, readFileSync, rmSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { captureWasmStackText, createStackCaptureImport, parseWasmStack } from "../src/wasm-stack-capture";
import { describeProgramExtensionFailures } from "../src/program-extensions";
import { artifactPolicyFailures } from "./support/artifact-policy";
import { readWasmFunctionImports, readWasmImportDescriptors } from "../src/constants";
import * as wire from "../src/generated/program-extensions";
import { sha256 } from "@noble/hashes/sha2.js";
const repo = resolve(import.meta.dirname, "../..");
let directory: string, bytes: ArrayBuffer;
beforeAll(() => {
  directory = mkdtempSync(join(tmpdir(), "kandelo-stack-capture-"));
  const source = join(directory, "stack.wat"), output = join(directory, "stack.wasm");
  writeFileSync(source, `(module
    (import "env" "memory" (memory 1))
    (import "${wire.STACK_MODULE}" "${wire.STACK_IMPORT}" (func $capture (param i32 i32 i32) (result i32)))
    (func $inner (param i32) (result i32) local.get 0 i32.const 4096 i32.const 8 call $capture)
    (func $outer (export "run") (param i32) (result i32) local.get 0 call $inner))`);
  execFileSync("wat2wasm", ["--debug-names", source, "-o", output]);
  bytes = Uint8Array.from(readFileSync(output)).buffer;
});
afterAll(() => { if (directory) rmSync(directory, { recursive: true }); });

describe("versioned stack capture", () => {
  it("captures actual Wasm frames and restores V8's stack limit", async () => {
    const memory = new WebAssembly.Memory({ initial: 1 });
    const descriptor = Object.getOwnPropertyDescriptor(Error, "stackTraceLimit");
    const formatter = Object.getOwnPropertyDescriptor(Error, "prepareStackTrace");
    let stack = "";
    const capture = createStackCaptureImport(memory, 4, bytes, () => true, () => { stack = captureWasmStackText(); return stack; });
    const { instance } = await WebAssembly.instantiate(bytes, { env: { memory }, [wire.STACK_MODULE]: { [wire.STACK_IMPORT]: capture } });
    const length = (instance.exports.run as (pointer: number) => number)(1024);
    expect(length, stack).toBeGreaterThan(wire.STACK_HEADER_BYTES);
    const packet = new DataView(memory.buffer, 1024, length);
    expect(packet.getUint32(0, true)).toBe(wire.STACK_MAGIC);
    expect(packet.getUint32(wire.STACK_COUNT_OFFSET, true)).toBe(2);
    let offset = wire.STACK_HEADER_BYTES as number;
    for (const name of ["inner", "outer"]) {
      expect(packet.getUint32(offset + wire.STACK_FRAME_FLAGS_OFFSET, true) & wire.STACK_FRAME_HAS_PC).not.toBe(0);
      const length = packet.getUint32(offset + wire.STACK_FRAME_NAME_LENGTH_OFFSET, true);
      expect(new TextDecoder().decode(new Uint8Array(memory.buffer, 1024 + offset + wire.STACK_FRAME_HEADER_BYTES, length))).toBe(name);
      offset += wire.STACK_FRAME_HEADER_BYTES + length;
    }
    expect(Object.getOwnPropertyDescriptor(Error, "stackTraceLimit")).toEqual(descriptor);
    expect(Object.getOwnPropertyDescriptor(Error, "prepareStackTrace")).toEqual(formatter);
  });
  it("refuses invalid buffer authority before capture and leaves memory alone", () => {
    const memory = new WebAssembly.Memory({ initial: 1 });
    new Uint8Array(memory.buffer).fill(0xa5);
    let calls = 0;
    const capture = createStackCaptureImport(memory, 4, bytes, () => true, () => { calls++; return ""; });
    expect(capture(-1, 128, 8)).toBe(wire.STACK_INVALID_ADDRESS);
    expect(capture(65530, 128, 8)).toBe(wire.STACK_INVALID_ADDRESS);
    expect(capture(0, wire.STACK_MAX_PACKET_BYTES + 1, 8)).toBe(wire.STACK_INVALID_ARGUMENT);
    expect(capture(0, 128, wire.STACK_MAX_FRAMES + 1)).toBe(wire.STACK_INVALID_ARGUMENT);
    expect(calls).toBe(0);
    expect(new Uint8Array(memory.buffer).every(byte => byte === 0xa5)).toBe(true);
  });
  it("keeps ambiguous module ownership unresolved", () => {
    const memory = new WebAssembly.Memory({ initial: 1 });
    const capture = createStackCaptureImport(memory, 4, bytes, () => false, () => "at inner (wasm://wasm/test:wasm-function[1]:0x80)");
    const length = capture(0, 4096, 8);
    const packet = new DataView(memory.buffer, 0, length);
    expect(packet.getUint16(wire.STACK_FLAGS_OFFSET, true) & wire.STACK_FLAG_MODULE_UNRESOLVED).not.toBe(0);
    expect(new Uint8Array(memory.buffer, wire.STACK_MODULE_HASH_OFFSET, 32).every(byte => byte === 0)).toBe(true);
    expect(packet.getUint32(wire.STACK_HEADER_BYTES + wire.STACK_FRAME_FLAGS_OFFSET, true) & wire.STACK_FRAME_HAS_SOURCE).toBe(0);
  });
  it("recognizes observed engine formats without inventing missing PCs", () => {
    const frames = parseWasmStack("at inner (wasm://wasm/a:wasm-function[1]:0x32)\nouter@file:wasm-function[2]:0x37\nthird@wasm-function[3]", 8).frames;
    expect(frames.map(frame => [frame.index, frame.pc])).toEqual([[1,50],[2,55],[3,undefined]]);
  });
  it("requires supported versions and exact pointer-sensitive signatures", () => {
    const imports = readWasmImportDescriptors(bytes), functions = readWasmFunctionImports(bytes);
    expect(describeProgramExtensionFailures(imports, functions, [4])).toEqual([]);
    expect(artifactPolicyFailures(bytes)).toEqual([]);
    expect(describeProgramExtensionFailures(imports, functions, [4], new Set())).not.toEqual([]);
    expect(describeProgramExtensionFailures(imports, functions, [8])).not.toEqual([]);
    expect(describeProgramExtensionFailures(imports.map(entry => entry.module === wire.STACK_MODULE ? { ...entry, module: "kandelo.stack.v3" } : entry), functions, [4])).not.toEqual([]);
    // v2 is a separate version with its own import name.
    const v2 = (module: string, name: string) => [
      imports.map(entry => entry.module === wire.STACK_MODULE ? { ...entry, module, name } : entry),
      functions.map(entry => entry.module === wire.STACK_MODULE ? { ...entry, module, name } : entry),
    ] as const;
    expect(describeProgramExtensionFailures(...v2(wire.STACK2_MODULE, wire.STACK2_IMPORT), [4])).toEqual([]);
    expect(describeProgramExtensionFailures(...v2(wire.STACK2_MODULE, wire.STACK2_IMPORT), [4], new Set([wire.STACK_MODULE]))).not.toEqual([]);
    expect(describeProgramExtensionFailures(...v2(wire.STACK2_MODULE, wire.STACK_IMPORT), [4])).not.toEqual([]);
    expect(describeProgramExtensionFailures(...v2(wire.STACK_MODULE, wire.STACK2_IMPORT), [4])).not.toEqual([]);
    expect(describeProgramExtensionFailures([], [], [4], new Set())).toEqual([]);
  });
  it("resolves source locations from the actual prepared module", () => {
    const llvm = process.env.LLVM_BIN;
    if (!llvm) throw new Error("run this test using scripts/dev-shell.sh");
    const original = join(directory, "linked.wasm"), prepared = join(directory, "prepared.wasm");
    for (const file of ["inner.c", "outer.c"]) writeFileSync(join(directory, file), readFileSync(join(repo, "crates/fork-instrument/tests/fixtures/debug-lines", file)));
    const sourceRoot = execFileSync("pwd", ["-P"], { cwd: directory, encoding: "utf8" }).trim();
    // The test instantiates a freestanding module and supplies its capture import.
    execFileSync(join(llvm, "clang"), ["--target=wasm32-unknown-unknown", "-g", "-O0", "-nostdlib", `-fuse-ld=${join(llvm,"wasm-ld")}`, `-fdebug-prefix-map=${sourceRoot}=/kandelo-debug-fixture`, "-Wl,--no-entry", "-Wl,--export=outer", "-Wl,--import-memory", "inner.c", "outer.c", "-o", original], { cwd: sourceRoot });
    const host = /^host: (.+)$/m.exec(execFileSync("rustc", ["-vV"], { encoding: "utf8" }))![1];
    execFileSync("cargo", ["run", "--quiet", "-p", "fork-instrument", "--target", host, "--bin", "wasm-fork-instrument", "--", original, "-o", prepared, "--entry", "env.capture", "--resume", "replay", "--no-sinks", "--keep-names", "--debug-map"], { cwd: repo, timeout: 300000 });
    const program = Uint8Array.from(readFileSync(prepared)).buffer;
    const memory = new WebAssembly.Memory({ initial: 4 });
    let capturedStack = "";
    const capture = createStackCaptureImport(memory, 4, program, () => true, () => { capturedStack = captureWasmStackText(); return capturedStack; });
    let length = 0;
    const imports: WebAssembly.Imports = { env: { memory, capture: () => { length = capture(1024, 16384, 32); } } };
    const module = new WebAssembly.Module(program);
    for (const entry of WebAssembly.Module.imports(module)) {
      const namespace = imports[entry.module] ??= {};
      if (entry.name in namespace) continue;
      if (entry.kind === "function") namespace[entry.name] = () => { throw new Error(`unexpected ${entry.name}`); };
      else if (entry.kind === "global") namespace[entry.name] = entry.name.includes("generation") ? 0n : 7;
      else if (entry.kind === "table") namespace[entry.name] = new WebAssembly.Table({ element: entry.name === "__wpk_fork_ref_gc_transit" ? "anyref" : "anyfunc", initial: 128 });
      else if (entry.kind === "tag") namespace[entry.name] = new WebAssembly.Tag({ parameters: [] });
      else throw new Error(`unexpected import ${entry.kind}`);
    }
    const instance = new WebAssembly.Instance(module, imports);
    (instance.exports.wpk_fork_module_bootstrap as () => void)();
    (instance.exports.outer as () => void)();
    expect(length).toBeGreaterThan(wire.STACK_HEADER_BYTES);
    const view = new DataView(memory.buffer, 1024, length);
    const sourced: unknown[] = [];
    const observed: unknown[] = [];
    let offset = wire.STACK_HEADER_BYTES as number;
    for (let index = 0; index < view.getUint32(wire.STACK_COUNT_OFFSET, true); index++) {
      const nameLength = view.getUint32(offset + wire.STACK_FRAME_NAME_LENGTH_OFFSET, true);
      const fileLength = view.getUint32(offset + wire.STACK_FRAME_FILE_LENGTH_OFFSET, true);
      observed.push({ index: view.getUint32(offset, true), pc: String(view.getBigUint64(offset + wire.STACK_FRAME_PC_OFFSET, true)), flags: view.getUint32(offset + wire.STACK_FRAME_FLAGS_OFFSET, true), name: new TextDecoder().decode(new Uint8Array(memory.buffer, 1024 + offset + wire.STACK_FRAME_HEADER_BYTES, nameLength)) });
      if (view.getUint32(offset + wire.STACK_FRAME_FLAGS_OFFSET, true) & wire.STACK_FRAME_HAS_SOURCE) {
        const file = new TextDecoder().decode(new Uint8Array(memory.buffer, 1024 + offset + wire.STACK_FRAME_HEADER_BYTES + nameLength, fileLength));
        sourced.push([file, view.getUint32(offset + wire.STACK_FRAME_LINE_OFFSET, true), view.getUint32(offset + wire.STACK_FRAME_COLUMN_OFFSET, true)]);
      }
      offset += wire.STACK_FRAME_HEADER_BYTES + nameLength + fileLength;
    }
    expect(sourced, JSON.stringify({ capturedStack, observed })).toEqual([["/kandelo-debug-fixture/inner.c",4,5],["/kandelo-debug-fixture/outer.c",3,3]]);
  }, 300000);
});

/** One packet as the guest reads it. */
function decode(memory: WebAssembly.Memory, at: number, length: number) {
  const view = new DataView(memory.buffer, at, length);
  const text = (offset: number, size: number) => new TextDecoder().decode(new Uint8Array(memory.buffer, at + offset, size));
  const records = [];
  let offset = wire.STACK_HEADER_BYTES as number;
  for (let index = 0; index < view.getUint32(wire.STACK_COUNT_OFFSET, true); index++) {
    const nameLength = view.getUint32(offset + wire.STACK_FRAME_NAME_LENGTH_OFFSET, true);
    const fileLength = view.getUint32(offset + wire.STACK_FRAME_FILE_LENGTH_OFFSET, true);
    const header = offset + wire.STACK_FRAME_HEADER_BYTES;
    records.push({
      index: view.getUint32(offset, true),
      flags: view.getUint32(offset + wire.STACK_FRAME_FLAGS_OFFSET, true),
      pc: Number(view.getBigUint64(offset + wire.STACK_FRAME_PC_OFFSET, true)),
      at: `${text(header + nameLength, fileLength)}:${view.getUint32(offset + wire.STACK_FRAME_LINE_OFFSET, true)}:${view.getUint32(offset + wire.STACK_FRAME_COLUMN_OFFSET, true)}`,
      name: text(header, nameLength),
    });
    offset = header + nameLength + fileLength;
  }
  expect(offset).toBe(length);
  expect(view.getUint32(0, true)).toBe(wire.STACK_MAGIC);
  expect(view.getUint32(wire.STACK_LENGTH_OFFSET, true)).toBe(length);
  return { version: view.getUint16(wire.STACK_VERSION_OFFSET, true), flags: view.getUint16(wire.STACK_FLAGS_OFFSET, true), records };
}

describe("stack capture version 2", () => {
  // Binaryen 134 output with `c` inlined into `b` inlined into `a`, and the
  // map Binaryen wrote (crates/fork-instrument/tests/source_map_scopes.rs
  // and wasm-debug-breakpoints.test.ts read the same fixture). Function 0
  // at PC 48 is in `c`; at PC 58 it is in `a`'s own code.
  const fixtures = resolve(repo, "crates/fork-instrument/tests/fixtures/source-maps");
  let program: ArrayBuffer;
  beforeAll(() => {
    const wasm = new Uint8Array(readFileSync(join(fixtures, "binaryen-134-three-levels.wasm")));
    const map = readFileSync(join(fixtures, "binaryen-134-three-levels.map"));
    const leb = (value: number) => {
      const bytes: number[] = [];
      do { const byte = value % 128; value = Math.floor(value / 128); bytes.push(byte | (value ? 128 : 0)); } while (value);
      return bytes;
    };
    let position = 8, start = 0, end = 0;
    while (position < wasm.length) {
      const id = wasm[position++];
      let length = 0, shift = 0, byte;
      do { byte = wasm[position++]; length += (byte & 127) * 2 ** shift; shift += 7; } while (byte & 128);
      if (id === 10) { start = position; end = position + length; }
      position += length;
    }
    const header = new Uint8Array(48);
    header.set([75, 68, 66, 71, 2, 0, 0, 0]);
    new DataView(header.buffer).setBigUint64(8, BigInt(start), true);
    header.set(sha256(wasm.subarray(start, end)), 16);
    const name = new TextEncoder().encode("kandelo.debug.lines");
    const payload = [...leb(name.length), ...name, ...header, ...map];
    program = new Uint8Array([...wasm, 0, ...leb(payload.length), ...payload]).buffer;
  });
  const stack = "    at a (wasm://wasm/x:wasm-function[0]:0x30)\n    at a (wasm://wasm/x:wasm-function[0]:0x3a)";
  const SOURCED = wire.STACK_FRAME_HAS_PC | wire.STACK_FRAME_HAS_NAME | wire.STACK_FRAME_HAS_SOURCE | wire.STACK_FRAME_MODULE_KNOWN;
  function captured(version: 1 | 2, capacity: number, maximumFrames: number, known = true) {
    const memory = new WebAssembly.Memory({ initial: 1 });
    const capture = createStackCaptureImport(memory, 4, program, () => known, () => stack, version);
    const length = capture(0, capacity, maximumFrames);
    expect(length).toBeGreaterThanOrEqual(wire.STACK_HEADER_BYTES);
    return decode(memory, 0, length);
  }

  it("writes each inlined function before its engine frame, innermost first", () => {
    const packet = captured(2, wire.STACK_MAX_PACKET_BYTES, 8);
    expect(packet.version).toBe(wire.STACK2_VERSION);
    expect(packet.flags).toBe(0);
    expect(packet.records).toEqual([
      { index: 0, pc: 48, flags: SOURCED | wire.STACK2_FRAME_INLINED, name: "c", at: "c.c:7:6" },
      { index: 0, pc: 48, flags: SOURCED | wire.STACK2_FRAME_INLINED, name: "b", at: "b.c:3:4" },
      // The engine frame's own function, at the call into `b`.
      { index: 0, pc: 48, flags: SOURCED, name: "a", at: "a.c:5:4" },
      { index: 0, pc: 58, flags: SOURCED, name: "a", at: "a.c:6:4" },
    ]);
  });

  it("leaves version 1 one record per engine frame at the innermost position", () => {
    const packet = captured(1, wire.STACK_MAX_PACKET_BYTES, 8);
    expect(packet.version).toBe(wire.STACK_VERSION);
    expect(packet.flags).toBe(0);
    expect(packet.records).toEqual([
      { index: 0, pc: 48, flags: SOURCED, name: "a", at: "c.c:7:6" },
      { index: 0, pc: 58, flags: SOURCED, name: "a", at: "a.c:6:4" },
    ]);
  });

  it("counts records against the frame limit and never splits an engine frame", () => {
    const three = captured(2, wire.STACK_MAX_PACKET_BYTES, 3);
    expect(three.records.map(record => record.name)).toEqual(["c", "b", "a"]);
    expect(three.flags).toBe(wire.STACK_FLAG_TRUNCATED);
    const two = captured(2, wire.STACK_MAX_PACKET_BYTES, 2);
    expect(two.records).toEqual([]);
    expect(two.flags).toBe(wire.STACK_FLAG_TRUNCATED);
    // Version 1 needs only one record per engine frame.
    expect(captured(1, wire.STACK_MAX_PACKET_BYTES, 2)).toMatchObject({ flags: 0, records: [{ pc: 48 }, { pc: 58 }] });
  });

  it("truncates at a whole engine frame when the buffer is full", () => {
    const full = captured(2, wire.STACK_MAX_PACKET_BYTES, 8);
    const encoder = new TextEncoder();
    const bytes = (records: typeof full.records) => records.reduce((total, record) =>
      total + wire.STACK_FRAME_HEADER_BYTES + encoder.encode(record.name).length + encoder.encode(record.at.replace(/:\d+:\d+$/, "")).length, 0);
    const first = wire.STACK_HEADER_BYTES + bytes(full.records.slice(0, 3));
    expect(captured(2, first, 8)).toEqual({ ...full, flags: wire.STACK_FLAG_TRUNCATED, records: full.records.slice(0, 3) });
    expect(captured(2, first - 1, 8)).toEqual({ ...full, flags: wire.STACK_FLAG_TRUNCATED, records: [] });
  });

  it("writes one record per frame when the module is not known", () => {
    const packet = captured(2, wire.STACK_MAX_PACKET_BYTES, 8, false);
    expect(packet.flags).toBe(wire.STACK_FLAG_MODULE_UNRESOLVED);
    const engine = wire.STACK_FRAME_HAS_PC | wire.STACK_FRAME_HAS_NAME;
    expect(packet.records).toEqual([
      { index: 0, pc: 48, flags: engine, name: "a", at: ":0:0" },
      { index: 0, pc: 58, flags: engine, name: "a", at: ":0:0" },
    ]);
  });

  it("is served to a program that imports it", async () => {
    const source = join(directory, "stack2.wat"), output = join(directory, "stack2.wasm");
    writeFileSync(source, `(module
      (import "env" "memory" (memory 1))
      (import "${wire.STACK2_MODULE}" "${wire.STACK2_IMPORT}" (func $capture (param i32 i32 i32) (result i32)))
      (func $inner (param i32) (result i32) local.get 0 i32.const 4096 i32.const 8 call $capture)
      (func $outer (export "run") (param i32) (result i32) local.get 0 call $inner))`);
    execFileSync("wat2wasm", ["--debug-names", source, "-o", output]);
    const bytes = Uint8Array.from(readFileSync(output)).buffer;
    expect(artifactPolicyFailures(bytes)).toEqual([]);
    const memory = new WebAssembly.Memory({ initial: 1 });
    const capture = createStackCaptureImport(memory, 4, bytes, () => true, captureWasmStackText, 2);
    const { instance } = await WebAssembly.instantiate(bytes, { env: { memory }, [wire.STACK2_MODULE]: { [wire.STACK2_IMPORT]: capture } });
    const length = (instance.exports.run as (pointer: number) => number)(1024);
    const packet = decode(memory, 1024, length);
    expect(packet.version).toBe(wire.STACK2_VERSION);
    // Without a debug map each engine frame is one record, as in v1.
    expect(packet.records.map(record => [record.name, record.flags & wire.STACK2_FRAME_INLINED])).toEqual([["inner", 0], ["outer", 0]]);
  });
});
