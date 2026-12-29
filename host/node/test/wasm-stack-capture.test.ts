import { describe, expect, it, beforeAll, afterAll } from "vitest";
import { mkdtempSync, writeFileSync, readFileSync, rmSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { captureWasmStackText, createStackCaptureImport, type NameStack } from "../../src/wasm-stack-capture";
import { artifactPolicyFailures } from "../../test/support/artifact-policy";
import * as wire from "../../src/generated/program-extensions";
import { ForkResumeServiceClient, ForkResumeServiceHost } from "../../src/fork-resume-service";
import { createNodeForkResumeServiceWorker } from "../src/fork-resume-service-node";
import { runCentralizedProgram } from "../../test/centralized-test-helper";
import { compileSdkFixture } from "../../test/support/compile-sdk-fixture";
import { kernelForkResumeModule, kernelWasmReader } from "../../test/support/syscall-submit-module";
const repo = resolve(import.meta.dirname, "../../..");
const [generator, { module: reader }] = await Promise.all([kernelForkResumeModule(), kernelWasmReader()]);
const service = new ForkResumeServiceHost(createNodeForkResumeServiceWorker, () => generator, () => reader);
const connect = () => new ForkResumeServiceClient((port, response) => service.connect({ port, response }), service.status);
let programs = 0;
/** As a Worker of `program` has it. */
function namer(program: ArrayBuffer, client = connect(), key = `${programs++}`): NameStack {
  return (stack) => client.namedStack({ ...stack, key }, () => program);
}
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
afterAll(() => { service.terminate(); if (directory) rmSync(directory, { recursive: true }); });

describe("versioned stack capture", () => {
  it("captures actual Wasm frames and restores V8's stack limit", async () => {
    const memory = new WebAssembly.Memory({ initial: 1 });
    const descriptor = Object.getOwnPropertyDescriptor(Error, "stackTraceLimit");
    const formatter = Object.getOwnPropertyDescriptor(Error, "prepareStackTrace");
    let stack = "";
    const capture = createStackCaptureImport(memory, 4, namer(bytes), () => true, () => { stack = captureWasmStackText(); return stack; });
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
    const capture = createStackCaptureImport(memory, 4, namer(bytes), () => true, () => { calls++; return ""; });
    expect(capture(-1, 128, 8)).toBe(wire.STACK_INVALID_ADDRESS);
    expect(capture(65530, 128, 8)).toBe(wire.STACK_INVALID_ADDRESS);
    expect(capture(0, wire.STACK_MAX_PACKET_BYTES + 1, 8)).toBe(wire.STACK_INVALID_ARGUMENT);
    expect(capture(0, 128, wire.STACK_MAX_FRAMES + 1)).toBe(wire.STACK_INVALID_ARGUMENT);
    expect(calls).toBe(0);
    expect(new Uint8Array(memory.buffer).every(byte => byte === 0xa5)).toBe(true);
  });
  it("keeps ambiguous module ownership unresolved", () => {
    const memory = new WebAssembly.Memory({ initial: 1 });
    const capture = createStackCaptureImport(memory, 4, namer(bytes), () => false, () => "at inner (wasm://wasm/test:wasm-function[1]:0x80)");
    const length = capture(0, 4096, 8);
    const packet = new DataView(memory.buffer, 0, length);
    expect(packet.getUint16(wire.STACK_FLAGS_OFFSET, true) & wire.STACK_FLAG_MODULE_UNRESOLVED).not.toBe(0);
    expect(new Uint8Array(memory.buffer, wire.STACK_MODULE_HASH_OFFSET, 32).every(byte => byte === 0)).toBe(true);
    expect(packet.getUint32(wire.STACK_HEADER_BYTES + wire.STACK_FRAME_FLAGS_OFFSET, true) & wire.STACK_FRAME_HAS_SOURCE).toBe(0);
  });
  it("asks for a program only when it has read another one since", () => {
    const text = "at x (wasm://wasm/a:wasm-function[1]:0x1)";
    const stack = { text, known: true, version: 2, capacity: 4096, maximumFrames: 8 } as const;
    let given = 0;
    const [one, two] = [connect(), connect()];
    const ask = (client: ForkResumeServiceClient, key: string, program = bytes) =>
      client.namedStack({ ...stack, key }, () => { given++; return program; });
    const first = ask(one, "a");
    expect([ask(two, "a"), ask(one, "a")]).toEqual([first, first]);
    expect(given).toBe(1);
    ask(two, "b");
    expect(ask(one, "a")).toEqual(first);
    expect(given).toBe(3);
    // A program that cannot be read is an error, and does no harm.
    expect(() => ask(one, "c", new ArrayBuffer(8))).toThrow(/malformed/);
    expect(ask(two, "a")).toEqual(first);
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
    const capture = createStackCaptureImport(memory, 4, namer(program), () => true, () => { capturedStack = captureWasmStackText(); return capturedStack; });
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

describe("stack capture version 2", () => {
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
    const capture = createStackCaptureImport(memory, 4, namer(bytes), () => true, captureWasmStackText, 2);
    const { instance } = await WebAssembly.instantiate(bytes, { env: { memory }, [wire.STACK2_MODULE]: { [wire.STACK2_IMPORT]: capture } });
    const length = (instance.exports.run as (pointer: number) => number)(1024);
    const packet = new DataView(memory.buffer, 1024, length);
    expect(packet.getUint16(wire.STACK_VERSION_OFFSET, true)).toBe(wire.STACK2_VERSION);
    expect(packet.getUint32(wire.STACK_COUNT_OFFSET, true)).toBe(2);
  });
});

describe("many programs that capture their stack", () => {
  // The Chromium limit that this is about: apps/browser-demos/test/stack-capture.spec.ts.
  let program: ReturnType<typeof compileSdkFixture>;
  beforeAll(() => {
    program = compileSdkFixture(new URL("../../test/fixtures/stack-capture-many.c", import.meta.url),
      ["-Wl,--keep-section=name"], { forkInstrument: true, forkInstrumentArgs: ["--keep-names"] });
  }, 120_000);
  afterAll(() => program?.cleanup());
  it.each([["after", 20], ["together", 20], ["threads", 40]])("%s: %i", async (how, count) => {
    const { exitCode, stdout, stderr } = await runCentralizedProgram({
      programPath: program.programPath, argv: ["stack-capture-many", how, `${count}`], timeout: 60_000,
    });
    expect(stdout, stderr).toBe(`${how}: ${count} of ${count}\n`);
    expect(exitCode).toBe(0);
  }, 90_000);
});
