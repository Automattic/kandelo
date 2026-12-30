import { readFileSync } from "node:fs";

import { describe, expect, it, vi } from "vitest";

import * as browserEntry from "../src/browser";
import { BROWSER_OPTIONS } from "../src/browser-kernel-host";
import { LAZY_FILES, SAVED_COMPUTER, SPAWN_OPTIONS, START_OPTIONS } from "../src/computer";
import * as nodeEntry from "../src/index";
import {
  CentralizedKernelWorker,
  createCentralizedKernelWorkerTestDouble,
} from "../src/kernel-worker";
import {
  createWasmPosixKernelTestHarness,
  WasmPosixKernel,
} from "../src/kernel";
import { NODE_OPTIONS } from "../src/node-kernel-host";

const hiddenKernelNames = [
  "instance",
  "memory",
  "rawInstance",
  "kernelEntryGate",
  "getInstance",
  "getMemory",
  "initWithMemory",
  "buildImportObject",
  "testAuthority",
] as const;

const hiddenWorkerNames = [
  "kernel",
  "kernelEntryGate",
  "kernelInstance",
  "kernelMemory",
  "scratchOffset",
  "scratchRegion",
  "tcpScratchRegion",
  "largeTransferScratchInUse",
  "kernelFatalError",
  "initialized",
  "getKernel",
  "getKernelInstance",
  "_handleSyscallInner",
  "bindKernelTidForChannel",
  "bindKernelTid",
  "getProcessExitSignal",
  "dequeueSignalForDelivery",
  "finishSignalTermination",
  "startTcpListener",
  "handleSyscallWithinKernelEntry",
  "kernelInstanceForEntry",
  "kernelEntryContext",
  "invokeEntryScratchExport",
  "checkedScratchProducerByteLength",
  "rejectScratchTransfer",
  "scalarTransferSyscall",
  "copyFlattenedTransferInput",
  "copyFlattenedTransferOutput",
  "checkedChannelTransferResult",
  "checkedReservedTransferResult",
  "executeMainScratchTransfer",
  "cancelLargeTransferScratch",
  "executeReservedScratchTransfer",
  "handleFlattenedTransfer",
  "handleLargeWrite",
  "handleLargeRead",
  "handleSpawn",
  "launchSpawnedChild",
] as const;

const read = (path: string) => readFileSync(new URL(path, import.meta.url), "utf8");

/** What the porting guide promises to users of the package, by its headings. */
function promised(heading: string): { name: string; where: string }[] {
  const [, rest] = read("../../docs/porting-guide.md").split(`\n### ${heading}\n`);
  return rest!.split("\n### ")[0]!.split("\n").flatMap((line) => {
    const row = /^\| `([^`]+)` \| ([^|]+) \|/.exec(line);
    return row ? [{ name: row[1]!, where: row[2]! }] : [];
  });
}
const promisedPaths = () => [...read("../../docs/porting-guide.md").matchAll(/^\| `wasm-posix-host([^`]*)` \|/gm)]
  .map(([, path]) => `.${path}`);
const names = (rows: { name: string; where: string }[], host: "Node.js" | "browser") =>
  rows.filter(({ where }) => where === "both" || where === host).map(({ name }) => name).sort();

/** All that somebody can do with an object of this class. */
function methods(computer: { prototype: object }): string[] {
  const found = new Set<string>();
  for (let of = computer.prototype; of !== Object.prototype; of = Object.getPrototypeOf(of)) {
    for (const name of Object.getOwnPropertyNames(of)) if (name !== "constructor") found.add(name);
  }
  return [...found].sort();
}

describe("kernel authority boundary", () => {
  it("keeps raw Wasm authority and white-box hooks off production objects", () => {
    const kernel = new WasmPosixKernel({}, {});
    const worker = new CentralizedKernelWorker({}, {});

    for (const name of hiddenKernelNames) {
      expect(name in kernel, `WasmPosixKernel.${name}`).toBe(false);
      expect(Object.getOwnPropertyDescriptor(
        WasmPosixKernel.prototype,
        name,
      )).toBeUndefined();
    }
    for (const name of hiddenWorkerNames) {
      expect(name in worker, `CentralizedKernelWorker.${name}`).toBe(false);
      expect(Object.getOwnPropertyDescriptor(
        CentralizedKernelWorker.prototype,
        name,
      )).toBeUndefined();
    }
  });

  it("ignores properties set on the kernel and its worker from outside", () => {
    const fakeMemory = new WebAssembly.Memory({ initial: 1, maximum: 1 });
    const fakeInstance = { exports: { kernel_create_process: vi.fn(() => 0) } };
    const kernel = new WasmPosixKernel({}, {});
    const worker = new CentralizedKernelWorker({}, {});

    Reflect.set(kernel, "memory", fakeMemory);
    Reflect.set(kernel, "instance", fakeInstance);
    Reflect.set(worker, "initialized", true);
    Reflect.set(worker, "kernelMemory", fakeMemory);
    Reflect.set(worker, "kernelInstance", fakeInstance);

    expect(kernel.getMemoryPageCount()).toBeNull();
    expect(() => worker.createProcess()).toThrow("Kernel not initialized");
    expect(fakeInstance.exports.kernel_create_process).not.toHaveBeenCalled();
  });

  it("rejects subclass prototypes that could override entry-taking methods", () => {
    class SubclassedWorker extends CentralizedKernelWorker {}

    expect(
      () => new SubclassedWorker({}, {}),
    ).toThrow(/subclass|exact CentralizedKernelWorker/i);
  });

  it("limits kernel test authority to one frozen companion", () => {
    const production = new WasmPosixKernel({}, {});
    const harness = createWasmPosixKernelTestHarness({});
    const authority = harness.testAuthority;
    const expectedNames = ["buildImportObject"];

    expect("testAuthority" in production).toBe(false);
    expect(harness).toBeInstanceOf(WasmPosixKernel);
    expect(Object.getOwnPropertyDescriptor(
      harness,
      "testAuthority",
    )).toEqual({
      configurable: false,
      enumerable: false,
      writable: false,
      value: authority,
    });
    expect(Object.isFrozen(authority)).toBe(true);
    expect(Reflect.ownKeys(authority).sort()).toEqual(expectedNames);
    for (const name of expectedNames) {
      expect(Object.getOwnPropertyDescriptor(authority, name)).toEqual({
        configurable: false,
        enumerable: true,
        writable: false,
        value: expect.any(Function),
      });
    }
    for (const name of [
      "instance",
      "memory",
      "kernelEntryGate",
      "scratchRegion",
      "getInstance",
      "getMemory",
    ]) {
      expect(name in authority).toBe(false);
    }
    expect(Reflect.set(authority, "buildImportObject", vi.fn())).toBe(false);
    expect(Reflect.defineProperty(authority, "arbitraryDispatch", {
      value: vi.fn(),
    })).toBe(false);
    expect(Reflect.setPrototypeOf(authority, {})).toBe(false);
    expect(Reflect.get(authority, "arbitraryDispatch")).toBeUndefined();
    expect(harness.getMemoryPageCount()).toBeNull();
  });

  it("limits worker test authority to one frozen exact-method companion", () => {
    const production = new CentralizedKernelWorker({}, {});
    const harness = createCentralizedKernelWorkerTestDouble();
    const authority = harness.testAuthority;
    const expectedNames = [
      "armDirectDoorbellForTest",
      "configureScratchBoundaryHooksForTest",
      "dispatchScratchBoundarySyscallForTest",
      "initializeKernelForTest",
      "processQuiescentEpochForTest",
      "replaceKernelForScratchBoundaryTest",
      "replaceProcessRegistrationForLifecycleTest",
      "replaceTcpScratchForScratchBoundaryTest",
      "settleForTest",
    ];

    expect("testAuthority" in production).toBe(false);
    expect(harness).toBeInstanceOf(CentralizedKernelWorker);
    expect(Object.getOwnPropertyDescriptor(
      harness,
      "testAuthority",
    )).toEqual({
      configurable: false,
      enumerable: false,
      writable: false,
      value: authority,
    });
    expect(Object.getPrototypeOf(authority)).toBeNull();
    expect(Object.isFrozen(authority)).toBe(true);
    expect(Reflect.ownKeys(authority).sort()).toEqual(expectedNames);
    for (const name of expectedNames) {
      expect(Object.getOwnPropertyDescriptor(authority, name)).toEqual({
        configurable: false,
        enumerable: true,
        writable: false,
        value: expect.any(Function),
      });
    }
    for (const name of [
      "instance",
      "memory",
      "kernel",
      "kernelEntryGate",
      "scratchRegion",
      "getInstance",
      "getMemory",
      "arbitraryDispatch",
    ]) {
      expect(name in authority).toBe(false);
    }
    expect(
      Reflect.set(authority, "settleForTest", vi.fn()),
    ).toBe(false);
    expect(Reflect.defineProperty(authority, "arbitraryDispatch", {
      value: vi.fn(),
    })).toBe(false);
    expect(Reflect.setPrototypeOf(authority, {})).toBe(false);
  });

  it("gives with the package what the porting guide lists, and nothing else", () => {
    expect(Object.keys(nodeEntry)).toEqual(["NodeKernelHost"]);
    expect(Object.keys(browserEntry)).toEqual(["BrowserKernel"]);
    expect(names(promised("Methods"), "Node.js")).toEqual(methods(nodeEntry.NodeKernelHost));
    expect(names(promised("Methods"), "browser")).toEqual(methods(browserEntry.BrowserKernel));
    expect(names(promised("Options of the constructor"), "Node.js")).toEqual(Object.keys(NODE_OPTIONS).sort());
    expect(names(promised("Options of the constructor"), "browser")).toEqual(Object.keys(BROWSER_OPTIONS).sort());
    expect(names(promised("Options of `spawn`"), "browser")).toEqual(Object.keys(SPAWN_OPTIONS).sort());
    expect(names(promised("Options of `start`"), "browser")).toEqual([
      ...Object.keys(START_OPTIONS).filter((name) => name !== "lazyFiles" && name !== "savedComputer"),
      ...Object.keys(LAZY_FILES).map((name) => `lazyFiles.${name}`),
      ...Object.keys(SAVED_COMPUTER).map((name) => `savedComputer.${name}`),
    ].sort());

    const types = ["../src/index.ts", "../src/browser.ts"].flatMap((entry) =>
      [...read(entry).matchAll(/^export type \{([^}]+)\}/gm)].flatMap(([, list]) => list!.split(",").map((name) => name.trim())));
    const [, listed] = /The rest are types: ([^.]+)\./.exec(read("../../docs/porting-guide.md"))!;
    expect(listed!.match(/\w+/g)).toEqual([...new Set(types)].sort());

    const paths = Object.keys((JSON.parse(read("../package.json")) as { exports: object }).exports);
    expect(promisedPaths()).toEqual(paths);
  });

  it("puts nothing else on a computer at run time", () => {
    const computer = new nodeEntry.NodeKernelHost();
    expect(Reflect.ownKeys(computer)).toEqual([]);
    const wrong = { maxWorker: 4 } as object;
    expect(() => new nodeEntry.NodeKernelHost(wrong)).toThrow('NodeKernelHost has no option "maxWorker"');
    expect(() => new browserEntry.BrowserKernel(wrong)).toThrow('BrowserKernel has no option "maxWorker"');
  });
});
