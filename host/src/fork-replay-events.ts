const MAX_U32 = 0xffff_ffff;

export interface ForkReplayEvent {
  readonly activationId: number;
  readonly functionOrdinal: number;
}

export interface ForkResumeTarget {
  readonly functionOrdinal: number;
  /** Slot in the source table holding this function's resume thunk. */
  readonly localCatalogSlot: number;
}

/**
 * One activation's resume thunks, still in the module's own catalog table.
 *
 * Each thunk is a no-parameter Wasm function that restores its function's
 * parameters from the unconsumed frame.
 */
export interface ForkResumeSource {
  readonly table: WebAssembly.Table;
  readonly targets: readonly ForkResumeTarget[];
}

function assertU32(value: number, context: string): void {
  if (!Number.isInteger(value) || value < 0 || value > MAX_U32) {
    throw new RangeError(`${context} is not a u32: ${value}`);
  }
}

/**
 * Host reconstruction owner for the private heterogeneous resume table.
 *
 * The table is not guest state. Every fresh worker reserves its slots from
 * exact artifact catalogs after all main/side activations instantiate. Slots
 * may differ across workers because continuation bytes name
 * activation/function coordinates, never raw table indexes.
 *
 * Slot numbers are process-wide: a replay frame in one module may resume a
 * thunk that another module exported. ABI-56 artifacts import `table`.
 * Artifacts declaring `kandelo.fork-tables.v1` export their own resume table
 * so that no imported table moves their function table from index 0; this
 * owner mirrors every installed slot into each of those tables, so one slot
 * number names the same thunk in every table.
 *
 * WHY slots are installed on first selection: reading a funcref out of a
 * table makes the engine create a JavaScript function object for it, and V8
 * gives each one an entry in a dispatch table that every isolate in the
 * embedding process shares. A large program has tens of thousands of resume
 * thunks per instance and one instance per thread, so copying them all at
 * registration exhausted that table with about twenty concurrent guest
 * processes. Only a fork child's replay calls a thunk, and only for the
 * frames it restores, so a slot holds null until replay first selects it.
 */
export class ForkResumeTable {
  readonly table = new WebAssembly.Table({
    element: "anyfunc",
    initial: 1,
  });

  private readonly activations = new Map<number, ResumeActivation>();
  // Module-owned mirrors of `table`, by the activation that exported each.
  private readonly ownedTables = new Map<number, WebAssembly.Table>();
  // Descending so the lowest free slot can be consumed from the end.
  private freeSlots: number[] = [];

  registerActivation(
    activationId: number,
    source: ForkResumeSource,
    ownedTable?: WebAssembly.Table,
  ): void {
    assertU32(activationId, "resume-table activation id");
    if (this.activations.has(activationId)) {
      throw new Error(`resume-table activation ${activationId} is already registered`);
    }
    if (!(source.table instanceof WebAssembly.Table)) {
      throw new TypeError("resume source table is not a WebAssembly.Table");
    }
    if (ownedTable !== undefined) {
      if (!(ownedTable instanceof WebAssembly.Table)) {
        throw new TypeError("module resume table is not a WebAssembly.Table");
      }
      if (
        ownedTable === this.table
        || [...this.ownedTables.values()].includes(ownedTable)
      ) {
        throw new Error(
          `resume-table activation ${activationId} exports a table another activation owns`,
        );
      }
    }
    const ordered = [...source.targets].sort(
      (left, right) => left.functionOrdinal - right.functionOrdinal,
    );
    const count = ordered.length;
    const ordinals = new Uint32Array(count);
    const sourceSlots = new Uint32Array(count);
    for (let index = 0; index < count; index++) {
      const { functionOrdinal, localCatalogSlot } = ordered[index]!;
      assertU32(functionOrdinal, "resume function ordinal");
      assertU32(localCatalogSlot, "resume source slot");
      if (index > 0 && ordinals[index - 1] === functionOrdinal) {
        throw new Error(
          `resume-table activation ${activationId} repeats function ordinal ${functionOrdinal}`,
        );
      }
      if (localCatalogSlot >= source.table.length) {
        throw new Error(
          `resume-table activation ${activationId} source slot ${localCatalogSlot} is out of bounds`,
        );
      }
      ordinals[index] = functionOrdinal;
      sourceSlots[index] = localCatalogSlot;
    }

    const reusable = Math.min(count, this.freeSlots.length);
    const firstNew = this.table.length;
    if (count > reusable) this.table.grow(count - reusable);
    try {
      for (const view of this.ownedTables.values()) {
        growTo(view, this.table.length);
      }
      if (ownedTable !== undefined) {
        growTo(ownedTable, this.table.length);
        // Every slot the other activations installed must resolve
        // identically in the new table.
        for (const activation of this.activations.values()) {
          for (let index = 0; index < activation.slots.length; index++) {
            if (!activation.installed[index]) continue;
            const slot = activation.slots[index]!;
            ownedTable.set(slot, this.table.get(slot));
          }
        }
      }
    } catch (error) {
      // A module table can refuse growth. Make the new native capacity
      // available for a retry; the borrowed free slots were never taken.
      for (let slot = firstNew; slot < this.table.length; slot++) this.freeSlots.push(slot);
      this.freeSlots.sort((left, right) => right - left);
      throw error;
    }
    const slots = new Uint32Array(count);
    for (let index = 0; index < count; index++) {
      slots[index] = index < reusable
        ? this.freeSlots[this.freeSlots.length - 1 - index]!
        : firstNew + index - reusable;
    }
    this.freeSlots.length -= reusable;
    this.activations.set(activationId, {
      source: source.table,
      ordinals,
      sourceSlots,
      slots,
      installed: new Uint8Array(count),
    });
    if (ownedTable !== undefined) this.ownedTables.set(activationId, ownedTable);
  }

  unregisterActivation(activationId: number): void {
    assertU32(activationId, "resume-table activation id");
    const activation = this.activations.get(activationId);
    if (!activation) {
      throw new Error(`resume-table activation ${activationId} is not registered`);
    }
    // The departing module's own table is released with its instance.
    this.ownedTables.delete(activationId);
    const views = [this.table, ...this.ownedTables.values()];
    for (let index = 0; index < activation.slots.length; index++) {
      const slot = activation.slots[index]!;
      if (activation.installed[index]) {
        for (const view of views) view.set(slot, null);
      }
      this.freeSlots.push(slot);
    }
    this.freeSlots.sort((left, right) => right - left);
    this.activations.delete(activationId);
  }

  slotFor(event: ForkReplayEvent | null): number {
    if (!event) return 0;
    const activation = this.activations.get(event.activationId);
    const index = activation === undefined
      ? -1
      : ordinalIndex(activation.ordinals, event.functionOrdinal);
    if (index < 0) {
      throw new Error(
        `fork replay target ${event.activationId}:${event.functionOrdinal} `
        + `is not registered`,
      );
    }
    const slot = activation!.slots[index]!;
    if (!activation!.installed[index]) this.install(activation!, index, event);
    // WHY: recursive/reference type equality belongs to the Wasm engine. The
    // caller invokes this heterogeneous slot through a statically typed
    // call_indirect, which validates the exact result type before the thunk
    // can consume its frame. Reimplementing canonical recursive types in JS
    // would create a second, weaker type system.
    return slot;
  }

  /** The table an activation's own resume dispatch reads, for tests. */
  tableFor(activationId: number): WebAssembly.Table {
    return this.ownedTables.get(activationId) ?? this.table;
  }

  clear(): void {
    for (const activationId of [...this.activations.keys()].sort(
      (left, right) => right - left,
    )) {
      this.unregisterActivation(activationId);
    }
    this.freeSlots = [];
  }

  private install(
    activation: ResumeActivation,
    index: number,
    event: ForkReplayEvent,
  ): void {
    const thunk = activation.source.get(activation.sourceSlots[index]!);
    if (typeof thunk !== "function") {
      throw new TypeError(
        `fork replay target ${event.activationId}:${event.functionOrdinal} `
        + "has no Wasm resume thunk",
      );
    }
    const slot = activation.slots[index]!;
    const views = [this.table, ...this.ownedTables.values()];
    try {
      for (const view of views) view.set(slot, thunk);
    } catch (error) {
      // Native insertion rejects a JavaScript function. Leave no view
      // naming a thunk the others lack.
      for (const view of views) view.set(slot, null);
      throw error;
    }
    activation.installed[index] = 1;
  }
}

interface ResumeActivation {
  readonly source: WebAssembly.Table;
  /** Function ordinals, ascending; the other arrays share its indexes. */
  readonly ordinals: Uint32Array;
  readonly sourceSlots: Uint32Array;
  readonly slots: Uint32Array;
  readonly installed: Uint8Array;
}

function ordinalIndex(ordinals: Uint32Array, functionOrdinal: number): number {
  let low = 0;
  let high = ordinals.length - 1;
  while (low <= high) {
    const middle = (low + high) >>> 1;
    const value = ordinals[middle]!;
    if (value === functionOrdinal) return middle;
    if (value < functionOrdinal) low = middle + 1;
    else high = middle - 1;
  }
  return -1;
}

function growTo(table: WebAssembly.Table, length: number): void {
  if (table.length >= length) return;
  const delta = length - table.length;
  const previous = table.grow(delta);
  if (previous + delta !== length) {
    throw new Error("module resume table grew to an unexpected length");
  }
}
