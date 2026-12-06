/**
 * The ABI 43 transaction-local Wasm-GC routing table.
 *
 * WebKit can import and export `(ref null any)` tables, but its JavaScript
 * `WebAssembly.Table` constructor does not accept `element: "anyref"`.
 * Creating the table in this fixed Wasm provider therefore gives Node and all
 * browser engines the same host-owned object without weakening its type.
 */
import {
  FORK_TABLES_GC_TRANSIT_GET,
  FORK_TABLES_GC_TRANSIT_SET,
} from "./generated/program-extensions";

export const FORK_ANYREF_TRANSIT_IMPORT = "__wpk_fork_ref_gc_transit";
const FORK_ANYREF_TRANSIT_CLEAR_EXPORT =
  "__wpk_fork_ref_gc_transit_clear";

/*
 * Deterministic encoding of:
 *
 * (module
 *   (table (export "__wpk_fork_ref_gc_transit") 1 (ref null any))
 *   (func (export "__wpk_fork_ref_gc_transit_clear")
 *     i32.const 0
 *     ref.null any
 *     table.size 0
 *     table.fill 0)
 *   (func (export "__kandelo_fork_gc_transit_get_v1")
 *     (param i32) (result (ref null any))
 *     local.get 0
 *     table.get 0)
 *   (func (export "__kandelo_fork_gc_transit_set_v1")
 *     (param i32 (ref null any))
 *     local.get 0
 *     local.get 1
 *     table.set 0))
 *
 * The table export serves ABI-56 programs, which import it as
 * `env.__wpk_fork_ref_gc_transit`. Programs declaring
 * `kandelo.fork-tables.v1` import the two accessors instead, so they import
 * no table. Both forms reach the same slots. The accessors are Wasm
 * functions, so a GC reference never crosses the JavaScript boundary.
 *
 * Keep this provider deliberately closed: no imports, memory, globals, start
 * function, or mutable state other than the exported scratch table.
 */
const FORK_ANYREF_TRANSIT_PROVIDER_BYTES = Uint8Array.of(
  0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x0e, 0x03, 0x60,
  0x00, 0x00, 0x60, 0x01, 0x7f, 0x01, 0x6e, 0x60, 0x02, 0x7f, 0x6e, 0x00,
  0x03, 0x04, 0x03, 0x00, 0x01, 0x02, 0x04, 0x04, 0x01, 0x6e, 0x00, 0x01,
  0x07, 0x85, 0x01, 0x04, 0x19, 0x5f, 0x5f, 0x77, 0x70, 0x6b, 0x5f, 0x66,
  0x6f, 0x72, 0x6b, 0x5f, 0x72, 0x65, 0x66, 0x5f, 0x67, 0x63, 0x5f, 0x74,
  0x72, 0x61, 0x6e, 0x73, 0x69, 0x74, 0x01, 0x00, 0x1f, 0x5f, 0x5f, 0x77,
  0x70, 0x6b, 0x5f, 0x66, 0x6f, 0x72, 0x6b, 0x5f, 0x72, 0x65, 0x66, 0x5f,
  0x67, 0x63, 0x5f, 0x74, 0x72, 0x61, 0x6e, 0x73, 0x69, 0x74, 0x5f, 0x63,
  0x6c, 0x65, 0x61, 0x72, 0x00, 0x00, 0x20, 0x5f, 0x5f, 0x6b, 0x61, 0x6e,
  0x64, 0x65, 0x6c, 0x6f, 0x5f, 0x66, 0x6f, 0x72, 0x6b, 0x5f, 0x67, 0x63,
  0x5f, 0x74, 0x72, 0x61, 0x6e, 0x73, 0x69, 0x74, 0x5f, 0x67, 0x65, 0x74,
  0x5f, 0x76, 0x31, 0x00, 0x01, 0x20, 0x5f, 0x5f, 0x6b, 0x61, 0x6e, 0x64,
  0x65, 0x6c, 0x6f, 0x5f, 0x66, 0x6f, 0x72, 0x6b, 0x5f, 0x67, 0x63, 0x5f,
  0x74, 0x72, 0x61, 0x6e, 0x73, 0x69, 0x74, 0x5f, 0x73, 0x65, 0x74, 0x5f,
  0x76, 0x31, 0x00, 0x02, 0x0a, 0x1e, 0x03, 0x0c, 0x00, 0x41, 0x00, 0xd0,
  0x6e, 0xfc, 0x10, 0x00, 0xfc, 0x11, 0x00, 0x0b, 0x06, 0x00, 0x20, 0x00,
  0x25, 0x00, 0x0b, 0x08, 0x00, 0x20, 0x00, 0x20, 0x01, 0x26, 0x00, 0x0b,
);

let providerModule: WebAssembly.Module | undefined;

function compileProviderModule(): WebAssembly.Module {
  if (providerModule) return providerModule;
  try {
    providerModule = new WebAssembly.Module(
      FORK_ANYREF_TRANSIT_PROVIDER_BYTES as BufferSource,
    );
  } catch (cause) {
    throw new Error(
      "this host cannot construct the ABI 43 Wasm-GC transit table",
      { cause },
    );
  }
  return providerModule;
}

/** Copy the audited provider binary for cross-engine contract tests. */
export function forkAnyrefTransitProviderBytes(): Uint8Array {
  return FORK_ANYREF_TRANSIT_PROVIDER_BYTES.slice();
}

/**
 * One process-worker owner for the scratch table shared by all activations.
 *
 * The generated codecs may grow the table, but every entry is null-filled by
 * Wasm at transaction boundaries. Using `table.fill` avoids one JS call per
 * recipe while guaranteeing that no stale GC object remains a strong root.
 */
export class ForkAnyrefTransitTable {
  readonly table: WebAssembly.Table;
  /** `kandelo.fork-tables.v1` accessors over the same table. */
  readonly accessors: Readonly<Record<string, WebAssembly.ImportValue>>;
  private readonly clearTable: () => void;

  constructor() {
    const instance = new WebAssembly.Instance(compileProviderModule());
    const table = instance.exports[FORK_ANYREF_TRANSIT_IMPORT];
    const clearTable = instance.exports[FORK_ANYREF_TRANSIT_CLEAR_EXPORT];
    const get = instance.exports[FORK_TABLES_GC_TRANSIT_GET];
    const set = instance.exports[FORK_TABLES_GC_TRANSIT_SET];
    if (
      !(table instanceof WebAssembly.Table)
      || typeof clearTable !== "function"
      || typeof get !== "function"
      || typeof set !== "function"
    ) {
      throw new Error("invalid ABI 43 Wasm-GC transit provider exports");
    }
    this.table = table;
    this.accessors = Object.freeze({
      [FORK_TABLES_GC_TRANSIT_GET]: get as WebAssembly.ImportValue,
      [FORK_TABLES_GC_TRANSIT_SET]: set as WebAssembly.ImportValue,
    });
    this.clearTable = clearTable as () => void;
    this.clear();
  }

  clear(): void {
    this.clearTable();
  }

  /**
   * Reserve the canonical `recipe + 1` slot before generated Wasm publishes
   * an identity there. The table has no maximum, but keeping growth here lets
   * the host reject integer overflow before it becomes an engine-dependent
   * `table.grow` trap.
   */
  ensureRecipeSlot(recipeId: number): void {
    if (
      !Number.isInteger(recipeId)
      || recipeId <= 0
      || recipeId > 0x7fff_fffe
    ) {
      throw new RangeError(`invalid Wasm-GC recipe id ${recipeId}`);
    }
    const requiredLength = recipeId + 2;
    if (this.table.length >= requiredLength) return;
    const delta = requiredLength - this.table.length;
    const previous = this.table.grow(delta, null);
    if (previous + delta !== requiredLength) {
      throw new Error("Wasm-GC transit table grew to an unexpected length");
    }
  }

  get(slot: number): unknown {
    this.assertSlot(slot);
    return this.table.get(slot);
  }

  set(slot: number, value: unknown): void {
    this.assertSlot(slot);
    this.table.set(slot, value);
  }

  clearSlot(slot: number): void {
    this.assertSlot(slot);
    this.table.set(slot, null);
  }

  private assertSlot(slot: number): void {
    if (
      !Number.isInteger(slot)
      || slot < 0
      || slot >= this.table.length
    ) {
      throw new RangeError(`Wasm-GC transit slot ${slot} is out of bounds`);
    }
  }
}
