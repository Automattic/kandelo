import { describe, expect, it } from "vitest";
import type { LibraryPlace } from "../src/program/dylink";
import { LIBRARIES_OP as OP } from "../src/generated/abi";
import { createLibraryImage, installLibraryImages } from "../src/program/library-image";
import { libraryName, LibraryReplica, recordOfLibrary } from "../src/program/process-libraries";
import { libraryListFixture } from "./support/library-list";

const bytes = (value: number, length = 24): Uint8Array => new Uint8Array(length).fill(value);
const place = (record: number, recordGeneration: number, more: Partial<LibraryPlace> = {}): LibraryPlace => ({
  name: libraryName(record, recordGeneration), recordGeneration,
  memoryBase: record * 16, tableBase: recordGeneration * 10, mapping: undefined, tlsBase: undefined, ...more,
});

describe("the list of a process's libraries", () => {
  it("reaches another Worker as it was told", () => {
    const { worker } = libraryListFixture();
    const [one, other] = [worker(), worker()];
    // An address above 4 GiB: a program with 64-bit pointers.
    const full = place(2 ** 40, 3, { mapping: { address: 65536, bytes: 131072 }, tlsBase: 65552 });
    expect([one.add(place(4096, 1), bytes(1)), one.add(full, bytes(2))]).toEqual([1, 2]);
    expect(other.generation()).toBe(2);
    const { libraries, ...rest } = other.read();
    expect(rest).toEqual({ generation: 2, savedTable: 0, savedTableGeneration: 0, numbers: new Set([1, 2]), tableChanges: [] });
    expect(libraries.map(({ moduleBytes, ...library }) => [library, [...moduleBytes]])).toEqual([
      [{ ...place(4096, 1), number: 1 }, [...bytes(1)]], [{ ...full, number: 2 }, [...bytes(2)]],
    ]);
    expect(recordOfLibrary(libraries[1]!.name)).toBe(2 ** 40);
  });

  it("tells a Worker what is new, and the numbers of all", () => {
    const { worker, requests } = libraryListFixture();
    const [one, other] = [worker(), worker()];
    for (const generation of [1, 2, 3]) one.add(place(generation * 4096, generation), bytes(generation));
    expect(other.read().numbers).toEqual(new Set([1, 2, 3]));
    // The second is closed, and another library comes to its record's address.
    one.remove(2);
    expect(one.add(place(2 * 4096, 4), bytes(4))).toBe(5);
    // Who has not read that may not change anything.
    expect(() => other.remove(1)).toThrow("has to catch up");
    const news = other.read(3);
    expect(news.numbers).toEqual(new Set([1, 3, 5]));
    expect(news.libraries.map(({ number, name }) => [number, name])).toEqual([[5, libraryName(2 * 4096, 4)]]);
    other.remove(1);
    // One request for each change, however many libraries there are.
    expect(requests).toEqual([OP.ADD, OP.ADD, OP.ADD, OP.READ, OP.REMOVE, OP.ADD, OP.READ, OP.REMOVE]);
  });

  it("keeps bytes in the process only for a Worker without the image", () => {
    const { worker, allocated, refusal } = libraryListFixture();
    const [one, other] = [worker(), worker()];
    const module = new WebAssembly.Module(Uint8Array.of(0, 97, 115, 109, 1, 0, 0, 0));
    const facts = new TextEncoder().encode(JSON.stringify({ program: { ptrWidth: 4, imports: [], signatures: [], functions: [] }, needed: [], tlsExports: [], weakImports: [], bindings: [], exports: [] }));
    const image = createLibraryImage(1, module, bytes(3), { facts, record: -22 });
    installLibraryImages([image]);
    try {
      const own = one.add(place(4096, 1), bytes(1));
      const shared = one.add(place(8192, 2), new Uint8Array(image.bytes));
      expect([...allocated.values()]).toEqual([24]);
      expect(other.read().libraries.map(({ moduleBytes }) => moduleBytes[0])).toEqual([1, 3]);
      // Nothing stays of one that the kernel refuses.
      refusal.errno = 12;
      expect(() => other.add(place(12288, 3), bytes(4))).toThrow("errno 12");
      expect(allocated.size).toBe(1);
      refusal.errno = 0;
      // Any Worker may close it, and gives the room back.
      other.remove(own);
      expect(allocated.size).toBe(0);
      installLibraryImages([]);
      const [left] = one.read().libraries;
      expect(left!.number).toBe(shared);
      expect(() => left!.moduleBytes).toThrow("holds no image");
    } finally {
      installLibraryImages([]);
    }
  });

  it("reads a list that is longer than one request", () => {
    const { worker, requests } = libraryListFixture(new WebAssembly.Memory({ initial: 16 }));
    const libraries = worker();
    const names = Array.from({ length: 600 }, (_, index) => libraries.add(place((index + 1) * 4096, 1), bytes(1)));
    requests.length = 0;
    expect(libraries.read().libraries.map(({ number }) => number)).toEqual(names);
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
    expect(one.tableChanged).toBe(false);
    one.add(place(4096, 1), bytes(1));
    expect(one.tableChanged).toBe(true);
    expect([one.tableSaved(512), one.tableSaved(1024)]).toEqual([0, 512]);
    expect(other.read()).toMatchObject({ savedTable: 1024, savedTableGeneration: 6, tableChanges: [] });
    expect(() => replica.adopt(2)).toThrow(RangeError);
  });

  it("asks nothing of the kernel while nothing changed", () => {
    const { worker, requests } = libraryListFixture();
    const replica = new LibraryReplica(worker(), () => { throw new Error("nothing is new"); });
    for (let index = 0; index < 100; index++) expect(replica.reconcile()).toBe(false);
    expect(requests).toEqual([]);
  });
});
