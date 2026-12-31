import { describe, expect, it } from "vitest";
import {
  FORK_ANYREF_TRANSIT_IMPORT,
  ForkAnyrefTransitTable,
  forkAnyrefTransitProviderBytes,
} from "../src/program/fork-anyref-transit";
import {
  FORK_TABLES_GC_TRANSIT_GET,
  FORK_TABLES_GC_TRANSIT_SET,
  FORK_TABLES_MODULE,
} from "../src/generated/program-extensions";

/*
 * (module
 *   (import "kandelo.fork-tables.v1" "__kandelo_fork_gc_transit_get_v1"
 *     (func $get (param i32) (result anyref)))
 *   (import "kandelo.fork-tables.v1" "__kandelo_fork_gc_transit_set_v1"
 *     (func $set (param i32 anyref)))
 *   (func (export "copy") (param i32 i32)
 *     local.get 1 local.get 0 call $get call $set))
 */
const CONSUMER_BYTES = buildConsumer();

function buildConsumer(): Uint8Array {
  const text = new TextEncoder();
  const name = (value: string) => [value.length, ...text.encode(value)];
  const module = name(FORK_TABLES_MODULE);
  const types = [3,
    0x60, 1, 0x7f, 1, 0x6e,
    0x60, 2, 0x7f, 0x6e, 0,
    0x60, 2, 0x7f, 0x7f, 0];
  const imports = [2,
    ...module, ...name(FORK_TABLES_GC_TRANSIT_GET), 0, 0,
    ...module, ...name(FORK_TABLES_GC_TRANSIT_SET), 0, 1];
  const body = [0, 0x20, 1, 0x20, 0, 0x10, 0, 0x10, 1, 0x0b];
  const section = (id: number, payload: number[]) => [id, payload.length, ...payload];
  return Uint8Array.of(
    0, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
    ...section(1, types),
    ...section(2, imports),
    ...section(3, [1, 2]),
    ...section(7, [1, ...name("copy"), 0, 2]),
    ...section(10, [1, body.length, ...body]),
  );
}

describe("ForkAnyrefTransitTable", () => {
  it("uses a closed audited Wasm provider with the exact table type", () => {
    const bytes = forkAnyrefTransitProviderBytes();
    const module = new WebAssembly.Module(bytes as BufferSource);

    expect(WebAssembly.Module.imports(module)).toEqual([]);
    expect(WebAssembly.Module.exports(module)).toEqual([
      {
        name: FORK_ANYREF_TRANSIT_IMPORT,
        kind: "table",
      },
      {
        name: `${FORK_ANYREF_TRANSIT_IMPORT}_clear`,
        kind: "function",
      },
      { name: FORK_TABLES_GC_TRANSIT_GET, kind: "function" },
      { name: FORK_TABLES_GC_TRANSIT_SET, kind: "function" },
    ]);
  });

  it("serves the ABI-56 table and the fork-tables accessors from one table", () => {
    const transit = new ForkAnyrefTransitTable();
    transit.ensureRecipeSlot(2);
    // A Wasm consumer importing the accessors, as a fork-tables program does.
    const consumer = new WebAssembly.Instance(
      new WebAssembly.Module(CONSUMER_BYTES as BufferSource),
      { [FORK_TABLES_MODULE]: { ...transit.accessors } },
    );
    const exports = consumer.exports as unknown as {
      copy: (from: number, to: number) => void;
    };
    const value = { identity: "gc-object" };
    transit.set(1, value);
    exports.copy(1, 3);
    expect(transit.get(3)).toBe(value);
    transit.clear();
    expect(transit.get(1)).toBeNull();
    expect(transit.get(3)).toBeNull();
  });

  it("clears every grown slot and isolates workers", () => {
    const first = new ForkAnyrefTransitTable();
    const second = new ForkAnyrefTransitTable();

    expect(first.table).not.toBe(second.table);
    expect(first.table.length).toBe(1);
    first.table.grow(3);
    expect(first.table.length).toBe(4);

    first.clear();
    expect(
      Array.from(
        { length: first.table.length },
        (_, index) => first.table.get(index),
      ),
    ).toEqual([null, null, null, null]);
    expect(second.table.length).toBe(1);
  });

  it("does not expose mutable provider bytes", () => {
    const first = forkAnyrefTransitProviderBytes();
    first[0] = 0xff;
    expect(forkAnyrefTransitProviderBytes()[0]).toBe(0x00);
  });
});
