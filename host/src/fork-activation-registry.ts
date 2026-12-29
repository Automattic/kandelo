import {
  WPK_FORK_EXPORT_MODULE_STATE_FINISH_RESTORE,
  WPK_FORK_MODULE_STATE_IMPORT_RECORD_COMMIT,
  WPK_FORK_MODULE_STATE_IMPORT_RECORD_FIND,
  WPK_FORK_MODULE_STATE_IMPORT_RECORD_RESERVE,
  WPK_FORK_MODULE_STATE_IMPORT_TABLE_DIRTY_COUNT,
  WPK_FORK_MODULE_STATE_IMPORT_TABLE_DIRTY_MARK,
  WPK_FORK_MODULE_STATE_IMPORT_TABLE_DIRTY_PAGE,
  WPK_FORK_MODULE_STATE_IMPORT_TABLE_STATE_OWNED,
  WPK_FORK_MODULE_STATE_TABLE_PAGE_SHIFT,
  WPK_FORK_REFERENCE_IMPORT_DECODE_EXTERNREF,
  WPK_FORK_REFERENCE_IMPORT_DECODE_FUNCREF,
  WPK_FORK_REFERENCE_IMPORT_ENCODE_EXTERNREF,
  WPK_FORK_REFERENCE_IMPORT_ENCODE_FUNCREF,
  WPK_FORK_REFERENCE_IMPORT_GC_BROKER_ENCODE,
  WPK_FORK_REFERENCE_IMPORT_GC_CAPTURE_LAYOUT,
  WPK_FORK_REFERENCE_IMPORT_GC_CLAIM,
  WPK_FORK_REFERENCE_IMPORT_GC_DEFINE,
  WPK_FORK_REFERENCE_IMPORT_GC_I31,
  WPK_FORK_REFERENCE_IMPORT_GC_LOAD,
  WPK_FORK_REFERENCE_IMPORT_GC_LOOKUP,
  WPK_FORK_REFERENCE_IMPORT_GC_PAYLOAD_LEN,
  WPK_FORK_REFERENCE_IMPORT_GC_PROVENANCE_BEGIN,
  WPK_FORK_REFERENCE_IMPORT_GC_PROVENANCE_END,
  WPK_FORK_REFERENCE_IMPORT_GC_PROVENANCE_REF,
  WPK_FORK_REFERENCE_IMPORT_GC_ROUTE,
  WPK_FORK_REFERENCE_IMPORT_VECTOR_APPEND,
  WPK_FORK_REFERENCE_IMPORT_VECTOR_BEGIN,
  WPK_FORK_REFERENCE_IMPORT_VECTOR_FINISH,
  WPK_FORK_REFERENCE_IMPORT_VECTOR_GET,
} from "./generated/abi";
import type { ForkCore, ForkCoreModule, ForkCoreReferences, ForkCoreSteps, ForkTableName } from "./fork-core";
import {
  FORK_ANYREF_TRANSIT_IMPORT,
  ForkAnyrefTransitTable,
} from "./fork-anyref-transit";
import {
  FORK_FUNCTION_CATALOG_EXPORT,
  ForkFunctionCatalog,
  type FunctionLookup,
  moduleFunctions,
} from "./fork-function-catalog";
import { tableCatalog, type CatalogedTable } from "./fork-imported-globals";
import type {
  DylinkForkTablePatch,
  DylinkForkTablePatchRun,
} from "./dylink-fork-archive";
import { type ForkObjectCodec, forkObjectCodecFromInstance, ForkReferences } from "./fork-references";
import {
  clearForkStaticRootTable,
  FORK_STATIC_ROOT_CATALOG_EXPORT,
  FORK_STATIC_ROOT_HARVEST_EXPORT,
  ForkStaticRootCatalog,
} from "./fork-static-root-catalog";

export const FORK_MODULE_BOOTSTRAP_EXPORT = "wpk_fork_module_bootstrap";
export const FORK_MODULE_STATE_SAVE_EXPORT = "wpk_fork_module_state_save";
export const FORK_MODULE_STATE_RESTORE_EXPORT = "wpk_fork_module_state_restore";
export const FORK_MODULE_STATE_FINISH_RESTORE_EXPORT =
  WPK_FORK_EXPORT_MODULE_STATE_FINISH_RESTORE;
export const FORK_MODULE_TABLE_STATE_SAVE_EXPORT =
  "wpk_fork_module_table_state_save";
export const FORK_MODULE_TABLE_STATE_RESTORE_EXPORT =
  "wpk_fork_module_table_state_restore";
export const FORK_MODULE_TABLE_GENERATION_ADDR_IMPORT =
  "__wpk_fork_module_state_table_generation_addr";
export const FORK_MODULE_TABLE_MUTATION_BEGIN_IMPORT =
  "__wpk_fork_module_state_table_mutation_begin";
export const FORK_MODULE_TABLE_MUTATION_COMMIT_IMPORT =
  "__wpk_fork_module_state_table_mutation_commit";
export const FORK_MODULE_TABLE_MUTATION_ABORT_IMPORT =
  "__wpk_fork_module_state_table_mutation_abort";
export const FORK_MODULE_TABLE_RECONCILE_IMPORT =
  "__wpk_fork_module_state_table_reconcile";

export interface ForkActivationTableReplication {
  /** Immutable pointer-width address of the shared generation fence. */
  readonly generationAddress: WebAssembly.Global;
  /**
   * Acquire the process writer, apply the latest snapshot, and return its
   * exact generation. Ownership remains live until commit() or abort().
   */
  beginMutation(): bigint;
  /** Apply the latest process snapshot and return its exact generation. */
  reconcile(): bigint;
  /** Publish a successful guest mutation and release writer ownership. */
  commit(
    activationId: number,
    ownerId: number,
    firstIndex: number | bigint,
    length: number | bigint,
  ): void;
  /** Release mutation writer ownership after a non-mutating failure/no-op. */
  abort(): void;
}

export interface ForkActivationExceptionProvider {
  /** Throw the exact exception currently rooted in an activation-local slot. */
  throwSlot(slot: number): void;
  /** Throw an exception reconstructed from the process recipe graph. */
  throwRecipe(recipeId: number): never;
  /** Route a host/JSTag ingress token into the process recipe graph. */
  encodeIngress(token: number): number;
  /** Decode/cache a recipe without returning an `exnref` through JavaScript. */
  materialize(recipeId: number): void;
  /** Release transient roots after the outermost replay frame is restored. */
  clear(): void;
  /** Release the same roots when capture or replay aborts. */
  abort(): void;
}

export interface ForkActivationRegistration {
  readonly activationId: number;
  readonly instance: WebAssembly.Instance;
  /** SHA-256 of the exact instrumented module bytes. */
  readonly templateId: Uint8Array;
  /** The functions that can become references, by number. */
  readonly functions: FunctionLookup;
  /**
   * Immutable GC/reference roots recreated by this exact instantiation.
   *
   * Recipes name these by activation and ordinal so `ref.eq` aliases resolve
   * to the child's own canonical root instead of a structural clone.
   */
  readonly staticRootCatalog: WebAssembly.Table;
  /** Populate the one-shot static-root observation table before registration. */
  readonly staticRootHarvest: () => void;
  /** Parent-only initialization: active segments followed by the original start. */
  readonly bootstrap: () => void;
  readonly exceptionProvider?: ForkActivationExceptionProvider;
  readonly objects?: ForkObjectCodec;
}

function assertActivationId(value: number): void {
  if (!Number.isInteger(value) || value < 0 || value > 0xffff_ffff) {
    throw new RangeError(`invalid fork module activation id ${value}`);
  }
}

function checkedTableMutationIndex(
  value: number | bigint,
  context: string,
): bigint {
  if (
    typeof value === "number"
    && (!Number.isSafeInteger(value) || value < 0)
  ) {
    throw new RangeError(`${context} must be an exact non-negative integer`);
  }
  const result = typeof value === "bigint" ? value : BigInt(value);
  if (result < 0n || result >= (1n << 64n)) {
    throw new RangeError(`${context} exceeds the WebAssembly table64 index space`);
  }
  return result;
}

function copyTemplateId(value: Uint8Array): Uint8Array {
  if (!(value instanceof Uint8Array) || value.byteLength !== 32) {
    throw new TypeError("fork module template id must contain exactly 32 bytes");
  }
  return value.slice();
}

function requireExportFunction(
  instance: WebAssembly.Instance,
  name: string,
): CallableFunction {
  const value = instance.exports[name];
  if (typeof value !== "function") {
    throw new Error(`fork module activation is missing function export ${name}`);
  }
  return value as CallableFunction;
}

function requireExportTable(
  instance: WebAssembly.Instance,
  name: string,
): WebAssembly.Table {
  const value = instance.exports[name];
  if (!(value instanceof WebAssembly.Table)) {
    throw new Error(`fork module activation is missing table export ${name}`);
  }
  return value;
}

/**
 * Resolve the uniform ABI 43 activation exports after instantiation.
 *
 * Keeping this reflection in one place makes main modules, pthread instances,
 * and dlopen activations obey the same state-ownership contract.
 */
export function forkActivationRegistrationFromInstance(options: {
  activationId: number;
  module: WebAssembly.Module;
  instance: WebAssembly.Instance;
  templateId: Uint8Array;
  exceptionProvider?: ForkActivationExceptionProvider;
}): ForkActivationRegistration {
  const { activationId, instance, exceptionProvider } = options;
  assertActivationId(activationId);
  const bootstrap = requireExportFunction(instance, FORK_MODULE_BOOTSTRAP_EXPORT);
  // The core asks for these by name, first when the program forks.
  for (const name of [
    FORK_MODULE_STATE_SAVE_EXPORT, FORK_MODULE_STATE_RESTORE_EXPORT, FORK_MODULE_STATE_FINISH_RESTORE_EXPORT,
    FORK_MODULE_TABLE_STATE_SAVE_EXPORT, FORK_MODULE_TABLE_STATE_RESTORE_EXPORT,
  ]) requireExportFunction(instance, name);
  const harvestStaticRoots = requireExportFunction(
    instance,
    FORK_STATIC_ROOT_HARVEST_EXPORT,
  );
  return {
    activationId,
    instance,
    templateId: copyTemplateId(options.templateId),
    functions: moduleFunctions(instance, FORK_FUNCTION_CATALOG_EXPORT, "fork module activation"),
    staticRootCatalog: requireExportTable(
      instance,
      FORK_STATIC_ROOT_CATALOG_EXPORT,
    ),
    staticRootHarvest: () => { harvestStaticRoots(); },
    bootstrap: () => { bootstrap(); },
    exceptionProvider,
    objects: forkObjectCodecFromInstance(options.module, instance),
  };
}

/**
 * Scalar/JS-callable imports shared by every activation.
 *
 * Typed GC and exception codecs are activation-local Wasm functions and are
 * bound separately by their providers. Keeping this helper to callbacks that
 * JavaScript can represent prevents an accidental exnref/anyref round-trip
 * through the embedding API.
 */
export function buildForkActivationStateImports(
  activationId: number,
  registry: ForkActivationRegistry,
  tableReplication?: ForkActivationTableReplication,
): Record<string, WebAssembly.ImportValue> {
  assertActivationId(activationId);
  const { references } = registry;
  const core = () => registry.forkCore(activationId);
  const requireOwn = (owner: number): void => {
    if (owner >>> 0 !== activationId) throw new Error(`activation ${activationId} cannot save an object of activation ${owner}`);
  };
  return {
    [FORK_ANYREF_TRANSIT_IMPORT]: registry.gcTransitTable(),
    [WPK_FORK_MODULE_STATE_IMPORT_RECORD_RESERVE]: (
      kind: number,
      recordActivationId: number,
      ownerId: number,
      payloadSize: number | bigint,
    ) => {
      if (recordActivationId !== activationId) {
        throw new Error(
          `activation ${activationId} cannot reserve module state for `
          + `activation ${recordActivationId}`,
        );
      }
      return core().reserveRecord(
        kind,
        recordActivationId,
        ownerId,
        payloadSize,
      );
    },
    [WPK_FORK_MODULE_STATE_IMPORT_RECORD_COMMIT]: (
      payload: number | bigint,
    ): void => core().commitRecord(payload),
    [WPK_FORK_MODULE_STATE_IMPORT_RECORD_FIND]: (
      kind: number,
      recordActivationId: number,
      ownerId: number,
      ordinal: number,
    ) => {
      if (recordActivationId !== activationId) {
        throw new Error(
          `activation ${activationId} cannot restore module state for `
          + `activation ${recordActivationId}`,
        );
      }
      return core().findRecord(
        kind,
        recordActivationId,
        ownerId,
        ordinal,
      );
    },
    [WPK_FORK_MODULE_STATE_IMPORT_TABLE_DIRTY_MARK]: (
      ownerId: number,
      firstPage: number | bigint,
      pageCount: number | bigint,
    ): void => core().markTable(activationId, ownerId, firstPage, pageCount),
    [WPK_FORK_MODULE_STATE_IMPORT_TABLE_DIRTY_COUNT]: (
      ownerId: number,
    ): number => core().changedPages(activationId, ownerId),
    [WPK_FORK_MODULE_STATE_IMPORT_TABLE_DIRTY_PAGE]: (
      ownerId: number,
      ordinal: number,
    ): bigint => core().changedPage(activationId, ownerId, ordinal),
    [WPK_FORK_MODULE_STATE_IMPORT_TABLE_STATE_OWNED]: (
      ownerId: number,
    ): number => Number(core().savesTable(activationId, ownerId)),
    [FORK_MODULE_TABLE_GENERATION_ADDR_IMPORT]:
      tableReplication?.generationAddress
      ?? new WebAssembly.Global({ value: "i64", mutable: false }, 0n),
    [FORK_MODULE_TABLE_RECONCILE_IMPORT]: (): bigint =>
      tableReplication?.reconcile() ?? 0n,
    [FORK_MODULE_TABLE_MUTATION_BEGIN_IMPORT]: (): bigint =>
      tableReplication?.beginMutation() ?? 0n,
    [FORK_MODULE_TABLE_MUTATION_COMMIT_IMPORT]: (
      ownerId: number,
      firstIndex: number | bigint,
      length: number | bigint,
    ): void => {
      tableReplication?.commit(
        activationId,
        ownerId,
        firstIndex,
        length,
      );
    },
    [FORK_MODULE_TABLE_MUTATION_ABORT_IMPORT]: (): void => {
      tableReplication?.abort();
    },
    // Numbers of references and lists are unsigned; Wasm passes them signed.
    [WPK_FORK_REFERENCE_IMPORT_ENCODE_FUNCREF]: (value: unknown): number => references.encodeFuncref(value),
    [WPK_FORK_REFERENCE_IMPORT_DECODE_FUNCREF]: (id: number) => references.decodeFuncref(id >>> 0),
    [WPK_FORK_REFERENCE_IMPORT_ENCODE_EXTERNREF]: (value: unknown): number => references.encodeExternref(value),
    [WPK_FORK_REFERENCE_IMPORT_DECODE_EXTERNREF]: (id: number): unknown => references.decodeExternref(id >>> 0),
    [WPK_FORK_REFERENCE_IMPORT_VECTOR_BEGIN]: (length: number): number => references.beginList(length),
    [WPK_FORK_REFERENCE_IMPORT_VECTOR_APPEND]: (list: number, id: number): void => references.appendToList(list, id),
    [WPK_FORK_REFERENCE_IMPORT_VECTOR_FINISH]: (list: number): number => references.finishList(list),
    [WPK_FORK_REFERENCE_IMPORT_VECTOR_GET]: (list: number, index: number): number => references.inList(list, index),
    [WPK_FORK_REFERENCE_IMPORT_GC_LOOKUP]: (slot: number): number => references.lookUpSlot(activationId, slot),
    [WPK_FORK_REFERENCE_IMPORT_GC_CLAIM]: (slot: number): number => references.claimSlot(slot),
    [WPK_FORK_REFERENCE_IMPORT_GC_I31]: (value: number): number => references.encodeNumber(value),
    [WPK_FORK_REFERENCE_IMPORT_GC_DEFINE]: (
      id: number,
      owner: number,
      type: number,
      layout: number,
      kind: number,
      values: number | bigint,
      bytes: number,
      list: number,
    ): void => {
      requireOwn(owner);
      references.defineObject(activationId, id >>> 0, type, layout, kind, values, bytes, list);
    },
    [WPK_FORK_REFERENCE_IMPORT_GC_ROUTE]: (id: number, owner: number): number => references.layoutOf(id >>> 0, owner),
    [WPK_FORK_REFERENCE_IMPORT_GC_PAYLOAD_LEN]: (id: number, owner: number, layout: number): number =>
      references.valueBytes(id, owner, layout),
    [WPK_FORK_REFERENCE_IMPORT_GC_LOAD]: (
      id: number,
      owner: number,
      type: number,
      layout: number,
      kind: number,
      values: number | bigint,
      bytes: number,
    ): number => references.loadObject(id, owner, type, layout, kind, values, bytes),
    [WPK_FORK_REFERENCE_IMPORT_GC_BROKER_ENCODE]: (slot: number): number =>
      references.encodeForeignSlot(activationId, slot),
    [WPK_FORK_REFERENCE_IMPORT_GC_CAPTURE_LAYOUT]: (slot: number, owner: number, baseLayout: number): number => {
      requireOwn(owner);
      return references.layoutOfSlot(activationId, slot, baseLayout);
    },
    [WPK_FORK_REFERENCE_IMPORT_GC_PROVENANCE_BEGIN]: (
      slot: number,
      owner: number,
      _baseLayout: number,
      layout: number,
      low: bigint,
      high: bigint,
      count: number,
    ): number => {
      requireOwn(owner);
      return references.beginProvenance(activationId, slot, layout, low, high, count);
    },
    [WPK_FORK_REFERENCE_IMPORT_GC_PROVENANCE_REF]: (token: number, index: number, slot: number): void =>
      references.addProvenanceReference(token, index, slot),
    [WPK_FORK_REFERENCE_IMPORT_GC_PROVENANCE_END]: (token: number): void => references.endProvenance(token),
  };
}

/**
 * Process-worker owner for every Wasm module activation participating in fork.
 *
 * The registry owns no copied Wasm references. It rebuilds a transient
 * function-identity catalog for each fork transaction, while durable state is
 * represented only by bytes in the program's memory (crates/process-runtime). Main,
 * side-module, and pthread paths all register here before state restore.
 */
export class ForkActivationRegistry {
  private readonly registrations = new Map<number, ForkActivationRegistration>();
  private readonly bootstrapped = new Set<number>();
  private tableCoordinates = new WeakMap<
    WebAssembly.Table,
    ForkTableName[]
  >();
  private readonly activationTables =
    new Map<number, readonly CatalogedTable[]>();
  // The instrumenter supplies immutable function ordinals for each activation.
  // Registration and removal require an idle registry, so capture, replay and
  // table patches all resolve against the same activation-owned snapshot.
  private readonly functions = new ForkFunctionCatalog();
  private readonly staticRoots = new ForkStaticRootCatalog();
  private readonly gcTransit = new ForkAnyrefTransitTable();
  readonly references: ForkReferences;
  /** The program saves its references or makes them again. */
  private busy = false;

  constructor(
    private readonly label: string,
    private readonly core: ForkCore,
  ) {
    this.references = new ForkReferences(
      core, this.functions, this.staticRoots, this.gcTransit,
      (activationId) => this.referenceModule(this.getActivation(activationId)),
      () => this.activations().map((activation) => this.referenceModule(activation)),
    );
    core.sharedTables = () => {
      const tables = new Set([...this.activationTables.values()].flatMap((catalog) => catalog.map(({ table }) => table)));
      return [...tables].map((table) => this.tableCoordinates.get(table)!).filter((names) => names.length > 1);
    };
  }

  registerActivation(registration: ForkActivationRegistration, module: ForkCoreModule): void {
    this.requireIdle("register a module activation");
    assertActivationId(registration.activationId);
    if (this.registrations.has(registration.activationId)) {
      throw new Error(
        `${this.label}: module activation ${registration.activationId} is already registered`,
      );
    }
    const ownedRegistration = {
      ...registration,
      templateId: copyTemplateId(registration.templateId),
    };
    const catalog = tableCatalog(ownedRegistration.instance, this.label);
    try {
      ownedRegistration.staticRootHarvest();
      this.staticRoots.register(
        ownedRegistration.activationId,
        ownedRegistration.staticRootCatalog,
      );
    } catch (error) {
      // A trapping harvest can have populated a strict prefix. Never let a
      // failed dlopen/activation registration retain those temporary roots.
      clearForkStaticRootTable(ownedRegistration.staticRootCatalog);
      throw error;
    }
    try {
      this.functions.register(
        ownedRegistration.activationId,
        ownedRegistration.functions,
      );
    } catch (error) {
      this.staticRoots.unregister(ownedRegistration.activationId);
      throw error;
    }
    this.registrations.set(registration.activationId, ownedRegistration);
    this.activationTables.set(registration.activationId, catalog);
    this.core.addModule(registration.activationId, module);
    for (const { ownerId, table } of catalog) {
      const coordinates = this.tableCoordinates.get(table) ?? [];
      const added = { activationId: registration.activationId, ownerId };
      coordinates.push(added);
      coordinates.sort(
        (left, right) =>
          left.activationId - right.activationId
          || left.ownerId - right.ownerId,
      );
      this.tableCoordinates.set(table, coordinates);
      // The others are shared already, so a program with many libraries does
      // not tell the kernel of all of them again for each one it loads.
      this.core.shareTable(coordinates[0] === added ? coordinates : [coordinates[0]!, added]);
    }
  }

  getActivation(activationId: number): ForkActivationRegistration {
    assertActivationId(activationId);
    const registration = this.registrations.get(activationId);
    if (!registration) {
      throw new Error(`${this.label}: module activation ${activationId} is not registered`);
    }
    return registration;
  }

  activations(): readonly ForkActivationRegistration[] {
    return [...this.registrations.values()].sort(
      (left, right) => left.activationId - right.activationId,
    );
  }

  unregisterActivation(activationId: number): void {
    this.requireIdle("unregister a module activation");
    const registration = this.getActivation(activationId);
    // A provider may retain scratch roots even when no fork is active (for
    // example, a caught exception awaiting an ingress callback). Abort is the
    // stronger teardown operation and is therefore correct for dlclose/exec.
    registration.exceptionProvider?.abort();
    const catalog = this.activationTables.get(activationId) ?? [];
    this.activationTables.delete(activationId);
    this.core.removeModule(activationId);
    for (const { table } of catalog) {
      const before = this.tableCoordinates.get(table) ?? [];
      const remaining = before.filter((coordinate) => coordinate.activationId !== activationId);
      if (remaining.length === 0) this.tableCoordinates.delete(table);
      else {
        this.tableCoordinates.set(table, remaining);
        if (remaining[0] !== before[0]) this.core.shareTable(remaining);
      }
    }
    this.registrations.delete(activationId);
    this.functions.unregister(activationId);
    this.bootstrapped.delete(activationId);
    this.staticRoots.unregister(activationId);
  }

  bootstrapActivation(activationId: number): void {
    this.requireIdle("bootstrap a module activation");
    if (this.bootstrapped.has(activationId)) {
      throw new Error(`${this.label}: module activation ${activationId} was bootstrapped twice`);
    }
    const registration = this.getActivation(activationId);
    registration.bootstrap();
    this.bootstrapped.add(activationId);
  }

  /** The thread's fork state in the kernel, for a module that is registered. */
  forkCore(activationId: number): ForkCore {
    this.getActivation(activationId);
    return this.core;
  }

  /**
   * Record a successful host-side mutation of an activation-owned Table.
   *
   * Dynamic-linker helpers can call `Table.grow`/`Table.set` without executing
   * an instrumented Wasm opcode. Resolve the actual Table identity back to all
   * live catalog coordinates and mark the same sparse pages the guest hook
   * would have marked. Marking aliases is idempotent after journal union and
   * also preserves mutations made before a newly loaded alias is bound.
   */
  markTableMutation(
    table: WebAssembly.Table,
    firstIndexValue: number | bigint,
    lengthValue: number | bigint,
  ): void {
    this.requireIdle("record a host table mutation");
    if (!(table instanceof WebAssembly.Table)) {
      throw new TypeError(`${this.label}: host table mutation target is not a Table`);
    }
    const coordinates = this.tableCoordinates.get(table);
    if (!coordinates || coordinates.length === 0) {
      throw new Error(
        `${this.label}: host mutated a Table outside the registered fork catalogs`,
      );
    }
    const firstIndex = checkedTableMutationIndex(
      firstIndexValue,
      "fork table mutation first index",
    );
    const length = checkedTableMutationIndex(
      lengthValue,
      "fork table mutation length",
    );
    if (length === 0n) return;
    const end = firstIndex + length;
    if (end > (1n << 64n)) {
      throw new RangeError("fork table mutation range exceeds table64");
    }
    const shift = BigInt(WPK_FORK_MODULE_STATE_TABLE_PAGE_SHIFT);
    const firstPage = firstIndex >> shift;
    const finalPage = (end - 1n) >> shift;
    const pageCount = finalPage - firstPage + 1n;
    const canonical = coordinates[0]!;
    this.core.markTable(canonical.activationId, canonical.ownerId, firstPage, pageCount);
  }

  /**
   * Encode one successful null/funcref mutation using stable activation
   * coordinates.
   *
   * `null` means that this exact range needs the full typed KFMS checkpoint:
   * externref, exnref, GC values, and engine-hidden table kinds deliberately
   * stay on the Wasm-owned codec path instead of crossing JavaScript.
   */
  captureFuncrefTablePatch(
    activationId: number,
    ownerId: number,
    firstIndexValue: number | bigint,
    lengthValue: number | bigint,
  ): DylinkForkTablePatch | null {
    this.requireIdle("capture a table mutation patch");
    const table = this.requireActivationTable(activationId, ownerId);
    const firstIndex = checkedTableMutationIndex(
      firstIndexValue,
      "fork table patch first index",
    );
    const length = checkedTableMutationIndex(
      lengthValue,
      "fork table patch length",
    );
    if (length === 0n) {
      throw new Error(`${this.label}: cannot publish an empty table mutation`);
    }
    const end = firstIndex + length;
    if (
      end > BigInt(table.length)
      || firstIndex > BigInt(Number.MAX_SAFE_INTEGER)
      || end > BigInt(Number.MAX_SAFE_INTEGER)
    ) {
      throw new RangeError(
        `${this.label}: table patch range does not match its final Table`,
      );
    }

    const start = Number(firstIndex);
    const count = Number(length);
    const runs: DylinkForkTablePatchRun[] = [];
    for (let offset = 0; offset < count; offset++) {
      let value: unknown;
      try {
        value = table.get(start + offset);
      } catch {
        return null;
      }
      let recipe: DylinkForkTablePatchRun["function"];
      if (value === null) {
        recipe = null;
      } else if (typeof value === "function") {
        try {
          const encoded = this.functions.encode(value);
          if (!encoded) return null;
          recipe = {
            activationId: encoded.moduleActivation,
            ordinal: encoded.ordinal,
          };
        } catch {
          return null;
        }
      } else {
        return null;
      }
      const previous = runs.at(-1);
      if (
        previous
        && (
          previous.function === null
            ? recipe === null
            : recipe !== null
              && previous.function.activationId === recipe.activationId
              && previous.function.ordinal === recipe.ordinal
        )
      ) {
        runs[runs.length - 1] = {
          length: previous.length + 1,
          function: previous.function,
        };
      } else {
        runs.push({ length: 1, function: recipe });
      }
    }
    return {
      activationId,
      ownerId,
      start,
      tableLength: table.length,
      runs,
    };
  }

  /**
   * Apply one stable null/funcref patch with this Worker's own function
   * objects. The process writer lock is held by the caller.
   */
  applyFuncrefTablePatch(patch: DylinkForkTablePatch): void {
    this.requireIdle("apply a table mutation patch");
    const table = this.requireActivationTable(
      patch.activationId,
      patch.ownerId,
    );
    if (
      patch.generation === undefined
      || !Number.isSafeInteger(patch.start)
      || patch.start < 0
      || !Number.isSafeInteger(patch.tableLength)
      || patch.tableLength < 0
    ) {
      throw new Error(`${this.label}: table patch is not a published recipe`);
    }
    const decodedRuns: Array<{
      readonly length: number;
      readonly value: CallableFunction | null;
    }> = [];
    let changedLength = 0;
    for (const run of patch.runs) {
      if (!Number.isSafeInteger(run.length) || run.length <= 0) {
        throw new Error(`${this.label}: table patch has an invalid run`);
      }
      const value = run.function === null
        ? null
        : this.functions.decode({
            moduleActivation: run.function.activationId,
            ordinal: run.function.ordinal,
          });
      changedLength += run.length;
      if (!Number.isSafeInteger(changedLength)) {
        throw new Error(`${this.label}: table patch changed range is inexact`);
      }
      decodedRuns.push({ length: run.length, value });
    }
    if (patch.start + changedLength > patch.tableLength) {
      throw new Error(`${this.label}: table patch exceeds its final length`);
    }
    if (table.length > patch.tableLength) {
      throw new Error(`${this.label}: local Table is longer than its patch`);
    }
    if (table.length < patch.tableLength) {
      const growthOffset = table.length - patch.start;
      if (growthOffset < 0 || growthOffset >= changedLength) {
        throw new Error(
          `${this.label}: table patch cannot reconstruct its growth gap`,
        );
      }
      let remaining = growthOffset;
      const initializer = decodedRuns.find((run) => {
        if (remaining < run.length) return true;
        remaining -= run.length;
        return false;
      })?.value;
      if (initializer === undefined) {
        throw new Error(`${this.label}: table patch has no growth initializer`);
      }
      // WHY: nullable tables accept null, but a non-nullable typed function
      // table requires a real instance-local initializer. The patch covers
      // every new entry from the old length, so any value at that coordinate
      // is a safe temporary initializer before the exact runs are applied.
      table.grow(
        patch.tableLength - table.length,
        initializer,
      );
    }
    let index = patch.start;
    for (const run of decodedRuns) {
      for (let offset = 0; offset < run.length; offset++) {
        table.set(index++, run.value);
      }
    }
    this.markTableMutation(table, patch.start, changedLength);
  }

  private referenceModule({ activationId, objects, exceptionProvider: exceptions }: ForkActivationRegistration) {
    return { activationId, objects, exceptions };
  }

  /** `kandelo.fork-tables.v1` accessors for the same transit slots. */
  gcTransitAccessors(): Readonly<Record<string, WebAssembly.ImportValue>> {
    return this.gcTransit.accessors;
  }

  gcTransitTable(): WebAssembly.Table {
    return this.gcTransit.table;
  }

  /**
   * What the core's operations need of this Worker's instances. A saved
   * reference keeps its number across tables, frames and modules, because one
   * list has all of them until the operation is over.
   */
  steps(options: { readonly addRecords?: () => void; /** Nothing here reads what was saved. */ readonly forOthers?: boolean }): ForkCoreSteps {
    return {
      call: (activationId, name, argument) => {
        const { exports } = this.getActivation(activationId).instance;
        const call = exports[name];
        if (typeof call !== "function") {
          throw new Error(`${this.label}: module activation ${activationId} has no export ${name}`);
        }
        // Those that begin something take an address, in the program's width.
        call(name.endsWith("_begin") && this.core.ptrWidth === 8 ? BigInt(argument) : argument);
        return Number((exports.wpk_fork_state as () => number)());
      },
      identity: (activationId) => this.getActivation(activationId).templateId,
      references: (step) => this.moveReferences(step, options.forOthers === true),
      addRecords: options.addRecords,
    };
  }

  /** Save the changed tables of every module for the program's other threads. */
  captureTableState(): number {
    this.requireIdle("capture peer table state");
    return this.core.saveTables(this.steps({ forOthers: true }));
  }

  restoreTableState(records: number): void {
    this.requireIdle("restore peer table state");
    this.references.begin();
    this.core.restoreTables(records, this.steps({}));
  }

  private moveReferences(step: (typeof ForkCoreReferences)[number], forOthers: boolean): void {
    this.busy = step === "begin" || step === "make";
    switch (step) {
      case "begin":
        this.references.begin();
        return;
      case "make":
        // WHY before the modules restore: their helpers decode references
        // through the transit table, and the constructors of arrays still
        // need the passive segments that a restore drops at its end.
        this.references.make();
        return;
      case "finish":
      case "abort":
        this.references.end(step === "abort" || forOthers);
        return;
    }
  }

  clear(): void {
    this.busy = false;
    this.references.end(true);
    this.registrations.clear();
    this.bootstrapped.clear();
    this.activationTables.clear();
    this.functions.clear();
    this.tableCoordinates = new WeakMap();
    this.staticRoots.clear();
    this.references.clear();
  }

  private requireActivationTable(
    activationId: number,
    ownerId: number,
  ): WebAssembly.Table {
    assertActivationId(activationId);
    if (
      !Number.isInteger(ownerId)
      || ownerId <= 0
      || ownerId > 0xffff_ffff
    ) {
      throw new RangeError(`invalid fork table owner id ${ownerId}`);
    }
    const entry = this.activationTables
      .get(activationId)
      ?.find((candidate) => candidate.ownerId === ownerId);
    if (!entry) {
      throw new Error(
        `${this.label}: table coordinate ${activationId}:${ownerId} is not registered`,
      );
    }
    return entry.table;
  }

  private requireIdle(operation: string): void {
    if (this.busy) throw new Error(`${this.label}: cannot ${operation} during a fork`);
  }
}
