import { describe, expect, it } from "vitest";
import {
  ForkResumeTable,
} from "../src/program/fork-replay-events";

function wasmFunction(): CallableFunction {
  const module = new WebAssembly.Module(new Uint8Array([
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
    0x01, 0x05, 0x01, 0x60, 0x00, 0x01, 0x7f,
    0x03, 0x02, 0x01, 0x00,
    0x07, 0x05, 0x01, 0x01, 0x66, 0x00, 0x00,
    0x0a, 0x06, 0x01, 0x04, 0x00, 0x41, 0x07, 0x0b,
  ]));
  return new WebAssembly.Instance(module).exports.f as CallableFunction;
}



type Thunk = CallableFunction | null;

/** A catalog table holding `thunks` at slots 0.., keyed by function ordinal. */
function resumeSource(entries: readonly (readonly [number, Thunk])[]) {
  const table = new WebAssembly.Table({
    element: "anyfunc",
    initial: Math.max(entries.length, 1),
  });
  entries.forEach(([, thunk], slot) => table.set(slot, thunk));
  return {
    table,
    targets: entries.map(([functionOrdinal], localCatalogSlot) => ({
      functionOrdinal,
      localCatalogSlot,
    })),
  };
}

function populatedSlots(table: WebAssembly.Table): number[] {
  const slots: number[] = [];
  for (let slot = 0; slot < table.length; slot++) {
    if (table.get(slot) !== null) slots.push(slot);
  }
  return slots;
}

describe("ForkResumeTable", () => {
  it("reconstructs slots from activation coordinates", () => {
    const first = wasmFunction();
    const second = wasmFunction();
    const table = new ForkResumeTable();
    table.registerActivation(4, resumeSource([[9, second], [3, first]]));
    const firstSlot = table.slotFor({ activationId: 4, functionOrdinal: 3 });
    expect(firstSlot).toBeGreaterThan(0);
    expect(table.table.get(firstSlot)).toBe(first);
    expect(table.slotFor(null)).toBe(0);
    expect(table.slotFor({ activationId: 4, functionOrdinal: 9 })).toBeGreaterThan(0);
  });

  it("reads a thunk only when replay first selects its function", () => {
    const thunks = [wasmFunction(), wasmFunction(), wasmFunction()];
    const source = resumeSource(thunks.map((thunk, index) => [index + 1, thunk]));
    const reads: number[] = [];
    const table = new ForkResumeTable();
    table.registerActivation(1, {
      table: new Proxy(source.table, {
        get(target, property) {
          if (property === "get") {
            return (slot: number) => {
              reads.push(slot);
              return target.get(slot);
            };
          }
          const value = Reflect.get(target, property, target);
          return typeof value === "function" ? value.bind(target) : value;
        },
        getPrototypeOf: target => Reflect.getPrototypeOf(target),
      }),
      targets: source.targets,
    });
    expect(reads).toEqual([]);
    expect(populatedSlots(table.table)).toEqual([]);

    const slot = table.slotFor({ activationId: 1, functionOrdinal: 2 });
    expect(table.slotFor({ activationId: 1, functionOrdinal: 2 })).toBe(slot);
    expect(reads).toEqual([1]);
    expect(populatedSlots(table.table)).toEqual([slot]);
    expect(table.table.get(slot)).toBe(thunks[1]);
  });

  it("clears unloaded activation roots and reuses private slots", () => {
    const table = new ForkResumeTable();
    table.registerActivation(1, resumeSource([[1, wasmFunction()]]));
    const slot = table.slotFor({ activationId: 1, functionOrdinal: 1 });
    table.unregisterActivation(1);
    expect(table.table.get(slot)).toBeNull();
    table.registerActivation(2, resumeSource([[7, wasmFunction()]]));
    expect(table.slotFor({ activationId: 2, functionOrdinal: 7 })).toBe(slot);
  });

  it("rejects malformed targets before reserving slots", () => {
    const table = new ForkResumeTable();
    const thunk = wasmFunction();
    expect(() => table.registerActivation(1, resumeSource([[1, thunk], [1, thunk]])))
      .toThrow("repeats function ordinal 1");
    const source = resumeSource([[1, thunk]]);
    expect(() => table.registerActivation(1, {
      table: source.table,
      targets: [{ functionOrdinal: 1, localCatalogSlot: 1 }],
    })).toThrow("source slot 1 is out of bounds");
    expect(() => table.slotFor({ activationId: 1, functionOrdinal: 1 })).toThrow("not registered");
    expect(table.table.length).toBe(1);
  });

  it("fails replay of a target whose catalog slot holds no thunk", () => {
    const table = new ForkResumeTable();
    const owned = new WebAssembly.Table({ element: "anyfunc", initial: 1 });
    table.registerActivation(1, resumeSource([[1, wasmFunction()], [2, null]]), owned);
    expect(() => table.slotFor({ activationId: 1, functionOrdinal: 2 }))
      .toThrow("1:2 has no Wasm resume thunk");
    expect(populatedSlots(table.table)).toEqual([]);
    expect(populatedSlots(owned)).toEqual([]);
    // The failure leaves the other targets usable.
    const slot = table.slotFor({ activationId: 1, functionOrdinal: 1 });
    expect(populatedSlots(owned)).toEqual([slot]);
  });

  it("mirrors every installed slot into module-owned fork-tables resume tables", () => {
    const table = new ForkResumeTable();
    const legacy = wasmFunction();
    const mainThunk = wasmFunction();
    const sideThunk = wasmFunction();
    const ownedMain = new WebAssembly.Table({ element: "anyfunc", initial: 1 });
    const ownedSide = new WebAssembly.Table({ element: "anyfunc", initial: 1 });
    // An ABI-56 activation dispatches through the shared imported table.
    table.registerActivation(0, resumeSource([[1, legacy]]));
    table.registerActivation(1, resumeSource([[4, mainThunk]]), ownedMain);
    // A slot installed before a later table registers is copied into it.
    const legacySlot = table.slotFor({ activationId: 0, functionOrdinal: 1 });
    table.registerActivation(2, resumeSource([[2, sideThunk]]), ownedSide);
    expect(ownedSide.get(legacySlot)).toBe(legacy);
    const slots = [
      [legacySlot, legacy],
      [table.slotFor({ activationId: 1, functionOrdinal: 4 }), mainThunk],
      [table.slotFor({ activationId: 2, functionOrdinal: 2 }), sideThunk],
    ] as const;
    // One slot names the same thunk in every table, so replay from any
    // module can resume a frame of any other module.
    for (const view of [table.table, ownedMain, ownedSide]) {
      expect(view.length).toBe(table.table.length);
      for (const [slot, thunk] of slots) expect(view.get(slot)).toBe(thunk);
    }
    expect(table.tableFor(1)).toBe(ownedMain);
    expect(table.tableFor(0)).toBe(table.table);

    table.unregisterActivation(2);
    const [sideSlot] = slots[2];
    expect(table.table.get(sideSlot)).toBeNull();
    expect(ownedMain.get(sideSlot)).toBeNull();
    // A reused slot is published to every remaining table.
    const replacement = wasmFunction();
    table.registerActivation(3, resumeSource([[8, replacement]]));
    expect(table.slotFor({ activationId: 3, functionOrdinal: 8 })).toBe(sideSlot);
    expect(ownedMain.get(sideSlot)).toBe(replacement);
  });

  it("refuses a module table it cannot grow or that another activation owns", () => {
    const table = new ForkResumeTable();
    const thunk = wasmFunction();
    const owned = new WebAssembly.Table({ element: "anyfunc", initial: 1 });
    table.registerActivation(1, resumeSource([[1, thunk]]), owned);
    expect(() => table.registerActivation(2, resumeSource([[1, thunk]]), owned))
      .toThrow("another activation owns");
    const bounded = new WebAssembly.Table({ element: "anyfunc", initial: 1, maximum: 1 });
    expect(() => table.registerActivation(3, resumeSource([[1, thunk]]), bounded))
      .toThrow(RangeError);
    expect(() => table.slotFor({ activationId: 3, functionOrdinal: 1 })).toThrow("not registered");
    // The failed registration's native capacity is reused by the retry.
    const extent = table.table.length;
    table.registerActivation(3, resumeSource([[1, thunk]]));
    expect(table.table.length).toBe(extent);
    expect(owned.get(table.slotFor({ activationId: 3, functionOrdinal: 1 }))).toBe(thunk);
  });
});
