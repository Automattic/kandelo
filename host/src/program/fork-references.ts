// The references that a program saves when it forks: to functions and
// exceptions. The list of them, and the order in which a child makes them
// again, is Rust (crates/process-runtime/src/references.rs).
//
// WHY JavaScript: only the engine knows whether two references are the same
// one, and only its host can hold them, look them up in a module's table and
// call the module's code that makes them.

import { type ForkCore, ForkReferenceSource } from "./fork-core";
import type { ForkFunctionCatalog } from "./fork-function-catalog";
import {
  KANDELO_FORK_MODULE_STATE_GLOBAL_TYPE_EXTERNREF,
  KANDELO_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF,
} from "../generated/abi";

/** A child cannot have a value of its parent's host, and no import gives a program one. Its `fork` fails. */
export function refuseHostValue(what: string): never {
  throw new Error(`fork: the program holds ${what} of its host, which a child cannot have`);
}

/** A module's code for its exceptions. */
export interface ForkReferenceExceptions {
  materialize(id: number): void;
  clear(): void;
  abort(): void;
}

export class ForkReferences {
  /** The numbers of the exceptions that were saved. */
  readonly #exceptions = new Map<unknown, number>();

  constructor(
    private readonly core: ForkCore,
    private readonly functions: ForkFunctionCatalog,
    private readonly exceptionsOf: (activationId: number) => ForkReferenceExceptions | undefined,
    private readonly everyModule: () => readonly (ForkReferenceExceptions | undefined)[],
  ) {}

  /** Hold nothing of an earlier fork, however that ended. */
  begin(): void {
    this.#exceptions.clear();
  }

  // Functions, and values of the host.

  encodeFuncref(value: unknown): number {
    const recipe = this.functions.encode(value);
    return recipe === null ? 0 : this.core.addReference(ForkReferenceSource.Function, recipe.moduleActivation, recipe.ordinal);
  }

  encodeExternref(value: unknown): number {
    // A function can become an `externref`.
    if (value === null || typeof value === "function") return this.encodeFuncref(value);
    return refuseHostValue("a value");
  }

  decodeFuncref(id: number): CallableFunction | null {
    if (id === 0) return null;
    const { source, module, detail } = this.core.reference(id);
    if (source !== ForkReferenceSource.Function) throw new Error(`fork reference ${id} is not a function`);
    return this.functions.decode({ moduleActivation: module, ordinal: detail });
  }

  // Lists of references.

  beginList(length: number): number {
    return this.core.beginList(length);
  }

  appendToList(list: number, id: number): void {
    this.core.appendToList(list, id);
  }

  finishList(list: number): number {
    return this.core.finishList(list);
  }

  inList(list: number, index: number): number {
    return this.core.inList(list, index);
  }

  // Exceptions.

  /** The number of an exception that was saved, or 0. */
  lookUpException(value: unknown): number {
    return this.#exceptions.get(value) ?? 0;
  }

  claimException(value: unknown): number {
    let id = this.#exceptions.get(value);
    if (id === undefined) {
      id = this.core.addReference(ForkReferenceSource.Exception, 0, 0);
      this.#exceptions.set(value, id);
    }
    return id;
  }

  /** The module that can throw a saved exception, and its layout. */
  exception(id: number): { readonly module: number; readonly layout: number } | null {
    const { source, module, detail } = this.core.reference(id);
    return source === ForkReferenceSource.Exception ? { module, layout: detail } : null;
  }

  // Making them again.

  /** Make the reference `root`, or all of them for 0, with the modules that exist. */
  make(root = 0): void {
    for (let next; (next = this.core.makeReference(root)) !== null;) {
      const exceptions = this.exceptionsOf(next.module);
      if (exceptions === undefined) throw new Error(`fork module activation ${next.module} cannot make exceptions`);
      exceptions.materialize(next.id);
    }
  }

  /** The value of an import that a module had, for a child that is about to instantiate the module. */
  materialize(id: number, typeCode: number): unknown {
    if (id === 0) return null;
    if (typeCode !== KANDELO_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF && typeCode !== KANDELO_FORK_MODULE_STATE_GLOBAL_TYPE_EXTERNREF) {
      throw new Error(`fork reference ${id} cannot be an import of type ${typeCode}`);
    }
    return this.decodeFuncref(id);
  }

  /** The program has its references back, or the fork was given up: hold none of them. */
  end(failed: boolean): void {
    let failure: unknown;
    for (const exceptions of this.everyModule()) {
      try {
        if (failed) exceptions?.abort();
        else exceptions?.clear();
      } catch (error) {
        failure ??= error;
      }
    }
    this.begin();
    if (failure !== undefined) throw failure;
  }
}
