/**
 * What the host does for the references of a fork: knows which are the same,
 * and has the right module make an exception again. The list of them is Rust and
 * has tests of its own (crates/process-runtime/tests/references.rs). Modules
 * that really save exceptions are in module_exception_codec_node.rs of
 * crates/fork-instrument.
 */
import { describe, expect, it } from "vitest";
import { ForkFunctionCatalog, tableFunctions } from "../src/program/fork-function-catalog";
import { type ForkReferenceExceptions, ForkReferences } from "../src/program/fork-references";
import type { ForkCore } from "../src/program/fork-core";
import {
  ForkCoreOperation,
  KANDELO_FORK_MODULE_STATE_GLOBAL_TYPE_EXNREF,
  KANDELO_FORK_MODULE_STATE_GLOBAL_TYPE_EXTERNREF,
  KANDELO_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF,
} from "../src/generated/abi";
import { ForkCoreComputer } from "./support/fork-core-fixture";

const PAGE = 65_536;
/** Of the program's own memory. */
const VALUES = 4096;
const computer = new ForkCoreComputer();

interface Program {
  readonly core: ForkCore;
  readonly references: ForkReferences;
  readonly functions: readonly CallableFunction[];
  readonly memory: WebAssembly.Memory;
  readonly calls: string[];
}

/** A thread with two modules, 0 and 7, each with a function. */
function program(memory = new WebAssembly.Memory({ initial: 4 })): Program {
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
  const modules = new Map<number, ForkReferenceExceptions>([0, 7].map((activationId) => [activationId, {
    materialize: (id) => { calls.push(`${activationId} makes ${id}`); },
    clear: () => { calls.push(`${activationId} clears`); },
    abort: () => { calls.push(`${activationId} aborts`); },
  }]));
  const references = new ForkReferences(core, functions, (id) => modules.get(id), () => [...modules.values()]);
  return { core, references, functions: own, memory, calls };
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
function reader(parent: Program, records: number): Program {
  const child = program(parent.memory);
  child.core.openReferences(records);
  return child;
}

describe("the references of a fork", () => {
  it("gives a child its own functions for its parent's", () => {
    const parent = program();
    const ids: number[] = [];
    const records = saved(parent, () => {
      const { references, functions } = parent;
      ids.push(references.encodeFuncref(functions[1]), references.encodeExternref(functions[0]),
        references.encodeFuncref(functions[1]), references.encodeFuncref(null));
    });
    expect(ids).toEqual([1, 2, 1, 0]);

    const { references, functions } = reader(parent, records);
    expect(references.decodeFuncref(1)).toBe(functions[1]);
    expect(references.materialize(2, KANDELO_FORK_MODULE_STATE_GLOBAL_TYPE_EXTERNREF)).toBe(functions[0]);
    expect(references.decodeFuncref(0)).toBeNull();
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
    expect(() => child.references.materialize(1, KANDELO_FORK_MODULE_STATE_GLOBAL_TYPE_EXNREF))
      .toThrow("fork reference 1 cannot be an import");
    expect(child.references.materialize(0, KANDELO_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF)).toBeNull();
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
