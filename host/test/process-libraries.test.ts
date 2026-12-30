import { describe, expect, it } from "vitest";
import type { DylinkForkLibraryState } from "../src/program/dylink";
import { LIBRARIES_OP as OP } from "../src/generated/abi";
import { createLibraryImage, installLibraryImages } from "../src/program/library-image";
import { LibraryReplica, type LibraryList } from "../src/program/process-libraries";
import { libraryListFixture } from "./support/library-list";

const bytes = (value: number, length = 24): Uint8Array => new Uint8Array(length).fill(value);
const library = (name: string, value: number, more: Partial<DylinkForkLibraryState> = {}): DylinkForkLibraryState => ({
  name, moduleBytes: bytes(value), memoryBase: value * 65536, tableBase: value, globalVisibility: false, ...more,
});
/** Without what is only absent. */
const plain = ({ libraries, transactions }: LibraryList) => JSON.parse(JSON.stringify({
  libraries: libraries.map(({ digest: _, moduleBytes, ...state }) => ({ ...state, moduleBytes: [...moduleBytes] })),
  transactions: transactions!.map(({ digest: _, moduleBytes, ...state }) => ({ ...state, moduleBytes: [...moduleBytes] })),
}));

describe("the list of a process's libraries", () => {
  it("reaches another Worker as it was told", () => {
    const { worker } = libraryListFixture();
    const [one, other] = [worker(), worker()];
    const list = {
      nextHandle: 5,
      libraries: [
        library("/lib/liba.so", 1, { handle: 2, refCount: 3, activationId: 7, tlsBase: 4096, globalVisibility: true, committedGlobalRoot: true }),
        library("/lib/größe.so", 2, {
          // libc's names for its libraries begin with a zero.
          providerDependencies: ["/lib/liba.so", "\0ü/2"],
          allocations: [{ address: 65544, size: 90, mappingAddress: 65536, mappingSize: 131072 }],
          initialization: { transactionToken: 9, stage: "relocations", tableIndex: 12 },
        }),
      ],
      transactions: [{ token: 9, name: "/lib/größe.so", moduleBytes: bytes(2), globalVisibility: true }],
    };
    expect(one.sync(list)).toEqual({ generation: 1, tableChanged: false });
    expect(other.generation()).toBe(1);
    const read = other.read();
    expect(read).toMatchObject({ generation: 1, nextHandle: 5, savedTable: 0, tableChanges: [] });
    expect(plain(read)).toEqual({
      libraries: [
        { ...list.libraries[0], moduleBytes: [...bytes(1)], providerDependencies: [], allocations: [] },
        { ...list.libraries[1], moduleBytes: [...bytes(2)] },
      ],
      transactions: [{ ...list.transactions[0], moduleBytes: [...bytes(2)] }],
    });
  });

  it("keeps bytes in the process only for a Worker without the image", () => {
    const { worker, allocated } = libraryListFixture();
    const libraries = worker();
    const module = new WebAssembly.Module(Uint8Array.of(0, 97, 115, 109, 1, 0, 0, 0));
    const facts = new TextEncoder().encode(JSON.stringify({ program: { ptrWidth: 4, imports: [], signatures: [], functions: [] }, needed: [], tlsExports: [], weakImports: [], bindings: [], exports: [] }));
    const image = createLibraryImage(1, module, bytes(3), { facts, record: -22 });
    installLibraryImages([image]);
    try {
      const own = library("own.so", 1);
      const shared = library("shared.so", 3, { moduleBytes: new Uint8Array(image.bytes) });
      libraries.sync({ nextHandle: 2, libraries: [own, shared] });
      expect([...allocated.values()]).toEqual([24]);
      expect(libraries.read().libraries.map(({ moduleBytes }) => moduleBytes[0])).toEqual([1, 3]);
      // Told again, it stays where it is. Without the library, the room is given back.
      const [at] = allocated.keys();
      libraries.sync({ nextHandle: 2, libraries: [own, shared, library("again.so", 1)] });
      expect([...allocated.keys()]).toEqual([at]);
      libraries.sync({ nextHandle: 2, libraries: [shared] });
      expect(allocated.size).toBe(0);
      installLibraryImages([]);
      expect(() => libraries.read().libraries[0]!.moduleBytes).toThrow("holds no image");
    } finally {
      installLibraryImages([]);
    }
  });

  it("keeps no bytes of a list that the kernel refuses", () => {
    const { worker, allocated, refusal } = libraryListFixture();
    const libraries = worker();
    const one = library("one.so", 1);
    libraries.sync({ nextHandle: 2, libraries: [one] });
    const before = new Map(allocated);
    refusal.errno = 12;
    expect(() => libraries.sync({ nextHandle: 2, libraries: [one, library("two.so", 2)] })).toThrow("errno 12");
    expect(allocated).toEqual(before);
    refusal.errno = 0;
    expect(libraries.read().libraries.map(({ name }) => name)).toEqual(["one.so"]);
  });

  it("reads a list that is longer than one request", () => {
    const { worker, requests } = libraryListFixture();
    const libraries = worker();
    const names = Array.from({ length: 400 }, (_, index) => `/a/long/directory/of/libraries/lib${index}.so`);
    libraries.sync({ nextHandle: 2, libraries: names.map((name) => library(name, 1)) });
    // Many records in each request.
    expect(requests).toEqual([OP.PUT, OP.PUT, OP.COMMIT]);
    requests.length = 0;
    expect(libraries.read().libraries.map(({ name }) => name)).toEqual(names);
    expect(requests).toEqual([OP.READ, OP.READ, OP.READ]);
  });

  it("gives a Worker only the table changes that it lacks", () => {
    const { worker } = libraryListFixture();
    const [one, other] = [worker(), worker()];
    const change = (start: number) => ({
      activationId: 3, ownerId: 1, start, tableLength: 40,
      runs: [{ length: 2, function: { activationId: 0, ordinal: 0 } }, { length: 5, function: null }],
    });
    const seen: number[][] = [];
    const replica = new LibraryReplica(other, (list, before) => {
      expect(before).toBe(replica.generation());
      seen.push(list.tableChanges.map(({ start }) => start));
    });
    expect(replica.reconcile()).toBe(false);
    expect([one.addTableChange(change(1)), one.addTableChange(change(2))]).toEqual([true, true]);
    expect(other.read().tableChanges[0]).toEqual({ generation: 1, ...change(1) });
    expect(replica.reconcile()).toBe(true);
    one.addTableChange(change(3));
    replica.reconcile();
    expect(seen).toEqual([[1, 2], [3]]);
    expect([one.tableSaved(512), one.tableSaved(1024)]).toEqual([0, 512]);
    expect(other.read()).toMatchObject({ savedTable: 1024, savedTableGeneration: 5, tableChanges: [] });
    expect(() => replica.adopt(2)).toThrow(RangeError);
  });

  it("asks nothing of the kernel while nothing changed", () => {
    const { worker, requests } = libraryListFixture();
    const replica = new LibraryReplica(worker(), () => { throw new Error("nothing is new"); });
    for (let index = 0; index < 100; index++) expect(replica.reconcile()).toBe(false);
    expect(requests).toEqual([]);
  });
});
