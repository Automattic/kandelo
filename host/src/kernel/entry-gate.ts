/**
 * Lets one caller at a time into the kernel.
 *
 * WHY: a kernel export may call an import of the host while Rust has its state
 * half changed. Whatever the host does then must not call another export. It
 * waits here for its turn, which is a task of its own.
 *
 * An entry (`runOrDeferVoidIngress`) may call several exports, through the
 * scope that it gets and only as long as it runs. What it wants done outside of
 * the kernel it leaves behind as an effect.
 *
 * If an export traps, or an entry or a protocol effect fails, nobody knows what
 * state Rust is in. The gate then never lets anybody in again.
 */

declare const kernelVoidIngressScopeBrand: unique symbol;

/** The right to call exports, for one entry and as long as it runs. */
export interface KernelVoidIngressScope {
  readonly [kernelVoidIngressScopeBrand]: true;
}

export interface KernelEntryEffectRegistrar {
  /** Do this right after the entry. A failure is one of the kernel. */
  readonly deferProtocolEffect: (operation: () => undefined) => undefined;
  /**
   * The last effect: start something that goes on by itself. It runs in a task
   * of its own, before any other entry. What it starts must enter the kernel
   * anew, and check then whether what it was for is still there.
   */
  readonly deferProtocolTransactionStart: (operation: () => undefined) => undefined;
  /** Tell somebody. A failure is theirs. */
  readonly deferObserverEffect: (operation: () => undefined) => undefined;
}

type KernelEntryOperation = (scope: KernelVoidIngressScope, effects: KernelEntryEffectRegistrar) => undefined;

interface Effect {
  readonly kind: "protocol" | "protocol-transaction-start" | "observer";
  readonly operation: () => undefined;
}

interface QueuedEntry {
  readonly label: string;
  readonly operation: KernelEntryOperation;
  readonly dedupeKey?: object;
}

/** What a `KernelVoidIngressScope` is. */
class EntryScope {
  readonly effects: Effect[] = [];
  constructor(readonly gate: KernelEntryGate, readonly label: string) {}
}

function entryScope(scope: KernelVoidIngressScope): EntryScope {
  if (!((scope as unknown) instanceof EntryScope)) throw new Error("unknown kernel void-ingress scope");
  return scope as unknown as EntryScope;
}

const exportFailures = new WeakSet<object>();

/**
 * Whether an export failed, and not something that the host did around it.
 *
 * WHY: the gate reports it only when nobody is in the kernel any more. Whoever
 * catches it before must throw it on, and not turn it into an errno.
 */
export function isKernelExportFailure(value: unknown): value is Error {
  return typeof value === "object" && value !== null && exportFailures.has(value);
}

export class KernelReentrantEntryError extends Error {
  constructor(readonly exportName: string, readonly activeExportName?: string) {
    super(`kernel export ${exportName} cannot run while ${activeExportName ?? "another kernel export"} is active`);
    this.name = "KernelReentrantEntryError";
  }
}

/**
 * The lock that programs' Workers take for calls in their own kernel instance.
 * `enter` waits, and traps if a Worker died while it had the lock.
 */
export interface KernelEntryLock {
  enter(): void;
  exit(): void;
  /** Who died, once `enter` trapped. */
  describeEntryFailure?(): string;
}

/** Report what must not disturb the kernel, not even by its report. */
function report(...what: unknown[]): void {
  try { console.error(...what); } catch { /* There is nobody to tell. */ }
}

export class KernelEntryGate {
  /** The export that runs. */
  #export: string | null = null;
  /** The entry that runs. */
  #entry: EntryScope | null = null;
  /** The effects of an entry run. */
  #inEffects = false;
  /** The start of a transaction runs, or is about to. */
  #inTransactionStart = false;
  #transactionStarts = 0;
  readonly #queue: QueuedEntry[] = [];
  readonly #queuedKeys = new Set<object>();
  /** The queue runs, or is about to. */
  #draining = false;
  #drainScheduled = false;
  #fatal: Error | null = null;
  /** Whether nobody was told of `#fatal` yet. */
  #unreported = false;
  #onFatal: ((error: Error) => void) | undefined;
  #lock: KernelEntryLock | null = null;
  #statLeaseFence?: () => void;

  constructor(onFatal?: (error: Error) => void) {
    this.#onFatal = onFatal;
  }

  /** `handler` hears once of the failure that closes the gate. */
  setFatalHandler(handler: (error: Error) => void): void {
    if (this.#onFatal !== undefined) throw new Error("kernel entry gate already has a failure handler");
    this.#onFatal = handler;
  }

  setKernelLock(lock: KernelEntryLock): void {
    if (this.#lock !== null) throw new Error("kernel lock already installed");
    this.#lock = lock;
  }

  /** `fence` runs before anything that can change files. */
  setStatLeaseFence(fence: () => void): void {
    this.#statLeaseFence = fence;
  }

  /** Whether an entry would have to wait now. */
  get shouldDeferVoidIngress(): boolean {
    if (this.#fatal !== null || this.#export !== null || this.#entry !== null || this.#inEffects) return true;
    // What starts a transaction comes before all that waits.
    return !this.#inTransactionStart
      && (this.#transactionStarts > 0 || this.#draining || this.#drainScheduled || this.#queue.length > 0);
  }

  /** What is going on, for a person. */
  get #activity(): string {
    return this.#export ?? this.#entry?.label
      ?? (this.#inEffects || this.#inTransactionStart ? "detached host phase" : "queued kernel ingress");
  }

  /** Call an export: for the entry that has `scope`, or by itself. */
  invokeKernelExport<Result>(
    name: string, target: (...args: any[]) => Result, args: readonly unknown[] = [], scope?: KernelVoidIngressScope,
  ): Result {
    if (this.#fatal !== null && scope === undefined) throw this.#fatal;
    if (scope !== undefined && this.#entry !== entryScope(scope)) {
      throw new Error(`void kernel ingress ${entryScope(scope).label} scope is no longer active`);
    }
    if (this.#fatal !== null) throw this.#fatal;
    if (this.#export !== null || (scope === undefined && (this.shouldDeferVoidIngress || this.#inTransactionStart))) {
      throw new KernelReentrantEntryError(name, this.#activity);
    }
    this.#statLeaseFence?.();
    this.#takeLock();
    this.#export = name;
    try {
      return target(...args);
    } catch (cause) {
      const error = new Error(`kernel export ${name} failed`, { cause });
      exportFailures.add(error);
      this.#close(error);
      throw error;
    } finally {
      this.#lock?.exit();
      this.#export = null;
      this.#goOn();
    }
  }

  /** Enter now, or throw. The caller needs what the entry finds. */
  runImmediateVoidIngress(label: string, operation: KernelEntryOperation): void {
    if (this.#fatal !== null) throw this.#fatal;
    if (this.shouldDeferVoidIngress || this.#inTransactionStart) {
      throw new KernelReentrantEntryError(label, this.#activity);
    }
    this.#runEffects(this.#enter(label, operation));
  }

  /**
   * Enter now, or as soon as it is this one's turn. With `dedupeKey`, one that
   * already waits with the same key stands for both. With "reject", nothing
   * waits. Returns whether the operation has not run.
   */
  runOrDeferVoidIngress(
    label: string, operation: KernelEntryOperation, dedupeKey?: object, whenBusy: "defer" | "reject" = "defer",
  ): boolean {
    if (this.#fatal !== null) return true;
    if (!this.shouldDeferVoidIngress) {
      this.#runEffects(this.#enter(label, operation));
      return false;
    }
    if (whenBusy === "reject" || (dedupeKey !== undefined && this.#queuedKeys.has(dedupeKey))) return true;
    if (dedupeKey !== undefined) this.#queuedKeys.add(dedupeKey);
    this.#queue.push({ label, operation, dedupeKey });
    return true;
  }

  /** Let nobody in any more. Returns false if that was so before. */
  fail(error: Error): boolean {
    if (this.#fatal !== null) return false;
    this.#fatal = error;
    this.#queue.length = 0;
    this.#queuedKeys.clear();
    return true;
  }

  /** The same, and report it once nobody is in the kernel. */
  #close(error: Error): void {
    if (this.fail(error)) this.#unreported = true;
  }

  #enter(label: string, operation: KernelEntryOperation): EntryScope {
    const entry = new EntryScope(this, label);
    this.#takeLock();
    this.#entry = entry;
    try {
      this.#statLeaseFence?.();
      const defer = (kind: Effect["kind"]) => (effect: () => undefined): undefined => {
        if (this.#entry !== entry) throw new Error(`void kernel ingress ${label} effect registration is no longer active`);
        entry.effects.push({ kind, operation: effect });
      };
      const result: unknown = operation(entry as unknown as KernelVoidIngressScope, {
        deferProtocolEffect: defer("protocol"),
        deferProtocolTransactionStart: defer("protocol-transaction-start"),
        deferObserverEffect: defer("observer"),
      });
      if (result !== undefined) throw new Error(`void kernel ingress ${label} must return undefined synchronously`);
      if (this.#fatal !== null) throw this.#fatal;
      return entry;
    } catch (cause) {
      if (this.#fatal !== null) throw this.#fatal;
      const error = new Error(`void kernel ingress ${label} failed`, { cause });
      this.#close(error);
      throw error;
    } finally {
      this.#lock?.exit();
      this.#entry = null;
      this.#goOn();
    }
  }

  /** Do what an entry left behind, in the order in which it said so. */
  #runEffects({ label, effects }: EntryScope): void {
    // An effect may enter the kernel only through the queue.
    this.#inEffects = true;
    try {
      for (const [index, { kind, operation }] of effects.entries()) {
        if (this.#fatal !== null) return;
        if (kind === "protocol-transaction-start") {
          if (index !== effects.length - 1) {
            const error = new Error("protocol transaction start must be the final detached effect");
            this.#close(error);
            throw error;
          }
          this.#transactionStarts++;
          queueMicrotask(() => this.#startTransaction(`${index} for ${label}`, operation));
          return;
        }
        try {
          const result: unknown = operation();
          if (result !== undefined) throw new Error(`${kind} effect ${index} returned a value`);
        } catch (cause) {
          if (kind === "observer") {
            report(`[kernel-entry-gate] detached host phase failed for ${label}`, cause);
            continue;
          }
          if (this.#fatal !== null) throw this.#fatal;
          const error = new Error(`kernel protocol effect ${index} for ${label} failed`, { cause });
          this.#close(error);
          throw error;
        }
      }
    } finally {
      this.#inEffects = false;
      this.#goOn();
    }
  }

  #startTransaction(which: string, operation: () => undefined): void {
    this.#transactionStarts--;
    if (this.#fatal !== null) return;
    this.#statLeaseFence?.();
    this.#inTransactionStart = true;
    try {
      const result: unknown = operation();
      if (result !== undefined) throw new Error(`protocol transaction start ${which} returned a value`);
    } catch (cause) {
      this.#close(new Error(`protocol transaction start ${which} failed`, { cause }));
    } finally {
      this.#inTransactionStart = false;
      this.#goOn();
    }
  }

  #takeLock(): void {
    if (this.#lock === null) return;
    try {
      this.#lock.enter();
    } catch (cause) {
      let message = "taking the kernel lock failed";
      try { message = this.#lock.describeEntryFailure?.() ?? message; } catch { /* Then nobody knows who. */ }
      const error = new Error(message, { cause });
      this.#close(error);
      this.#goOn();
      throw error;
    }
  }

  /** Something is over. Report a failure if everything is, and else let the next
   * one in soon. */
  #goOn(): void {
    if (this.#export !== null || this.#entry !== null || this.#inEffects || this.#inTransactionStart
        || this.#draining) return;
    if (this.#unreported) {
      this.#unreported = false;
      try { this.#onFatal?.(this.#fatal!); } catch { report("[kernel-entry-gate] fatal-error handler failed"); }
    }
    if (this.#queue.length === 0 || this.#drainScheduled || this.#transactionStarts > 0) return;
    this.#drainScheduled = true;
    queueMicrotask(() => {
      this.#drainScheduled = false;
      this.#drain();
    });
  }

  #drain(): void {
    if (this.#export !== null || this.#inTransactionStart || this.#transactionStarts > 0) return;
    this.#draining = true;
    // A failure empties the queue.
    for (let next; this.#transactionStarts === 0 && (next = this.#queue.shift()) !== undefined;) {
      if (next.dedupeKey !== undefined) this.#queuedKeys.delete(next.dedupeKey);
      try {
        this.#runEffects(this.#enter(next.label, next.operation));
      } catch { /* The gate is closed, and reports why. */ }
    }
    this.#draining = false;
    this.#goOn();
  }
}

// ── A kernel instance whose exports go through the gate ──

interface Gated {
  readonly raw: WebAssembly.Instance;
  readonly gate: KernelEntryGate;
  /** For one entry only. */
  readonly scope?: KernelVoidIngressScope;
}

const gatedInstances = new WeakMap<WebAssembly.Instance, Gated>();
/** One instance has one gate: two would each let somebody in. */
const facades = new WeakMap<WebAssembly.Instance, WebAssembly.Instance>();

function makeFacade(exports: WebAssembly.Exports, gated: Gated): WebAssembly.Instance {
  const facade = Object.create(WebAssembly.Instance.prototype, {
    exports: { enumerable: true, value: exports },
  }) as WebAssembly.Instance;
  gatedInstances.set(facade, gated);
  return Object.freeze(facade);
}

function gatedOf(instance: WebAssembly.Instance, what: string): Gated {
  const gated = gatedInstances.get(instance);
  if (gated === undefined || gated.scope !== undefined) throw new Error(`${what} requires a registered gated instance`);
  return gated;
}

/** An instance with only the functions of `raw`, each behind `gate`. */
export function createKernelEntryGatedInstance(raw: WebAssembly.Instance, gate: KernelEntryGate): WebAssembly.Instance {
  const existing = facades.get(raw);
  if (existing !== undefined) {
    if (gatedInstances.get(existing)!.gate === gate) return existing;
    throw new Error("kernel WebAssembly instance is already owned by another entry gate");
  }
  const exports: Record<string, Function> = Object.create(null);
  for (const [name, value] of Object.entries(raw.exports)) {
    if (typeof value !== "function") continue;
    exports[name] = (...args: unknown[]): unknown =>
      gate.invokeKernelExport(name, value as (...args: unknown[]) => unknown, args);
  }
  const facade = makeFacade(Object.freeze(exports) as WebAssembly.Exports, { raw, gate });
  facades.set(raw, facade);
  return facade;
}

/**
 * The same instance for the entry that has `scope`. Callbacks that run between
 * its exports have only the other one, which refuses them meanwhile.
 */
export function createKernelEntryScopedInstance(
  instance: WebAssembly.Instance, scope: KernelVoidIngressScope,
): WebAssembly.Instance {
  const { raw, gate } = gatedOf(instance, "scoped kernel entry");
  if (entryScope(scope).gate !== gate) throw new Error("scoped kernel entry gate does not own the supplied scope");
  // WHY lazy: an entry calls a handful of the hundreds of exports, and there is
  // an entry for nearly every system call.
  const wrappers = new Map<string, Function>();
  const exports = new Proxy(Object.freeze(Object.create(null)), {
    get(_target, name) {
      if (typeof name !== "string") return undefined;
      const known = wrappers.get(name);
      if (known !== undefined) return known;
      const target = raw.exports[name];
      if (typeof target !== "function") return undefined;
      const wrapper = (...args: unknown[]): unknown =>
        gate.invokeKernelExport(name, target as (...args: unknown[]) => unknown, args, scope);
      wrappers.set(name, wrapper);
      return wrapper;
    },
  }) as WebAssembly.Exports;
  return makeFacade(exports, { raw, gate, scope });
}

/** Call export `name` of `instance` for the entry that has `scope`. */
export function invokeScopedKernelExport(
  scope: KernelVoidIngressScope, instance: WebAssembly.Instance, name: string, args: readonly unknown[],
): unknown {
  const { raw, gate } = gatedOf(instance, "scoped kernel entry");
  if (entryScope(scope).gate !== gate) throw new Error("scoped kernel entry gate does not own the supplied scope");
  return gate.invokeKernelExport(name, raw.exports[name] as (...args: unknown[]) => unknown, args, scope);
}

// ── What may be known about an instance without entering it ──

/** The instance itself, for one that has no gate or for any that has. */
function rawExports(instance: WebAssembly.Instance): WebAssembly.Exports {
  return (gatedInstances.get(instance)?.raw ?? instance).exports;
}

export function hasValidatedKernelEntryExport(instance: WebAssembly.Instance, name: string): boolean {
  return typeof rawExports(instance)[name] === "function";
}

/** An export as whoever has `instance` may call it, and how many arguments the
 * real one takes. */
export function validatedKernelEntryCallable(
  instance: WebAssembly.Instance, name: string,
): { readonly call: Function; readonly argumentCount: number } | undefined {
  const raw = rawExports(instance)[name];
  if (typeof raw !== "function") return undefined;
  return { call: instance.exports[name] as Function, argumentCount: raw.length };
}

export function validateKernelEntryMemoryOwnership(instance: WebAssembly.Instance, memory: WebAssembly.Memory): void {
  if (rawExports(instance).memory !== memory) {
    throw new Error("kernel entry instance does not own the supplied WebAssembly.Memory");
  }
}

/** Refuse an allocator that is not the one of `owner`, also if it is for one
 * entry only. */
export function validateKernelScratchAllocatorOwnership(
  owner: WebAssembly.Instance, callableInstance: WebAssembly.Instance, callable: Function,
): void {
  if (rawExports(owner) !== rawExports(callableInstance)) {
    throw new Error("kernel entry callable kernel_alloc_scratch belongs to another generation");
  }
  if (callableInstance.exports.kernel_alloc_scratch !== callable) {
    throw new Error("kernel entry callable kernel_alloc_scratch does not belong to its owner");
  }
}

export function validateKernelEntryGatedInstance(instance: WebAssembly.Instance): void {
  gatedOf(instance, "kernel scratch");
}

export function validateKernelEntryGateOwnership(instance: WebAssembly.Instance, gate: KernelEntryGate): void {
  if (gatedInstances.get(instance)?.gate !== gate) throw new Error("kernel entry gate does not own the supplied instance");
}
