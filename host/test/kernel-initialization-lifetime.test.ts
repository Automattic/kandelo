import { afterEach, describe, expect, it, vi } from "vitest";

import {
  createWasmPosixKernelTestHarness,
  WasmPosixKernel,
} from "../src/kernel";
import { createKernelScratchTestInstance } from "./support/kernel-scratch-instance";

const emptyModule = new WebAssembly.Module(new Uint8Array([
  0x00, 0x61, 0x73, 0x6d,
  0x01, 0x00, 0x00, 0x00,
]));

function memoryImportModule(pointerWidth: 4 | 8): Uint8Array<ArrayBuffer> {
  return new Uint8Array([
    0x00, 0x61, 0x73, 0x6d, // magic
    0x01, 0x00, 0x00, 0x00, // version
    0x02, 0x08, // import section, eight-byte payload
    0x01, // one import
    0x01, 0x6d, // module "m"
    0x01, 0x6d, // field "m"
    0x02, // memory import
    pointerWidth === 8 ? 0x04 : 0x00, // memory64 flag
    0x02, // minimum two pages, which hold the scratch region
  ]);
}

type TestEngine = {
  compile: (bytes: BufferSource) => Promise<WebAssembly.Module>;
  instantiate: (
    module: WebAssembly.Module,
    imports: WebAssembly.Imports,
  ) => Promise<WebAssembly.Instance>;
};

function kernel(engine: TestEngine): WasmPosixKernel {
  return createWasmPosixKernelTestHarness({
    config: {
      maxWorkers: 1,
      dataBufferSize: 65_536,
      useSharedMemory: true,
    },
    engine,
    initialized: false,
  });
}

function installSuccessfulEngine(
  pointerWidth: 4 | 8,
  implementations: Record<string, unknown>,
  allocator: (capacity: number) => number | bigint,
){
  const compile = vi.fn(async (_bytes: BufferSource) => emptyModule);
  let activeMemory: WebAssembly.Memory | null = null;
  const instantiate = vi.fn(async (
    _module: WebAssembly.Module,
    importObject: WebAssembly.Imports,
  ) => {
    activeMemory = (
      importObject as { env: { memory: WebAssembly.Memory } }
    ).env.memory;
    return createKernelScratchTestInstance(
      pointerWidth,
      activeMemory,
      () => implementations,
      allocator,
      pointerWidth,
      // Expose only the operations modeled by this engine.
      Object.keys(implementations),
    );
  });
  return {
    compile,
    instantiate,
    engine: { compile, instantiate },
    memory: () => {
      if (!activeMemory) throw new Error("kernel memory was not instantiated");
      return activeMemory;
    },
  };
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe("WasmPosixKernel initialization lifetime", () => {
  it.each([4, 8] as const)(
    "a second start leaves a wasm%d kernel as it is",
    async (pointerWidth) => {
      const engine = installSuccessfulEngine(pointerWidth, {},
        () => pointerWidth === 8 ? 4_096n : 4_096);
      const instance = kernel(engine.engine);
      await instance.init(memoryImportModule(pointerWidth));
      const pages = instance.getMemoryPageCount();
      expect(pages).not.toBeNull();
      expect(Object.getOwnPropertyNames(instance)).not.toContain("memory");
      expect(Object.getOwnPropertyNames(instance)).not.toContain("instance");
      expect(Object.getOwnPropertyNames(instance)).not.toContain("rawInstance");
      expect(Object.getOwnPropertyNames(instance)).not.toContain(
        "kernelEntryGate",
      );

      await expect(instance.init(memoryImportModule(pointerWidth)))
        .rejects.toThrow(/already initialized/i);

      expect(engine.compile).toHaveBeenCalledOnce();
      expect(engine.instantiate).toHaveBeenCalledOnce();
      expect(instance.getMemoryPageCount()).toBe(pages);
      expect(instance.getKernelPtrWidth()).toBe(pointerWidth);
    },
  );

  it("rejects a concurrent initializer before it can replace candidate state", async () => {
    let releaseCompile!: (module: WebAssembly.Module) => void;
    const compileGate = new Promise<WebAssembly.Module>((resolve) => {
      releaseCompile = resolve;
    });
    const compile = vi.fn((_bytes: BufferSource) => compileGate);
    const instantiate = vi.fn(async (
      _module: WebAssembly.Module,
      importObject: WebAssembly.Imports,
    ) => {
      const memory = (
        importObject as { env: { memory: WebAssembly.Memory } }
      ).env.memory;
      return createKernelScratchTestInstance(
        4,
        memory,
        () => ({}),
        () => 4_096,
        4,
        [],
      );
    });
    const instance = kernel({ compile, instantiate });

    const first = instance.init(memoryImportModule(4));
    await expect(
      instance.init(memoryImportModule(4)),
    ).rejects.toThrow(/already in progress/i);

    releaseCompile(emptyModule);
    await expect(first).resolves.toBeUndefined();
    expect(compile).toHaveBeenCalledOnce();
    expect(instantiate).toHaveBeenCalledOnce();
    expect(instance.getMemoryPageCount()).not.toBeNull();
  });

  it("clears a failed first instantiation and permits one clean retry", async () => {
    const failure = new Error("synthetic instantiation failure");
    const compile = vi.fn(async (_bytes: BufferSource) => emptyModule);
    let attempt = 0;
    let activeMemory: WebAssembly.Memory | null = null;
    const instantiate = vi.fn(async (
      _module: WebAssembly.Module,
      importObject: WebAssembly.Imports,
    ) => {
      if (attempt++ === 0) throw failure;
      activeMemory = (
        importObject as { env: { memory: WebAssembly.Memory } }
      ).env.memory;
      return createKernelScratchTestInstance(
        8,
        activeMemory,
        () => ({}),
        () => 4_096n,
        8,
        [],
      );
    });
    const instance = kernel({ compile, instantiate });

    await expect(
      instance.init(memoryImportModule(8)),
    ).rejects.toBe(failure);
    expect(instance.getMemoryPageCount()).toBeNull();
    expect(instance.getKernelPtrWidth()).toBe(4);

    await expect(
      instance.init(memoryImportModule(8)),
    ).resolves.toBeUndefined();
    expect(instance.getMemoryPageCount()).toBe(
      activeMemory!.buffer.byteLength / 65_536,
    );
    expect(instance.getKernelPtrWidth()).toBe(8);
    expect(compile).toHaveBeenCalledTimes(2);
    expect(instantiate).toHaveBeenCalledTimes(2);
  });
});
