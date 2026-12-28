/**
 * Cache of compiled WebAssembly modules, owned by the
 * kernel worker on both hosts.
 *
 * Every engine Kandelo runs on shares one `WebAssembly.Module`'s compiled
 * code with each worker the module is posted to, while each separate
 * compilation of the same bytes produces another full copy of machine code.
 * Compiled code is the dominant browser cost for large guests (SpiderMonkey
 * caps all of it at 2 GiB per content process), so the kernel worker
 * shares one compiled module across launches with the same executable identity.
 *
 * A verified archive extent identifies its decoded bytes directly. An ordinary
 * VFS file uses its kernel-scoped file version, shared by hard links and retired
 * on write. Inputs without kernel provenance use the exact admitted buffer.
 * Callers run ABI, artifact, permission, and fork validation on each launch.
 *
 * Lifetime. The cache holds no module alive by itself beyond the bounded
 * retention window below. Each entry is a `WeakRef`: the strong references
 * belong to the users of a module — the kernel worker's per-process records
 * and launch continuations still in flight — so a module stays shareable
 * exactly while some live process or pending launch holds it, and becomes
 * collectable with its last user. A finalization callback then drops the
 * stale key. On top of that, two LRU pools retain recently used modules
 * strongly for {@link DEFAULT_WASM_MODULE_RETENTION}'s idle window, each
 * bounded by total Wasm bytes. The window restarts at every launch and when
 * the host reports a process gone ({@link WasmModuleCache.released}), so it
 * measures idle time, not run time. The small pool keeps a short program run
 * repeatedly from a shell (`ls`, `cat`, a build step) from recompiling on
 * every run merely because the garbage collector happened to run between two
 * launches. The large pool does the same for big programs a build runs again
 * and again (a compiler driven by `dub` or `make`): those cost the most to
 * compile, and an engine that tiers code up while it runs keeps that work
 * only while the module survives. A large module joins its pool only at its
 * second launch within the window, so a big program run once does not hold
 * engine code after it exits; once it has joined, every later launch or
 * release re-admits it, even when its window closed during a long run. The
 * pools are separate so one large module never evicts the small ones, and
 * many small modules never fill the large budget.
 */

import type { SharedLibraryStats } from "./shared-libraries";
import { bindProgramFacts } from "./program-facts";
import { isSharedProgramBytes, privateProgramBytes, releaseBytes, type ProgramBytes } from "./program-bytes";

/** Which instantiation shape of a program's bytes a module was compiled for. */
export type WasmModuleVariant = "program" | "thread";

export interface WasmModuleRetentionPolicy {
  /**
   * Upper bound on the summed Wasm byte length of the small pool, and the
   * largest module it holds. Larger modules go to the large pool.
   */
  readonly maxBytes: number;
  /**
   * Upper bound on the summed Wasm byte length of modules larger than
   * `maxBytes`. Zero or absent: such modules are never retained past their
   * last user.
   */
  readonly largeMaxBytes?: number;
  /**
   * How long a module stays retained after its most recent launch or
   * release. Zero disables retention.
   */
  readonly idleMs: number;
}

/**
 * Retain recently used modules for 30 seconds after their last launch or
 * release: up to 16 MiB of Wasm bytes of modules no larger than that, and up
 * to 128 MiB of larger ones launched at least twice. See
 * docs/architecture.md "Compiled module sharing" for the measurements behind
 * these values.
 */
export const DEFAULT_WASM_MODULE_RETENTION: WasmModuleRetentionPolicy =
  Object.freeze({
    maxBytes: 16 * 1024 * 1024,
    largeMaxBytes: 128 * 1024 * 1024,
    idleMs: 30_000,
  });

export interface WasmModuleCacheStats {
  /** Engine compilations started by the cache. */
  readonly compiles: number;
  /** Engine compilations that rejected (each one is also in `compiles`). */
  readonly compileFailures: number;
  /** Summed wall time of those compilations. */
  readonly compileMs: number;
  /** Summed byte length of the Wasm bytes those compilations consumed. */
  readonly compiledBytes: number;
  /** Requests satisfied by a module that was already compiled. */
  readonly hits: number;
  /** Requests that joined a compilation of the same bytes already running. */
  readonly joins: number;
  /**
   * Compilations of a thread-patched program (each one is also in
   * `compiles`). A program whose patch leaves its bytes unchanged runs its
   * threads on the program module and never adds here.
   */
  readonly threadCompiles: number;
  /** Thread-module requests satisfied by an already compiled thread module. */
  readonly threadHits: number;
  /** Thread-module requests that joined a thread compilation in flight. */
  readonly threadJoins: number;
  /** Legacy diagnostic. Executable cache keys require zero full Wasm digests. */
  readonly digests: number;
  /** Legacy diagnostic in milliseconds. */
  readonly digestMs: number;
  /** Legacy diagnostic in bytes. */
  readonly digestedBytes: number;
  /** Keys whose module is still reachable. */
  readonly liveEntries: number;
  /** Modules currently held by the retention window. */
  readonly retainedEntries: number;
  /** Summed Wasm byte length of those modules. */
  readonly retainedBytes: number;
  /** The part of `retainedBytes` held by the large pool. */
  readonly retainedLargeBytes: number;
  /** Compiled shared libraries, which have their own cache. */
  readonly libraries?: SharedLibraryStats;
}

export interface WasmModuleCacheOptions {
  readonly compile?: (bytes: ArrayBuffer) => Promise<WebAssembly.Module>;
  /**
   * [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP]
   * What to compile in place of an image, or undefined to compile the image
   * itself (`RetirementChecksService.rewrite`). Every other use of the
   * program's bytes, module reflection and fork resume included, keeps the
   * original.
   */
  readonly rewrite?: (image: ProgramBytes) => Promise<ArrayBuffer | undefined>;
  /** Read a program while the engine compiles it. */
  readonly read?: (program: ProgramBytes) => SharedArrayBuffer;
  readonly retention?: WasmModuleRetentionPolicy;
  readonly now?: () => number;
}

interface ContentIdentity {
  readonly id: string;
  readonly byteLength: number;
  readonly templateId: ArrayBuffer;
}

interface KernelFileVersion {
  readonly kernel: WebAssembly.Instance;
  readonly version: bigint;
}

/** A proof issued by the kernel for the complete prepared executable read. */
export type KernelExecContentIdentity =
  | KernelFileVersion
  | { readonly archiveKey: Uint8Array };

/**
 * The template ID a frozen machine gave a program: the stored stack and
 * module state of each of its threads name that ID.
 */
export interface FrozenProgramIdentity {
  readonly frozenTemplateId: Uint8Array;
}

const LOCAL_TEMPLATE_DOMAIN = new TextEncoder().encode("kandelo:");

interface WeakEntry {
  readonly ref: WeakRef<WebAssembly.Module>;
}

interface RetainedEntry {
  readonly module: WebAssembly.Module;
  readonly byteLength: number;
  /** Held by the large pool (larger than the policy's `maxBytes`). */
  readonly large: boolean;
  expiresAt: number;
}

interface MutableStats {
  compiles: number;
  compileFailures: number;
  compileMs: number;
  compiledBytes: number;
  hits: number;
  joins: number;
  threadCompiles: number;
  threadHits: number;
  threadJoins: number;
}

function toHex(digest: ArrayBuffer): string {
  let hex = "";
  for (const byte of new Uint8Array(digest)) {
    hex += byte.toString(16).padStart(2, "0");
  }
  return hex;
}

/**
 * How many large-module keys the cache remembers in each of its single-use
 * and admitted lists. Keys only: no module is held by them.
 */
const MAX_LARGE_KEYS = 64;

/** Inserts `key` as most recent and drops the oldest past the bound. */
function remember(
  keys: Map<string, number> | Set<string>,
  key: string,
  value = 0,
): void {
  if (keys instanceof Map) keys.set(key, value);
  else keys.add(key);
  for (const oldest of keys.keys()) {
    if (keys.size <= MAX_LARGE_KEYS) break;
    keys.delete(oldest);
  }
}

export class WasmModuleCache {
  readonly #compile: (bytes: ArrayBuffer) => Promise<WebAssembly.Module>;
  readonly #rewrite: WasmModuleCacheOptions["rewrite"];
  readonly #read: WasmModuleCacheOptions["read"];
  readonly #retention: WasmModuleRetentionPolicy;
  readonly #now: () => number;
  readonly #entries = new Map<string, WeakEntry>();
  readonly #inflight = new Map<string, Promise<WebAssembly.Module>>();
  /**
   * The process record retains the admitted buffer and its identity, so fork
   * and thread creation can use the running image after its file is unlinked.
   */
  readonly #identities = new WeakMap<ProgramBytes, ContentIdentity>();
  /** The one shared copy of each identified image, while any Worker or
   * process record holds it. See program-bytes.ts. */
  readonly #sharedImages = new Map<string, WeakRef<SharedArrayBuffer>>();
  readonly #sharedImageFinalizer = new FinalizationRegistry<string>((id) => {
    if (this.#sharedImages.get(id)?.deref() === undefined) this.#sharedImages.delete(id);
  });
  readonly #kernelScopes = new WeakMap<WebAssembly.Instance, bigint>();
  #nextScope = 0n;
  readonly #retained = new Map<string, RetainedEntry>();
  #retainedBytes = 0;
  #retainedLargeBytes = 0;
  /** Keys and size of each module this cache produced, for `released`. */
  readonly #modules = new WeakMap<
    WebAssembly.Module,
    { readonly keys: string[]; readonly byteLength: number }
  >();
  /**
   * When the window of a large module's single use closes, by key. A second
   * launch before then admits the module to the large pool. Holds no module.
   */
  readonly #largeUses = new Map<string, number>();
  /**
   * Large modules that have joined their pool, most recent last. A later
   * use re-admits them even after their window closed during a long run.
   * Holds no module.
   */
  readonly #largeAdmitted = new Set<string>();
  #sweepTimer: ReturnType<typeof setTimeout> | null = null;
  #sweepAt = Infinity;
  readonly #finalizer = new FinalizationRegistry<string>((key) => {
    const entry = this.#entries.get(key);
    if (entry && entry.ref.deref() === undefined) this.#entries.delete(key);
  });
  readonly #stats: MutableStats = {
    compiles: 0,
    compileFailures: 0,
    compileMs: 0,
    compiledBytes: 0,
    hits: 0,
    joins: 0,
    threadCompiles: 0,
    threadHits: 0,
    threadJoins: 0,
  };

  constructor(options: WasmModuleCacheOptions = {}) {
    this.#compile = options.compile ?? ((bytes) => WebAssembly.compile(bytes));
    this.#rewrite = options.rewrite;
    this.#read = options.read;
    this.#retention = options.retention ?? DEFAULT_WASM_MODULE_RETENTION;
    this.#now = options.now ?? (() => performance.now());
  }

  /**
   * The module for exactly `bytes`, compiled at most once while a compiled
   * copy is reachable. Rejects with the engine's own error (for example
   * `WebAssembly.CompileError`) when the bytes do not compile; failures are
   * never cached.
   */
  async programModule(
    bytes: ProgramBytes, proof?: KernelExecContentIdentity | FrozenProgramIdentity,
  ): Promise<WebAssembly.Module> {
    const identity = this.#identify(bytes, proof);
    return this.#getOrCompile(
      "program",
      identity,
      // The rewriter's Worker reads the image, and the launch shares it with
      // its own Workers next: make the one shared copy now.
      () => this.#compileProgram(
        this.#rewrite && !isSharedProgramBytes(bytes) ? this.sharedProgramImage(bytes) : bytes,
      ),
    );
  }

  /** A launch may transport the module only when this cache already bound
   * its exact, kernel-owned immutable byte buffer to the requested variant.
   * A new buffer, a cleared cache, or an expired module uses byte compilation. */
  cachedModuleForOwnedBytes(bytes: ProgramBytes, variant: WasmModuleVariant): WebAssembly.Module | undefined {
    const identity = this.#identities.get(bytes);
    if (!identity || identity.byteLength !== bytes.byteLength) return undefined;
    return this.#entries.get(`${variant}:${identity.id}`)?.ref.deref();
  }

  /** Copy the fork template ID for this exact, already identified program buffer. */
  programTemplateId(bytes: ProgramBytes): Uint8Array | undefined {
    const identity = this.#identities.get(bytes);
    if (identity?.byteLength !== bytes.byteLength) return undefined;
    // The init message gets its own copy of the cached template ID.
    return new Uint8Array(identity.templateId.slice(0));
  }

  /**
   * The thread-entry module for a program, keyed by the program's own bytes.
   * `patchForThread` must be a pure function of those bytes. When it leaves
   * them unchanged, the thread module is the program module itself.
   */
  async threadModule(
    programBytes: ProgramBytes,
    patchForThread: (bytes: ArrayBuffer) => ArrayBuffer,
  ): Promise<WebAssembly.Module> {
    const identity = this.#identify(programBytes);
    return this.#getOrCompile("thread", identity, () => {
      const source = privateProgramBytes(programBytes);
      const patched = patchForThread(source);
      if (patched !== source) {
        this.#stats.threadCompiles += 1;
        if (source !== programBytes) releaseBytes(source);
        return this.#compileBytes(patched).then(({ module }) => module).finally(() => releaseBytes(patched));
      }
      if (source !== programBytes) releaseBytes(source);
      return this.#getOrCompile(
        "program",
        identity,
        () => this.#compileProgram(programBytes),
      );
    });
  }

  /**
   * The shared copy of an image this cache identified, created on first
   * use and reused by every later launch of the same content while any
   * holder keeps it. Every Worker that runs the image shares it instead of
   * receiving its own copy.
   */
  sharedProgramImage(bytes: ProgramBytes): SharedArrayBuffer {
    if (isSharedProgramBytes(bytes)) return bytes;
    const identity = this.#identify(bytes);
    const existing = this.#sharedImages.get(identity.id)?.deref();
    if (existing && existing.byteLength === bytes.byteLength) return existing;
    const image = new SharedArrayBuffer(bytes.byteLength);
    new Uint8Array(image).set(new Uint8Array(bytes));
    this.#identities.set(image, identity);
    this.#sharedImages.set(identity.id, new WeakRef(image));
    this.#sharedImageFinalizer.register(image, identity.id);
    return image;
  }

  /** That shared copy for content the kernel identified, if it still exists. */
  sharedImageOf(proof: KernelExecContentIdentity, byteLength: number): SharedArrayBuffer | undefined {
    const image = this.#sharedImages.get(this.#identityOf(byteLength, proof).id)?.deref();
    return image?.byteLength === byteLength ? image : undefined;
  }

  stats(): WasmModuleCacheStats {
    let liveEntries = 0;
    for (const [key, entry] of this.#entries) {
      if (entry.ref.deref() === undefined) this.#entries.delete(key);
      else liveEntries += 1;
    }
    return {
      ...this.#stats,
      digests: 0,
      digestMs: 0,
      digestedBytes: 0,
      liveEntries,
      retainedEntries: this.#retained.size,
      retainedBytes: this.#retainedBytes,
      retainedLargeBytes: this.#retainedLargeBytes,
    };
  }

  /**
   * Reports that the host dropped one user of `module` (a process exited or
   * was replaced by exec). Restarts the module's retention window, so a
   * program that ran longer than the window is still retained after it ends.
   * Modules this cache did not produce are ignored.
   */
  released(module: WebAssembly.Module): void {
    const known = this.#modules.get(module);
    if (!known) return;
    for (const key of known.keys) {
      this.#retain(key, module, known.byteLength, false);
    }
  }

  /** Retain a module compiled elsewhere like one this cache produced. */
  adopt(key: string, module: WebAssembly.Module, byteLength: number): void {
    this.#modules.set(module, { keys: [key], byteLength });
    this.#retain(key, module, byteLength, true);
  }

  /** Drop every entry and retained module, e.g. when the kernel is destroyed. */
  clear(): void {
    this.#entries.clear();
    this.#inflight.clear();
    this.#sharedImages.clear();
    this.#retained.clear();
    this.#retainedBytes = 0;
    this.#retainedLargeBytes = 0;
    this.#largeUses.clear();
    this.#largeAdmitted.clear();
    this.#cancelSweep();
  }

  #identify(bytes: ProgramBytes, proof?: KernelExecContentIdentity | FrozenProgramIdentity): ContentIdentity {
    const known = this.#identities.get(bytes);
    if (known && known.byteLength === bytes.byteLength) return known;
    const identity = proof && "frozenTemplateId" in proof
      ? this.#frozenIdentity(bytes.byteLength, proof.frozenTemplateId)
      : this.#identityOf(bytes.byteLength, proof);
    this.#identities.set(bytes, identity);
    return identity;
  }

  #identityOf(byteLength: number, proof?: KernelExecContentIdentity): ContentIdentity {
    if (!proof || !("archiveKey" in proof)) return this.#localIdentity(byteLength, proof);
    const templateId = proof.archiveKey.slice().buffer;
    return { id: `archive:${byteLength}:${toHex(templateId)}`, byteLength, templateId };
  }

  /** No program that this cache identifies later gets the scope of a frozen
   * ID, so none gets that ID for other bytes of the same length. */
  #frozenIdentity(byteLength: number, frozen: Uint8Array): ContentIdentity {
    const templateId = frozen.slice().buffer;
    if (LOCAL_TEMPLATE_DOMAIN.every((byte, at) => frozen[at] === byte)) {
      const scope = new DataView(templateId).getBigUint64(8, true);
      if (scope > this.#nextScope) this.#nextScope = scope;
    }
    return { id: `frozen:${byteLength}:${toHex(templateId)}`, byteLength, templateId };
  }

  #localIdentity(byteLength: number, file?: KernelFileVersion): ContentIdentity {
    let scope = file && this.#kernelScopes.get(file.kernel);
    if (scope === undefined) {
      scope = ++this.#nextScope;
      if (file) this.#kernelScopes.set(file.kernel, scope);
    }
    const version = file?.version ?? 0n;
    const templateId = new ArrayBuffer(32);
    new Uint8Array(templateId).set(LOCAL_TEMPLATE_DOMAIN);
    const fields = new DataView(templateId);
    fields.setBigUint64(8, scope, true);
    fields.setBigUint64(16, version, true);
    fields.setBigUint64(24, BigInt(byteLength), true);
    return {
      id: `local:${scope}:${version}:${byteLength}`,
      byteLength,
      templateId,
    };
  }

  #getOrCompile(
    variant: WasmModuleVariant,
    identity: ContentIdentity,
    produce: () => Promise<WebAssembly.Module>,
  ): Promise<WebAssembly.Module> {
    const key = `${variant}:${identity.id}`;
    const cached = this.#entries.get(key)?.ref.deref();
    if (cached !== undefined) {
      this.#stats.hits += 1;
      if (variant === "thread") this.#stats.threadHits += 1;
      this.#retain(key, cached, identity.byteLength, true);
      return Promise.resolve(cached);
    }
    const pending = this.#inflight.get(key);
    if (pending) {
      this.#stats.joins += 1;
      if (variant === "thread") this.#stats.threadJoins += 1;
      return pending;
    }
    const compilation = (async () => {
      const module = await produce();
      this.#entries.set(key, { ref: new WeakRef(module) });
      this.#finalizer.register(module, key);
      const known = this.#modules.get(module);
      if (known) {
        if (!known.keys.includes(key)) known.keys.push(key);
      } else {
        this.#modules.set(module, {
          keys: [key],
          byteLength: identity.byteLength,
        });
      }
      this.#retain(key, module, identity.byteLength, true);
      return module;
    })();
    this.#inflight.set(key, compilation);
    const settle = () => {
      if (this.#inflight.get(key) === compilation) this.#inflight.delete(key);
    };
    compilation.then(settle, settle);
    return compilation;
  }

  async #compileProgram(bytes: ProgramBytes): Promise<WebAssembly.Module> {
    const { module, facts } = await this.#compileBytes(bytes, this.#read);
    if (facts) bindProgramFacts(module, facts);
    return module;
  }

  async #compileBytes(
    bytes: ProgramBytes, read?: WasmModuleCacheOptions["read"],
  ): Promise<{ module: WebAssembly.Module; facts?: SharedArrayBuffer }> {
    const start = this.#now();
    this.#stats.compiles += 1;
    this.#stats.compiledBytes += bytes.byteLength;
    try {
      const source = await this.#rewrite?.(bytes) ?? privateProgramBytes(bytes);
      try {
        // The engine compiles on its own threads while this one reads.
        const [module, facts] = await Promise.all([this.#compile(source), (async () => read?.(bytes))()]);
        return { module, facts };
      } finally {
        // `source` is the caller's own buffer when that one is private.
        if (source !== bytes) releaseBytes(source);
      }
    } catch (error) {
      this.#stats.compileFailures += 1;
      throw error;
    } finally {
      this.#stats.compileMs += this.#now() - start;
    }
  }

  #retain(
    key: string,
    module: WebAssembly.Module,
    byteLength: number,
    launch: boolean,
  ): void {
    const { maxBytes, idleMs } = this.#retention;
    const previous = this.#retained.get(key);
    if (previous) this.#release(key, previous);
    const large = byteLength > maxBytes;
    const bound = large ? (this.#retention.largeMaxBytes ?? 0) : maxBytes;
    if (idleMs <= 0 || bound <= 0 || byteLength > bound) return;
    const now = this.#now();
    const expiresAt = now + idleMs;
    if (large) {
      const useEndsAt = this.#largeUses.get(key);
      this.#largeUses.delete(key);
      const admitted = this.#largeAdmitted.delete(key);
      const reused = launch && useEndsAt !== undefined && useEndsAt > now;
      if (!previous && !admitted && !reused) {
        // One use so far: remember it, most recent last, and hold nothing.
        remember(this.#largeUses, key, expiresAt);
        return;
      }
      remember(this.#largeAdmitted, key);
    }
    // Map order is launch recency: re-inserting moves the key to the end.
    this.#retained.set(key, { module, byteLength, large, expiresAt });
    this.#retainedBytes += byteLength;
    if (large) this.#retainedLargeBytes += byteLength;
    // Evict least recently launched modules of the same pool only.
    for (const [oldest, entry] of this.#retained) {
      if (this.#poolBytes(large) <= bound) break;
      if (entry.large === large) this.#release(oldest, entry);
    }
    this.#scheduleSweep(expiresAt);
  }

  #poolBytes(large: boolean): number {
    return large
      ? this.#retainedLargeBytes
      : this.#retainedBytes - this.#retainedLargeBytes;
  }

  #release(key: string, entry: RetainedEntry): void {
    this.#retained.delete(key);
    this.#retainedBytes -= entry.byteLength;
    if (entry.large) this.#retainedLargeBytes -= entry.byteLength;
  }

  #scheduleSweep(at: number): void {
    if (this.#sweepTimer !== null && this.#sweepAt <= at) return;
    this.#cancelSweep();
    this.#sweepAt = at;
    const timer = setTimeout(
      () => this.#sweep(),
      Math.max(0, at - this.#now()),
    );
    // A retained module must never keep a Node kernel worker alive.
    (timer as { unref?: () => void }).unref?.();
    this.#sweepTimer = timer;
  }

  #cancelSweep(): void {
    if (this.#sweepTimer !== null) clearTimeout(this.#sweepTimer);
    this.#sweepTimer = null;
    this.#sweepAt = Infinity;
  }

  #sweep(): void {
    this.#sweepTimer = null;
    this.#sweepAt = Infinity;
    const now = this.#now();
    let next = Infinity;
    for (const [key, entry] of this.#retained) {
      if (entry.expiresAt <= now) {
        this.#release(key, entry);
      } else {
        next = Math.min(next, entry.expiresAt);
      }
    }
    if (next !== Infinity) this.#scheduleSweep(next);
  }
}
