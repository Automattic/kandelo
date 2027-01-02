import {
  WorkerLibraries, type GuestLocalFunctionBinding, type GuestModuleBindings, type LibraryChanges, type LibraryOptions, type LoadedLibrary,
} from "../../src/program/dylink";
import { LOADER_BIND_DIRECT } from "../../src/generated/program-extensions";
import { readLibrary } from "./wasm-reader";

/**
 * A process whose threads load libraries without a kernel and without libc, for
 * tests of `src/program/dylink.ts`. Memory is mapped upward from byte 1024. Libraries
 * have plain names, and are numbered from 1 as libc and the kernel do.
 */
export function loaderProcess(
  { memory, ptrWidth = 4, next = 1024 }: { memory?: WebAssembly.Memory; ptrWidth?: 4 | 8; next?: number } = {},
) {
  const shared = memory ?? new WebAssembly.Memory((ptrWidth === 8
    ? { initial: 1n, maximum: 100n, shared: true, address: "i64" }
    : { initial: 1, maximum: 100, shared: true }) as unknown as WebAssembly.MemoryDescriptor);
  const mapped = new Map<number, number>();
  const unmapped: number[] = [];
  const images = new Map<number, Uint8Array>();
  let count = 0, threads = 0;

  const thread = (more: Partial<LibraryOptions> = {}, program: Readonly<Record<string, Function>> = {}) => {
    const loaded: string[] = [], blocks = 512 + 8 * threads++;
    /** What libc would choose: the program's function, else the first library's. */
    const bindings: LibraryOptions["bindings"] = (name, rows): GuestModuleBindings => {
      const functions = new Map<string, Map<string, Function>>();
      const localFunctions = new Map<string, Map<string, GuestLocalFunctionBinding>>(), providers = new Set<string>();
      for (const row of rows) {
        if ((row.kind & 0x7f) !== LOADER_BIND_DIRECT) continue;
        const provider = loaded.find((other) => other !== name && libraries.get(other)?.instance.exports[row.name]);
        const value = program[row.name] ?? (provider && libraries.get(provider)!.instance.exports[row.name]);
        if (typeof value !== "function") continue;
        if (!program[row.name]) providers.add(provider!);
        if (!functions.has(row.module)) functions.set(row.module, new Map());
        functions.get(row.module)!.set(row.name, value);
      }
      return { functions, localFunctions, globals: new Map(), providers };
    };
    const options: LibraryOptions = {
      memory: shared, ptrWidth, bindings, readLibrary,
      table: new WebAssembly.Table({ initial: 1, element: "anyfunc" }),
      stackPointer: new WebAssembly.Global({ value: "i32", mutable: true }, 65536),
      programExports: {},
      dependencies: () => [],
      path: (name) => name,
      map(bytes, align) {
        const address = Math.ceil(next / align) * align;
        next = address + bytes;
        mapped.set(address, bytes);
        return { address, mapping: { address, bytes } };
      },
      unmap({ address }) {
        if (!mapped.delete(address)) throw new Error(`nothing is mapped at ${address}`);
        unmapped.push(address);
      },
      threadBlocks: () => blocks,
      ...more,
    };
    const libraries = new WorkerLibraries(options);
    const load = (name: string, bytes: Uint8Array): LoadedLibrary => {
      const { library, bytes: made } = libraries.load({ name, recordGeneration: count + 1 }, bytes);
      loaded.push(name);
      library.number = ++count;
      images.set(count, made);
      return library;
    };
    return { options, libraries, load };
  };

  /** What the kernel tells a thread that has none of them. */
  const list = (...libraries: readonly LoadedLibrary[]): LibraryChanges => ({
    numbers: new Set(libraries.map(({ number }) => number!)),
    libraries: libraries.map(({ name, number, recordGeneration, memoryBase, mapping, tableBase, tlsBase }) => ({
      name, number: number!, recordGeneration, memoryBase, mapping, tableBase, tlsBase, moduleBytes: images.get(number!)!,
    })),
  });

  /** A fork child's process. */
  const copy = () => {
    const child = loaderProcess({ ptrWidth, next });
    new Uint8Array(child.memory.buffer).set(new Uint8Array(shared.buffer));
    for (const [address, bytes] of mapped) child.mapped.set(address, bytes);
    return child;
  };

  return { memory: shared, mapped, unmapped, thread, list, copy };
}
