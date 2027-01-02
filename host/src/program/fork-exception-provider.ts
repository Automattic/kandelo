// The exceptions that a program holds when it forks. Its modules save and make
// them (`program/fork-references.ts`); this passes one from a module to another.
//
// WHY JavaScript: a module can only catch what was thrown to it, and the
// host's code between two modules is what catches an exception of one and
// throws it to the other.

import type { ForkActivationExceptionProvider, ForkActivationRegistry } from "./fork-activation-registry";
import type { ForkCore } from "./fork-core";
import { refuseHostValue } from "./fork-references";
import {
  KANDELO_FORK_EXCEPTION_EXPORT_ABORT,
  KANDELO_FORK_EXCEPTION_EXPORT_CLEAR,
  KANDELO_FORK_EXCEPTION_EXPORT_ENCODE_INGRESS,
  KANDELO_FORK_EXCEPTION_EXPORT_MATERIALIZE,
  KANDELO_FORK_EXCEPTION_EXPORT_THROW_RECIPE,
  KANDELO_FORK_EXCEPTION_EXPORT_THROW_SLOT,
  KANDELO_FORK_EXCEPTION_IMPORT_ACTIVATION,
  KANDELO_FORK_EXCEPTION_IMPORT_BROKER_ENCODE,
  KANDELO_FORK_EXCEPTION_IMPORT_BROKER_THROW_RECIPE,
  KANDELO_FORK_EXCEPTION_IMPORT_CACHE_INDEX,
  KANDELO_FORK_EXCEPTION_IMPORT_CLAIM,
  KANDELO_FORK_EXCEPTION_IMPORT_DEFINE,
  KANDELO_FORK_EXCEPTION_IMPORT_INGRESS_THROW,
  KANDELO_FORK_EXCEPTION_IMPORT_LOAD,
  KANDELO_FORK_EXCEPTION_IMPORT_LOOKUP,
  KANDELO_FORK_EXCEPTION_IMPORT_ROUTE,
  KANDELO_FORK_REFERENCE_IMPORT_SCRATCH_RELEASE,
  KANDELO_FORK_REFERENCE_IMPORT_SCRATCH_RESERVE,
} from "../generated/abi";
import type { TrapImportFailure } from "./process-import-failure";

type GuestNumber = number | bigint;

export const FORK_EXCEPTION_BROKER_THROW_RECIPE_IMPORT = KANDELO_FORK_EXCEPTION_IMPORT_BROKER_THROW_RECIPE;
export const FORK_EXCEPTION_INGRESS_THROW_IMPORT = KANDELO_FORK_EXCEPTION_IMPORT_INGRESS_THROW;

/** These imports throw exceptions of the program. Their own failures are something else. */
export function isForkExceptionReraiseImport(name: string): boolean {
  return name === FORK_EXCEPTION_BROKER_THROW_RECIPE_IMPORT || name === FORK_EXCEPTION_INGRESS_THROW_IMPORT;
}

/** The exports of a module that save, make and throw its exceptions. */
export function forkExceptionProviderFromInstance(
  instance: WebAssembly.Instance,
  onFailure?: TrapImportFailure,
): ForkActivationExceptionProvider {
  const call = (name: string): CallableFunction => {
    const value = instance.exports[name];
    if (typeof value !== "function") throw new Error(`fork exception provider is missing function export ${name}`);
    return value as CallableFunction;
  };
  const throwSlot = call(KANDELO_FORK_EXCEPTION_EXPORT_THROW_SLOT);
  const throwRecipe = call(KANDELO_FORK_EXCEPTION_EXPORT_THROW_RECIPE);
  const encodeIngress = call(KANDELO_FORK_EXCEPTION_EXPORT_ENCODE_INGRESS);
  const materialize = call(KANDELO_FORK_EXCEPTION_EXPORT_MATERIALIZE);
  const clear = call(KANDELO_FORK_EXCEPTION_EXPORT_CLEAR);
  const abort = call(KANDELO_FORK_EXCEPTION_EXPORT_ABORT);
  return {
    throwSlot: (slot) => { throwSlot(slot); },
    throwRecipe(id): never {
      let failure: unknown;
      try {
        throwRecipe(id);
        failure = new Error(`fork exception ${id} was not thrown`);
      } catch (error) {
        // The export throws an exception of the program. A trap in it is a
        // failure of the generated code.
        if (!(onFailure && error instanceof WebAssembly.RuntimeError)) throw error;
        failure = error;
      }
      if (onFailure) return onFailure(failure);
      throw failure;
    },
    encodeIngress: (token) => encodeIngress(token) as number,
    materialize: (id) => { materialize(id); },
    clear: () => { clear(); },
    abort: () => { abort(); },
  };
}

function catchSlot(provider: ForkActivationExceptionProvider, slot: number): unknown {
  try {
    provider.throwSlot(slot);
  } catch (value) {
    return value;
  }
  throw new Error(`fork exception slot ${slot} returned without throwing`);
}

/** Passes an exception on to the module that declares its tag. */
export class ForkExceptionBroker {
  private nextToken = 1;
  /** What a module is about to ask for by its token. */
  private readonly ingress = new Map<number, unknown>();
  private readonly probes: unknown[] = [];

  constructor(
    private readonly registry: ForkActivationRegistry,
    private readonly label: string,
  ) {}

  /** Save an exception that the module `sourceActivation` does not know, by the first module that does. */
  encodeFromSlot(sourceActivation: number, slot: number): number {
    const value = catchSlot(this.requireProvider(sourceActivation), slot);
    // A module that is asked and does not know it either asks in its turn.
    if (this.probes.length !== 0 && Object.is(this.probes[this.probes.length - 1], value)) return 0;

    const token = this.nextToken;
    this.nextToken = token === 0x7fff_ffff ? 1 : token + 1;
    this.ingress.set(token, value);
    try {
      for (const { activationId, exceptionProvider } of this.registry.activations()) {
        if (activationId === sourceActivation || exceptionProvider === undefined) continue;
        this.probes.push(value);
        try {
          const id = exceptionProvider.encodeIngress(token);
          if (id !== 0) return id;
        } finally {
          this.probes.pop();
        }
      }
      return refuseHostValue("a caught error");
    } finally {
      this.ingress.delete(token);
    }
  }

  throwIngress(token: number, onFailure?: TrapImportFailure): never {
    if (this.ingress.has(token)) throw this.ingress.get(token);
    const failure = new Error(`${this.label}: unknown exception ingress token ${token}`);
    if (onFailure) return onFailure(failure);
    throw failure;
  }

  throwRecipe(id: number, onFailure?: TrapImportFailure): never {
    let provider: ForkActivationExceptionProvider;
    try {
      const exception = this.registry.references.exception(id);
      if (exception === null) throw new Error(`${this.label}: fork reference ${id} is not an exception`);
      provider = this.requireProvider(exception.module);
    } catch (error) {
      if (onFailure) return onFailure(error);
      throw error;
    }
    return provider.throwRecipe(id);
  }

  private requireProvider(activationId: number): ForkActivationExceptionProvider {
    const { exceptionProvider } = this.registry.getActivation(activationId);
    if (!exceptionProvider) throw new Error(`${this.label}: activation ${activationId} has no exception provider`);
    return exceptionProvider;
  }
}

/** What a module imports to save and make its exceptions. */
export function buildForkExceptionImports(options: {
  readonly activationId: number;
  readonly registry: ForkActivationRegistry;
  readonly core: ForkCore;
  readonly broker: ForkExceptionBroker;
  /** The imports exist before the instance does. */
  readonly provider: () => ForkActivationExceptionProvider;
  readonly onFailure?: TrapImportFailure;
}): Record<string, WebAssembly.ImportValue> {
  const { activationId, registry: { references }, core, broker, provider, onFailure } = options;
  return {
    [KANDELO_FORK_EXCEPTION_IMPORT_ACTIVATION]: new WebAssembly.Global({ value: "i32", mutable: false }, activationId),
    [KANDELO_FORK_EXCEPTION_IMPORT_LOOKUP]: (slot: number): number => references.lookUpException(catchSlot(provider(), slot)),
    [KANDELO_FORK_EXCEPTION_IMPORT_CLAIM]: (slot: number): number => references.claimException(catchSlot(provider(), slot)),
    [KANDELO_FORK_EXCEPTION_IMPORT_DEFINE]: (
      id: number, module: number, tag: number, layout: number, values: GuestNumber, bytes: number, ids: GuestNumber,
      count: number,
    ): void => core.defineException(id, module, tag, layout, [values, bytes], [ids, count]),
    [KANDELO_FORK_EXCEPTION_IMPORT_LOAD]: (
      id: number, module: number, tag: number, layout: number, values: GuestNumber, bytes: number, ids: GuestNumber,
      count: number,
    ): number => {
      core.loadException(id, module, tag, layout, [values, bytes], [ids, count]);
      return 1;
    },
    [KANDELO_FORK_EXCEPTION_IMPORT_ROUTE]: (id: number, module: number): number => {
      const exception = references.exception(id);
      return exception?.module === module ? exception.layout : -1;
    },
    [KANDELO_FORK_EXCEPTION_IMPORT_CACHE_INDEX]: (id: number): number => core.exceptionIndex(id),
    [KANDELO_FORK_EXCEPTION_IMPORT_BROKER_ENCODE]: (slot: number): number => broker.encodeFromSlot(activationId, slot),
    [KANDELO_FORK_EXCEPTION_IMPORT_BROKER_THROW_RECIPE]: (id: number): never => broker.throwRecipe(id, onFailure),
    [KANDELO_FORK_EXCEPTION_IMPORT_INGRESS_THROW]: (token: number): never => broker.throwIngress(token, onFailure),
    [KANDELO_FORK_REFERENCE_IMPORT_SCRATCH_RESERVE]: (bytes: GuestNumber): GuestNumber => core.takeScratch(bytes),
    [KANDELO_FORK_REFERENCE_IMPORT_SCRATCH_RELEASE]: (at: GuestNumber, bytes: GuestNumber): void =>
      core.giveBackScratch(at, bytes),
  };
}
