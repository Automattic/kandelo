/**
 * What the host does for the references of a fork: knows which are the same,
 * and has the right module make them again. The list of them is Rust and has
 * tests of its own (crates/process-runtime/tests/references.rs). Modules that
 * really save objects and exceptions are in module_gc_codec_node.rs and
 * module_exception_codec_node.rs of crates/fork-instrument.
 */
import { describe, expect, it } from "vitest";
import { ForkAnyrefTransitTable } from "../src/program/fork-anyref-transit";
import { ForkFunctionCatalog, tableFunctions } from "../src/program/fork-function-catalog";
import { type ForkReferenceModule, ForkReferences } from "../src/program/fork-references";
import { ForkStaticRootCatalog } from "../src/program/fork-static-root-catalog";
import type { ForkCore } from "../src/program/fork-core";
import {
  ForkCoreOperation,
  WPK_FORK_GC_CODEC_HEADER_SIZE,
  WPK_FORK_GC_CODEC_MAGIC,
  WPK_FORK_GC_CODEC_VERSION,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_ANYREF,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXNREF,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXTERNREF,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF,
} from "../src/generated/abi";
import { ForkCoreComputer } from "./support/fork-core-fixture";

const PAGE = 65_536;
/** Of the program's own memory. */
const VALUES = 4096;
const computer = new ForkCoreComputer();
const { exports: gc } = new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array([
  // (module (type $pair (struct (field (mut anyref)))) (type (func (result anyref)))
  //   (func (export "object") (result anyref) (struct.new_default $pair)))
  0, 97, 115, 109, 1, 0, 0, 0, 1, 9, 2, 0x5f, 1, 0x6e, 1, 0x60, 0, 1, 0x6e,
  3, 2, 1, 1, 7, 10, 1, 6, 111, 98, 106, 101, 99, 116, 0, 0, 10, 7, 1, 5, 0, 0xfb, 1, 0, 0x0b,
])));
const newObject = gc.object as () => object;

/** One structure that can be made empty: 4 bytes and a reference. */
function layouts(): Uint8Array {
  const bytes = new Uint8Array(WPK_FORK_GC_CODEC_HEADER_SIZE + 44 + 24);
  const view = new DataView(bytes.buffer);
  bytes.set(WPK_FORK_GC_CODEC_MAGIC);
  view.setUint16(4, WPK_FORK_GC_CODEC_VERSION, true);
  view.setUint16(6, WPK_FORK_GC_CODEC_HEADER_SIZE, true);
  view.setUint32(8, 1, true);
  view.setUint32(12, 2, true);
  const words = [1, 9, 1 | 2 << 16, 4, 0, 2, 0xffff_ffff, 1, 0, 0, 0, 3, 0, 0xffff_ffff, 8 | 4 << 8, 0xffff_ffff, 0];
  words.forEach((word, index) => view.setUint32(16 + index * 4, word >>> 0, true));
  return bytes;
}

interface Program {
  readonly core: ForkCore;
  readonly references: ForkReferences;
  readonly transit: ForkAnyrefTransitTable;
  readonly functions: readonly CallableFunction[];
  readonly memory: WebAssembly.Memory;
  readonly calls: string[];
}

/** A thread with two modules: functions in both, and a static root and objects in module 7. */
function program(memory = new WebAssembly.Memory({ initial: 4 }), root: object = Object.freeze({ root: true })): Program {
  const calls: string[] = [];
  const core = computer.thread(memory, "test", {
    mappings: {
      allocate: (bytes) => memory.grow(bytes / PAGE) * PAGE,
      deallocate: () => {},
    },
  });
  const functions = new ForkFunctionCatalog();
  const own = [newInstance(), newInstance()].map(({ exports }) => exports.object as CallableFunction);
  own.forEach((value, index) => {
    const table = new WebAssembly.Table({ element: "anyfunc", initial: 1 });
    table.set(0, value);
    functions.register(index * 7, tableFunctions(table, "module"));
  });
  const roots = new ForkStaticRootCatalog();
  const table = new WebAssembly.Table({ element: "externref", initial: 1 });
  table.set(0, root);
  roots.register(7, table);
  const transit = new ForkAnyrefTransitTable();
  const modules: ForkReferenceModule[] = [0, 7].map((activationId) => ({
    activationId,
    objects: {
      layouts,
      probe: () => 0n,
      encodeSlot: () => { throw new Error("not in this test"); },
      allocate: (id) => { calls.push(`${activationId} allocates ${id}`); transit.set(id + 1, newObject()); },
      fill: (id) => { calls.push(`${activationId} fills ${id}`); },
    },
    exceptions: {
      materialize: (id) => { calls.push(`${activationId} makes ${id}`); },
      clear: () => { calls.push(`${activationId} clears`); },
      abort: () => { calls.push(`${activationId} aborts`); },
    },
  }));
  const references = new ForkReferences(
    core, functions, roots, transit, (id) => modules.find(({ activationId }) => activationId === id)!, () => modules);
  return { core, references, transit, functions: own, memory, calls };
}

const instanceModule = new WebAssembly.Module(new Uint8Array([
  0, 97, 115, 109, 1, 0, 0, 0, 1, 4, 1, 0x60, 0, 0, 3, 2, 1, 0, 7, 10, 1, 6, 111, 98, 106, 101, 99, 116, 0, 0,
  10, 4, 1, 2, 0, 0x0b,
]));
const newInstance = (): WebAssembly.Instance => new WebAssembly.Instance(instanceModule);

const nothing = { call: () => 0, identity: () => new Uint8Array(32), references: () => {} };

/** Save tables, among them the references that `save` gives, and return the records. */
function saved({ core, references }: Program, save: () => void): number {
  return core.saveTables({
    ...nothing,
    references: (step) => {
      if (step === "begin") {
        references.begin();
        save();
      } else references.end(true);
    },
  });
}

/** Another thread or process whose memory has these records. */
function reader(parent: Program, records: number, root?: object): Program {
  const child = program(parent.memory, root);
  child.core.openReferences(records);
  return child;
}

describe("the references of a fork", () => {
  it("gives a child its own functions and roots for its parent's", () => {
    const parent = program();
    const ids: number[] = [];
    const root = Object.freeze({ root: "parent" });
    const withRoot = program(parent.memory, root);
    const records = saved(withRoot, () => {
      const { references, functions } = withRoot;
      ids.push(references.encodeFuncref(functions[1]), references.encodeExternref(functions[0]),
        references.encodeExternref(root), references.encodeExternref(root), references.encodeFuncref(null));
    });
    expect(ids).toEqual([1, 2, 3, 3, 0]);

    const childRoot = Object.freeze({ root: "child" });
    const { references, functions, transit } = reader(withRoot, records, childRoot);
    expect(references.decodeFuncref(1)).toBe(functions[1]);
    expect(references.decodeExternref(2)).toBe(functions[0]);
    expect(references.decodeFuncref(0)).toBeNull();
    expect(references.materialize(3, WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXTERNREF)).toBe(childRoot);
    references.make();
    expect(transit.get(4)).toBe(childRoot);
    expect(references.decodeExternref(3)).toBe(childRoot);
    expect(() => references.decodeFuncref(3)).toThrow("fork reference 3 is not a function");
    expect(() => references.decodeFuncref(4)).toThrow("a fork did not save this reference");
  });

  it("refuses to fork with a value of the host", () => {
    const parent = program();
    expect(() => saved(parent, () => { parent.references.encodeExternref({ host: "value" }); }))
      .toThrow("fork: the program holds a value of its host, which a child cannot have");
    expect(() => saved(parent, () => { parent.references.encodeFuncref(() => {}); }))
      .toThrow("funcref is absent from the process module catalogs");
    expect(parent.calls).toEqual(["0 aborts", "7 aborts", "0 aborts", "7 aborts"]);
  });

  it("saves an object once and has its module make it before it is used", () => {
    const parent = program();
    const { core, references, transit } = parent;
    const [one, two] = [newObject(), newObject()];
    const ids: number[] = [];
    const records = saved(parent, () => {
      for (const object of [one, two, one]) {
        transit.set(0, object);
        ids.push(references.lookUpSlot(7, 0), references.claimSlot(0));
      }
      // Each refers to the other.
      for (const [id, other] of [[1, 2], [2, 1]] as const) {
        const list = references.beginList(1);
        references.appendToList(list, other);
        new DataView(parent.memory.buffer).setUint32(VALUES, 40 + id, true);
        references.defineObject(7, id, 9, 1, 1, VALUES, 4, references.finishList(list));
      }
    });
    expect(ids).toEqual([0, 1, 0, 2, 1, 1]);

    const child = reader(parent, records);
    const made = child.references.materialize(1, WPK_FORK_MODULE_STATE_GLOBAL_TYPE_ANYREF);
    expect(made).toBe(child.transit.get(2));
    expect(child.calls).toEqual(["7 allocates 1", "7 allocates 2", "7 fills 1", "7 fills 2"]);
    child.references.make();
    expect(child.calls).toHaveLength(4);
    expect(child.references.layoutOf(2, 7)).toBe(1);
    expect(child.references.layoutOf(2, 0)).toBe(-1);
    expect(child.references.valueBytes(2, 7, 1)).toBe(4);
    const list = child.references.loadObject(2, 7, 9, 1, 1, VALUES + 16, 4);
    expect(new DataView(child.memory.buffer).getUint32(VALUES + 16, true)).toBe(42);
    expect(child.references.inList(list, 0)).toBe(1);
    // Nothing of a fork stays behind.
    child.references.end(false);
    expect(child.transit.get(2)).toBeNull();
    core.releaseRecords(records);
  });

  it("saves how an object was made, and says which layout to save it with", () => {
    const { references, transit } = program();
    const object = newObject();
    transit.set(0, object);
    expect(references.layoutOfSlot(7, 0, 1)).toBe(1);
    const token = references.beginProvenance(7, 0, 5, 3n, -1n, 1);
    expect(() => references.endProvenance(token + 1)).toThrow(`fork provenance ${token + 1} is not being recorded`);
    references.addProvenanceReference(token, 0, 0);
    expect(() => references.addProvenanceReference(token, 1, 0)).toThrow("fork provenance reference 1 is out of order");
    const again = references.beginProvenance(7, 0, 5, 3n, -1n, 1);
    references.addProvenanceReference(again, 0, 0);
    references.endProvenance(again);
    expect(references.layoutOfSlot(7, 0, 1)).toBe(5);
    // It outlives a fork, and only its module knows it.
    references.begin();
    transit.set(0, object);
    expect(references.layoutOfSlot(7, 0, 1)).toBe(5);
    expect(() => references.lookUpSlot(0, 0)).toThrow("not in this test");
  });

  it("keeps the identity of exceptions, and has their module make them", () => {
    const parent = program();
    const thrown = {};
    const records = saved(parent, () => {
      const { core, references } = parent;
      expect(references.lookUpException(thrown)).toBe(0);
      expect([references.claimException(thrown), references.claimException({}), references.claimException(thrown)])
        .toEqual([1, 2, 1]);
      expect(references.lookUpException(thrown)).toBe(1);
      core.defineException(1, 7, 3, 12, [VALUES, 0], [VALUES, 0]);
      core.defineException(2, 0, 0, 0, [VALUES, 0], [VALUES, 0]);
    });
    const child = reader(parent, records);
    child.references.make();
    expect(child.calls).toEqual(["7 makes 1", "0 makes 2"]);
    expect(child.references.exception(1)).toEqual({ module: 7, layout: 12 });
    expect(child.core.exceptionIndex(2)).toBe(2);
    expect(() => child.references.materialize(1, WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXNREF))
      .toThrow("fork reference 1 cannot be an import");
    expect(child.references.materialize(0, WPK_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF)).toBeNull();
    child.references.end(false);
    expect(child.calls.slice(2)).toEqual(["0 clears", "7 clears"]);
  });

  it("takes scratch memory in the program and gives it back", () => {
    const parent = program();
    saved(parent, () => {
      const one = parent.core.takeScratch(40);
      const two = parent.core.takeScratch(70_000);
      expect(() => parent.core.giveBackScratch(one, 40)).toThrow("scratch memory was not given back in order");
      parent.core.giveBackScratch(two, 70_000);
      parent.core.giveBackScratch(one, 40);
    });
  });

  it("fails outside a fork", () => {
    const { core, references, functions } = program();
    expect(() => references.encodeFuncref(functions[0])).toThrow("a program saves or makes a reference outside a fork");
    core.run(ForkCoreOperation.Cancel, nothing);
  });
});
