import { ForkCoreMachine } from "./support/fork-core-fixture";
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it, vi } from "vitest";
import {
  buildForkActivationStateImports,
  ForkActivationRegistry,
  type ForkActivationRegistration,
  FORK_MODULE_TABLE_STATE_RESTORE_EXPORT,
  FORK_MODULE_TABLE_STATE_SAVE_EXPORT,
} from "../src/fork-activation-registry";
import {
  WPK_FORK_REFERENCE_IMPORT_GC_CAPTURE_LAYOUT,
} from "../src/generated/abi";

const PAGE_SIZE = 65_536;

function emptyCatalog(): WebAssembly.Table {
  return new WebAssembly.Table({
    element: "anyfunc",
    initial: 0,
    maximum: 0,
  });
}

function emptyStaticRootCatalog(): WebAssembly.Table {
  return new WebAssembly.Table({
    element: "externref",
    initial: 0,
    maximum: 0,
  });
}

function funcrefTableActivation(): {
  readonly instance: WebAssembly.Instance;
  readonly functionCatalog: WebAssembly.Table;
  readonly mutableTable: WebAssembly.Table;
} {
  const dir = mkdtempSync(join(tmpdir(), "kandelo-table-patch-"));
  const wat = join(dir, "table-patch.wat");
  const wasm = join(dir, "table-patch.wasm");
  writeFileSync(wat, `(module
    (table $catalog (export "__wpk_fork_function_catalog") 2 2 funcref)
    (table $mutable (export "__wpk_fork_table_3") 2 4 funcref)
    (func $first (result i32) i32.const 17)
    (func $second (result i32) i32.const 29)
    (elem (table $catalog) (i32.const 0) func $first $second)
  )`);
  execFileSync("wat2wasm", [wat, "-o", wasm]);
  const instance = new WebAssembly.Instance(
    new WebAssembly.Module(readFileSync(wasm)),
  );
  return {
    instance,
    functionCatalog:
      instance.exports.__wpk_fork_function_catalog as WebAssembly.Table,
    mutableTable: instance.exports.__wpk_fork_table_3 as WebAssembly.Table,
  };
}

function registration(
  activationId: number,
  calls: string[],
  options: {
    clear?: () => void;
    abort?: () => void;
  } = {},
): ForkActivationRegistration {
  return {
    activationId,
    instance: {
      exports: {
        wpk_fork_state: () => 0,
        [FORK_MODULE_TABLE_STATE_SAVE_EXPORT]: (id: number) => { calls.push(`save-tables:${id}`); },
        [FORK_MODULE_TABLE_STATE_RESTORE_EXPORT]: (id: number) => { calls.push(`restore-tables:${id}`); },
      },
    } as unknown as WebAssembly.Instance,
    templateId: new Uint8Array(32).fill(activationId + 1),
    functionCatalog: emptyCatalog(),
    staticRootCatalog: emptyStaticRootCatalog(),
    staticRootHarvest: () => {},
    bootstrap: () => { calls.push(`bootstrap:${activationId}`); },
    typedReferenceProvider: {
      clear: options.clear ?? (() => { calls.push(`clear:${activationId}`); }),
      abort: options.abort ?? (() => { calls.push(`abort:${activationId}`); }),
    },
  };
}

const machine = new ForkCoreMachine();
const MODULE = { prefix: 8 };

/** A thread of a program whose memory grows with each mapping. */
function registry(memory: WebAssembly.Memory, label: string): ForkActivationRegistry {
  const mappings = {
    allocate: (bytes: number) => memory.grow(bytes / PAGE_SIZE) * PAGE_SIZE,
    deallocate: () => {},
  };
  return new ForkActivationRegistry(memory, label, machine.thread(memory, label, { mappings }));
}

/** The changed pages of a table, as a module's own code asks for them. */
function changedPages(owner: ForkActivationRegistry, activationId: number, tableOwner: number): bigint[] {
  const core = owner.forkCore(activationId);
  return Array.from({ length: core.changedPages(activationId, tableOwner) },
    (_, ordinal) => core.changedPage(activationId, tableOwner, ordinal));
}

describe("ForkActivationRegistry", () => {
  it("binds GC layout capture in the generated slot/activation/layout order", () => {
    const memory = new WebAssembly.Memory({ initial: 2 });
    const owner = registry(memory, "GC capture import");
    const capture = vi.spyOn(owner, "captureGcLayout").mockReturnValue(23);
    const imports = buildForkActivationStateImports(7, owner);
    const captureLayout = imports[
      WPK_FORK_REFERENCE_IMPORT_GC_CAPTURE_LAYOUT
    ] as CallableFunction;

    expect(captureLayout(5, 7, 11)).toBe(23);
    expect(capture).toHaveBeenCalledWith(7, 5, 11);
    expect(() => captureLayout(7, 5, 11)).toThrow(
      "activation 7 cannot select GC layout for activation 5",
    );
  });

  it("saves and restores the tables of every activation in the order of their ids", () => {
    const memory = new WebAssembly.Memory({ initial: 8 });
    const calls: string[] = [];
    const one = registry(memory, "one thread");
    one.registerActivation(registration(7, calls), MODULE);
    one.registerActivation(registration(0, calls), MODULE);
    one.bootstrapActivation(0);
    one.bootstrapActivation(7);
    const records = one.captureTableState();
    // Another thread needs what was saved. This one keeps no root of it.
    expect(calls.splice(0)).toEqual([
      "bootstrap:0", "bootstrap:7", "save-tables:0", "save-tables:7", "abort:0", "abort:7",
    ]);

    const other = registry(memory, "another thread");
    other.registerActivation(registration(0, calls), MODULE);
    expect(() => other.restoreTableState(records)).toThrow("a module that was saved is not there");
    calls.splice(0);
    other.registerActivation(registration(7, calls), MODULE);
    other.restoreTableState(records);
    expect(calls).toEqual(["restore-tables:0", "restore-tables:7", "clear:0", "clear:7"]);
  });

  it("drops every provider root even when one cleanup reports an error", () => {
    const memory = new WebAssembly.Memory({ initial: 8 });
    const calls: string[] = [];
    const owner = registry(memory, "cleanup");
    owner.registerActivation(registration(0, calls, {
      abort: () => {
        calls.push("abort:0");
        throw new Error("first cleanup failed");
      },
    }), MODULE);
    owner.registerActivation(registration(1, calls), MODULE);
    owner.steps({}).references("begin");

    expect(() => owner.abort()).toThrow("first cleanup failed");
    expect(calls.slice(-2)).toEqual(["abort:0", "abort:1"]);
    // Only an idle registry does this.
    owner.unregisterActivation(1);
  });

  it("keeps weak static identity across later forks and forgets it on unregister", () => {
    const memory = new WebAssembly.Memory({ initial: 8 });
    const root = Object.freeze({ segment: "already dropped" });
    const harvest = new WebAssembly.Table({
      element: "externref",
      initial: 1,
      maximum: 1,
    });
    harvest.set(0, root);
    const owner = registry(memory, "static roots");
    owner.registerActivation({
      ...registration(0, []),
      staticRootCatalog: harvest,
      staticRootHarvest: () => {},
    }, MODULE);
    expect(harvest.get(0)).toBeNull();

    for (let fork = 0; fork < 2; fork++) {
      owner.steps({}).references("begin");
      expect(owner.currentReferences().encodeExternref(root)).toBe(1);
      owner.abort();
    }

    owner.unregisterActivation(0);
    owner.steps({}).references("begin");
    expect(() => owner.currentReferences().encodeExternref(root)).toThrow(
      "fork: the program holds a value of its host",
    );
    owner.abort();
  });

  it("keeps table owner ordinals activation-local", () => {
    const memory = new WebAssembly.Memory({ initial: 2 });
    const owner = registry(memory, "tables");
    owner.registerActivation(registration(0, []), MODULE);
    owner.registerActivation(registration(1, []), MODULE);
    expect(changedPages(owner, 0, 3)).toEqual([]);
    owner.forkCore(0).markTable(0, 3, 1n, 1n);
    owner.forkCore(1).markTable(1, 3, 9n, 1n);
    expect(changedPages(owner, 0, 3)).toEqual([1n]);
    expect(changedPages(owner, 1, 3)).toEqual([9n]);
    expect(() => owner.forkCore(1).changedPage(1, 3, 1)).toThrow("a table has fewer changed pages");
  });

  it("attributes host table mutations to every catalog alias", () => {
    const memory = new WebAssembly.Memory({ initial: 2 });
    const table = new WebAssembly.Table({
      element: "anyfunc",
      initial: 2_048,
      maximum: 4_096,
    });
    const owner = registry(memory, "host table mutation");
    const attached = machine.attached;
    const first = registration(0, []);
    const second = registration(1, []);
    owner.registerActivation({
      ...first,
      instance: {
        exports: { __wpk_fork_table_3: table },
      } as unknown as WebAssembly.Instance,
    }, MODULE);
    owner.registerActivation({
      ...second,
      instance: {
        exports: { __wpk_fork_table_9: table },
      } as unknown as WebAssembly.Instance,
    }, MODULE);
    // A thread that only loads libraries keeps nothing in the kernel.
    expect(machine.attached).toBe(attached);
    expect(owner.forkCore(0).savesTable(0, 3)).toBe(true);
    expect(owner.forkCore(1).savesTable(1, 9)).toBe(false);

    // The range crosses the ABI-defined 1,024-entry sparse-page boundary.
    owner.markTableMutation(table, 1_023, 2);
    for (const [activationId, tableOwner] of [[0, 3], [1, 9]] as const) {
      expect(changedPages(owner, activationId, tableOwner)).toEqual([0n, 1n]);
    }

    // Catalog removal must neither retain nor keep writing the unloaded
    // activation's coordinate.
    owner.unregisterActivation(0);
    expect(owner.forkCore(1).savesTable(1, 9)).toBe(true);
    owner.markTableMutation(table, 2_048, 1);
    expect(changedPages(owner, 1, 9)).toEqual([0n, 1n, 2n]);
  });

  it("rejects host mutations of tables outside activation catalogs", () => {
    const memory = new WebAssembly.Memory({ initial: 2 });
    const owner = registry(memory, "unknown host table");
    const table = new WebAssembly.Table({
      element: "anyfunc",
      initial: 1,
      maximum: 1,
    });
    expect(() => owner.markTableMutation(table, 0, 1)).toThrow(
      "outside the registered fork catalogs",
    );
  });

  it("replays funcref/null table patches through fresh activation catalogs", () => {
    const parentMemory = new WebAssembly.Memory({ initial: 2 });
    const parent = registry(parentMemory, "parent table patch");
    const parentModule = funcrefTableActivation();
    parent.registerActivation({
      ...registration(0, []),
      instance: parentModule.instance,
      functionCatalog: parentModule.functionCatalog,
    }, MODULE);
    // A second activation aliases the same physical process Table. The patch
    // target deliberately uses that non-canonical coordinate.
    parent.registerActivation({
      ...registration(1, []),
      instance: {
        exports: { __wpk_fork_table_9: parentModule.mutableTable },
      } as unknown as WebAssembly.Instance,
    }, MODULE);

    const parentFirst = parentModule.functionCatalog.get(0);
    const parentSecond = parentModule.functionCatalog.get(1);
    parentModule.mutableTable.set(0, parentFirst);
    parentModule.mutableTable.set(1, parentFirst);
    const first = parent.captureFuncrefTablePatch(1, 9, 0, 2);
    expect(first).toEqual({
      activationId: 1,
      ownerId: 9,
      start: 0,
      tableLength: 2,
      runs: [{
        length: 2,
        function: { activationId: 0, ordinal: 0 },
      }],
    });
    parentModule.mutableTable.grow(2, parentSecond);
    const growth = parent.captureFuncrefTablePatch(1, 9, 2, 2);

    const childMemory = new WebAssembly.Memory({ initial: 2 });
    const child = registry(childMemory, "child table patch");
    const childModule = funcrefTableActivation();
    child.registerActivation({
      ...registration(0, []),
      instance: childModule.instance,
      functionCatalog: childModule.functionCatalog,
    }, MODULE);
    child.registerActivation({
      ...registration(1, []),
      instance: {
        exports: { __wpk_fork_table_9: childModule.mutableTable },
      } as unknown as WebAssembly.Instance,
    }, MODULE);
    child.applyFuncrefTablePatch({ ...first!, generation: 1 });
    child.applyFuncrefTablePatch({ ...growth!, generation: 2 });

    expect(childModule.mutableTable.length).toBe(4);
    expect(childModule.mutableTable.get(0)).toBe(
      childModule.functionCatalog.get(0),
    );
    expect(childModule.mutableTable.get(1)).toBe(
      childModule.functionCatalog.get(0),
    );
    expect(childModule.mutableTable.get(2)).toBe(
      childModule.functionCatalog.get(1),
    );
    expect(childModule.mutableTable.get(3)).toBe(
      childModule.functionCatalog.get(1),
    );
    expect(childModule.mutableTable.get(0)).not.toBe(parentFirst);
    expect(changedPages(child, 0, 3)).toEqual([0n]);
    expect(changedPages(child, 1, 9)).toEqual([0n]);
  });

  it("routes non-funcref table values to the typed checkpoint", () => {
    const memory = new WebAssembly.Memory({ initial: 2 });
    const owner = registry(memory, "typed table fallback");
    const table = new WebAssembly.Table({
      element: "externref",
      initial: 1,
      maximum: 1,
    });
    table.set(0, Object.freeze({ processHandle: 47 }));
    owner.registerActivation({
      ...registration(0, []),
      instance: {
        exports: { __wpk_fork_table_4: table },
      } as unknown as WebAssembly.Instance,
    }, MODULE);
    expect(owner.captureFuncrefTablePatch(0, 4, 0, 1)).toBeNull();
  });
});
