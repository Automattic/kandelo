// The references that a program saves when it forks: to functions, exceptions
// and objects of garbage-collected languages. The list of them, and the order
// in which a child makes them again, is Rust
// (crates/process-runtime/src/references.rs).
//
// WHY JavaScript: only the engine knows whether two references are the same
// one, and only its host can hold them, look them up in a module's table and
// call the module's code that makes them.

import type { ForkAnyrefTransitTable } from "./fork-anyref-transit";
import { type ForkCore, ForkReferenceSource } from "./fork-core";
import type { ForkFunctionCatalog } from "./fork-function-catalog";
import type { ForkStaticRootCatalog } from "./fork-static-root-catalog";
import {
  ForkCoreMake,
  WPK_FORK_GC_CODEC_SECTION,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_ANYREF,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXTERNREF,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF,
  WPK_FORK_REFERENCE_EXPORT_GC_ALLOCATE,
  WPK_FORK_REFERENCE_EXPORT_GC_ENCODE_SLOT,
  WPK_FORK_REFERENCE_EXPORT_GC_FILL,
  WPK_FORK_REFERENCE_EXPORT_GC_PROBE,
} from "../generated/abi";

type GuestNumber = number | bigint;

/** A module's code for its objects. They are in slots of the transit table, the reference `id` in slot `id + 1`. */
export interface ForkObjectCodec {
  /** The section that describes the layouts of its objects. */
  layouts(): Uint8Array;
  /** The layout and type of the object in a slot, if it is one of the module's; else 0. */
  probe(slot: number): bigint;
  /** Save the object in a slot and return its number. */
  encodeSlot(slot: number): number;
  allocate(id: number): void;
  fill(id: number): void;
}

export function forkObjectCodecFromInstance(module: WebAssembly.Module, instance: WebAssembly.Instance): ForkObjectCodec {
  const call = (name: string): CallableFunction => {
    const value = instance.exports[name];
    if (typeof value !== "function") throw new Error(`fork module activation is missing function export ${name}`);
    return value as CallableFunction;
  };
  const probe = call(WPK_FORK_REFERENCE_EXPORT_GC_PROBE);
  const encodeSlot = call(WPK_FORK_REFERENCE_EXPORT_GC_ENCODE_SLOT);
  const allocate = call(WPK_FORK_REFERENCE_EXPORT_GC_ALLOCATE);
  const fill = call(WPK_FORK_REFERENCE_EXPORT_GC_FILL);
  return {
    layouts: () => {
      const [section] = WebAssembly.Module.customSections(module, WPK_FORK_GC_CODEC_SECTION);
      if (section === undefined) throw new Error(`fork module activation has no section ${WPK_FORK_GC_CODEC_SECTION}`);
      return new Uint8Array(section);
    },
    probe: (slot) => probe(slot) as bigint,
    encodeSlot: (slot) => (encodeSlot(slot) as number) >>> 0,
    allocate: (id) => { allocate(id); },
    fill: (id) => { fill(id); },
  };
}

/** What a module's exceptions and objects are made with. */
export interface ForkReferenceModule {
  readonly activationId: number;
  readonly objects?: ForkObjectCodec;
  readonly exceptions?: {
    materialize(id: number): void;
    clear(): void;
    abort(): void;
  };
}

/** How an object was made that its contents alone cannot make again. */
interface Provenance {
  readonly activationId: number;
  readonly layoutId: number;
  readonly low: bigint;
  readonly high: bigint;
  readonly references: (object | null)[];
}

interface PendingProvenance {
  readonly token: number;
  readonly object: object;
  /** How many references are to be added. */
  readonly count: number;
  readonly record: Provenance;
}

/** A child cannot have a value of its parent's host, and no import gives a program one. Its `fork` fails. */
export function refuseHostValue(what: string): never {
  throw new Error(`fork: the program holds ${what} of its host, which a child cannot have`);
}

export class ForkReferences {
  /** The numbers of the objects and exceptions that were saved. */
  readonly #objects = new Map<unknown, number>();
  readonly #exceptions = new Map<unknown, number>();
  /** It lasts as long as the object. */
  #provenance = new WeakMap<object, Provenance>();
  #pending: PendingProvenance | null = null;
  #nextToken = 1;

  constructor(
    private readonly core: ForkCore,
    private readonly functions: ForkFunctionCatalog,
    private readonly staticRoots: ForkStaticRootCatalog,
    private readonly transit: ForkAnyrefTransitTable,
    private readonly module: (activationId: number) => ForkReferenceModule,
    private readonly modules: () => readonly ForkReferenceModule[],
  ) {}

  /** Hold nothing of an earlier fork, however that ended. */
  begin(): void {
    this.#pending = null;
    this.#release();
  }

  // Functions, and values of the host.

  encodeFuncref(value: unknown): number {
    const recipe = this.functions.encode(value);
    return recipe === null ? 0 : this.core.addReference(ForkReferenceSource.Function, recipe.moduleActivation, recipe.ordinal);
  }

  encodeExternref(value: unknown): number {
    if (value === null) return 0;
    // A function can become an `externref`, and an object of a module, too.
    if (typeof value === "function") return this.encodeFuncref(value);
    return this.#saved(value) || refuseHostValue("a value");
  }

  decodeFuncref(id: number): CallableFunction | null {
    if (id === 0) return null;
    const { source, module, detail } = this.core.reference(id);
    if (source !== ForkReferenceSource.Function) throw new Error(`fork reference ${id} is not a function`);
    return this.functions.decode({ moduleActivation: module, ordinal: detail });
  }

  decodeExternref(id: number): unknown {
    if (id === 0) return null;
    const { source } = this.core.reference(id);
    if (source === ForkReferenceSource.Root) return this.transit.get(id + 1);
    return this.decodeFuncref(id);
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

  // Objects.

  /** The number of an object that was saved, or that every instance of its module begins with; else 0. */
  #saved(value: unknown): number {
    const known = this.#objects.get(value);
    if (known !== undefined) return known;
    const root = this.staticRoots.encode(value);
    return root === null ? 0 : this.#add(value, ForkReferenceSource.Root, root.moduleActivation, root.ordinal);
  }

  #add(value: unknown, source: number, module: number, detail: number): number {
    const id = this.core.addReference(source, module, detail);
    this.#objects.set(value, id);
    this.#publish(id, value);
    return id;
  }

  #publish(id: number, value: unknown): void {
    this.transit.ensureRecipeSlot(id);
    this.transit.set(id + 1, value);
  }

  /** The object in a slot of the transit table. */
  #object(slot: number): object {
    const value = this.transit.get(slot);
    if ((typeof value !== "object" || value === null) && typeof value !== "function") {
      throw new TypeError(`fork transit slot ${slot} holds no object`);
    }
    return value as object;
  }

  lookUpSlot(activationId: number, slot: number): number {
    const provenance = this.#provenanceOf(this.transit.get(slot));
    // Modules can declare the same type. The one that made an object saves it.
    if (provenance !== undefined && provenance.activationId !== activationId) {
      return this.#codec(provenance.activationId).encodeSlot(slot);
    }
    return this.#saved(this.#object(slot));
  }

  /** The object in a slot is about to be saved. What it refers to can refer back to its number. */
  claimSlot(slot: number): number {
    const value = this.#object(slot);
    return this.#objects.get(value) ?? this.#add(value, ForkReferenceSource.Struct, 0, 0);
  }

  encodeNumber(value: number): number {
    const id = this.core.addReference(ForkReferenceSource.Number, 0, value);
    this.transit.ensureRecipeSlot(id);
    return id;
  }

  /** Save an object that the module `activationId` does not know. */
  encodeForeignSlot(activationId: number, slot: number): number {
    const provenance = this.#provenanceOf(this.transit.get(slot));
    if (provenance !== undefined && provenance.activationId !== activationId) {
      return this.#codec(provenance.activationId).encodeSlot(slot);
    }
    for (const { activationId: other, objects } of this.modules()) {
      if (other !== activationId && objects !== undefined && objects.probe(slot) !== 0n) return objects.encodeSlot(slot);
    }
    // No module knows it: a value of the host or a function that was made an `anyref`.
    const id = this.encodeExternref(this.transit.get(slot));
    this.transit.ensureRecipeSlot(id);
    return id;
  }

  /** The layout to save an object with: that of the instruction that made it, if it matters. */
  layoutOfSlot(activationId: number, slot: number, baseLayoutId: number): number {
    const provenance = this.#provenanceOf(this.transit.get(slot));
    return provenance?.activationId === activationId ? provenance.layoutId : baseLayoutId;
  }

  defineObject(
    activationId: number, id: number, type: number, layout: number, kind: number, values: GuestNumber,
    bytes: number, references: number,
  ): void {
    if (!this.core.hasLayouts(activationId)) this.core.addLayouts(activationId, this.#codec(activationId).layouts());
    const provenance = this.#provenanceOf(this.transit.get(id + 1));
    const made = provenance === undefined ? undefined : {
      layout: provenance.layoutId,
      low: provenance.low,
      high: provenance.high,
      references: this.#listOf(provenance.references),
    };
    this.core.defineObject(id, activationId, type, layout, kind === ARRAY, [values, bytes], references, made);
  }

  #listOf(values: readonly (object | null)[]): number {
    if (values.length === 0) return 0;
    const ids = values.map((value) => {
      if (value === null) return 0;
      this.transit.set(0, value);
      try {
        return this.encodeForeignSlot(-1, 0);
      } finally {
        this.transit.clearSlot(0);
      }
    });
    const list = this.core.beginList(ids.length);
    for (const id of ids) this.core.appendToList(list, id);
    return this.core.finishList(list);
  }

  /** The layout of an object that the module makes; 0 for a number, -1 for any other reference. */
  layoutOf(id: number, activationId: number): number {
    const { source, module, detail } = this.core.reference(id);
    if (source === ForkReferenceSource.Number) return 0;
    const isObject = source === ForkReferenceSource.Struct || source === ForkReferenceSource.Array;
    return isObject && module === activationId ? detail : -1;
  }

  valueBytes(id: number, activationId: number, layout: number): number {
    return this.core.valueBytes(id, activationId, layout);
  }

  loadObject(
    id: number, activationId: number, type: number, layout: number, kind: number, values: GuestNumber, bytes: number,
  ): number {
    return this.core.loadObject(id, activationId, type, layout, kind === ARRAY, [values, bytes]);
  }

  /** The program made the object in a slot by an instruction that a child must repeat. */
  beginProvenance(
    activationId: number, slot: number, layoutId: number, low: bigint, high: bigint, count: number,
  ): number {
    const token = this.#nextToken;
    this.#nextToken = token === 0x7fff_ffff ? 1 : token + 1;
    const record = { activationId, layoutId, low: BigInt.asUintN(64, low), high: BigInt.asUintN(64, high), references: [] };
    this.#pending = { token, object: this.#object(slot), count, record };
    return token;
  }

  addProvenanceReference(token: number, index: number, slot: number): void {
    const { count, record } = this.#pendingProvenance(token);
    if (index !== record.references.length || index >= count) {
      this.#pending = null;
      throw new Error(`fork provenance reference ${index} is out of order`);
    }
    record.references.push(this.transit.get(slot) === null ? null : this.#object(slot));
  }

  endProvenance(token: number): void {
    const { object, count, record } = this.#pendingProvenance(token);
    this.#pending = null;
    if (record.references.length !== count) throw new Error("fork provenance is not complete");
    this.#provenance.set(object, record);
  }

  #provenanceOf(value: unknown): Provenance | undefined {
    return (typeof value === "object" && value !== null) || typeof value === "function"
      ? this.#provenance.get(value)
      : undefined;
  }

  #pendingProvenance(token: number): PendingProvenance {
    if (this.#pending?.token !== token) throw new Error(`fork provenance ${token} is not being recorded`);
    return this.#pending;
  }

  #codec(activationId: number): ForkObjectCodec {
    const { objects } = this.module(activationId);
    if (objects === undefined) throw new Error(`fork module activation ${activationId} cannot save objects`);
    return objects;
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
    for (let step; (step = this.core.makeReference(root)) !== null;) {
      const { make, module, id, ordinal } = step;
      this.transit.ensureRecipeSlot(id);
      switch (make) {
        case ForkCoreMake.Publish:
          this.#publish(id, this.staticRoots.decode({ moduleActivation: module, ordinal }));
          break;
        case ForkCoreMake.Allocate:
          this.#codec(module).allocate(id);
          break;
        case ForkCoreMake.Fill:
          this.#codec(module).fill(id);
          break;
        case ForkCoreMake.Exception: {
          const { exceptions } = this.module(module);
          if (exceptions === undefined) throw new Error(`fork module activation ${module} cannot make exceptions`);
          exceptions.materialize(id);
          break;
        }
      }
    }
  }

  /** The value of an import that a module had, for a child that is about to instantiate the module. */
  materialize(id: number, typeCode: number): unknown {
    if (id === 0) return null;
    this.make(id);
    switch (typeCode) {
      case WPK_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF:
        return this.decodeFuncref(id);
      case WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXTERNREF:
        return this.decodeExternref(id);
      case WPK_FORK_MODULE_STATE_GLOBAL_TYPE_ANYREF:
        return this.transit.get(id + 1);
      default:
        throw new Error(`fork reference ${id} cannot be an import of type ${typeCode}`);
    }
  }

  /** The program has its references back, or the fork was given up: hold none of them. */
  end(failed: boolean): void {
    let failure: unknown;
    for (const { exceptions } of this.modules()) {
      try {
        if (failed) exceptions?.abort();
        else exceptions?.clear();
      } catch (error) {
        failure ??= error;
      }
    }
    this.#release();
    if (failure !== undefined) throw failure;
  }

  #release(): void {
    this.#objects.clear();
    this.#exceptions.clear();
    this.transit.clear();
  }

  clear(): void {
    this.begin();
    this.#provenance = new WeakMap();
  }
}

/** The kind of layout that is an array's (`KIND_ARRAY` in crates/fork-instrument/src/module_gc_codec.rs). */
const ARRAY = 2;
