/**
 * Compiled code shared by the process and thread Workers of a Node host.
 *
 * Every program runs in a new Worker, and Node compiles the Worker entry
 * again in each one. V8 can start from code another isolate compiled. A
 * Worker whose program has ended stores its compiled entry here, with the
 * functions that program used, and Workers started later begin with it.
 *
 * It is stored twice. An ordinary program and a fork child use different
 * parts of the entry, so the second copy comes from the other kind, in a
 * Worker that began with the first copy, and holds the code of both.
 *
 * The cache lives in shared memory for as long as the adapter does. It is
 * never written to a file, so it cannot be stale or come from elsewhere.
 *
 * WHY TypeScript: compiling a JavaScript Worker entry is the Node host's own
 * work, and `node:vm` is the only interface to V8's code cache.
 */

export type NodeWorkerProgramKind = "program" | "fork-child";

export interface NodeWorkerCode {
  /** Path of a CommonJS Worker entry. */
  readonly entry: string;
  readonly cache: SharedArrayBuffer;
}

// Header words: the state, then for each copy its length and kind.
// A state counts up: 0 empty, 1 the first copy is being written, 2 it is
// ready, 3 the second copy is being written, 4 it is ready.
const HEADER_WORDS = 6;
const HEADER_BYTES = HEADER_WORDS * 4;
const COPIES = 2;

/** Set by the bootstrap in each Worker that may store the cache. */
const STORE = Symbol.for("kandelo.node-worker.store-code");

/**
 * Room for one copy, as a multiple of the entry's size. V8's cache of the
 * whole compiled entry takes about 1.6 times its source. A copy that does
 * not fit is not stored, and then every later Worker compiles the entry
 * again. Pages no copy reaches are never touched, so they cost nothing.
 */
export const NODE_WORKER_CODE_ROOM = 4;

/** A cache with room for copies of up to `copyBytes`. */
export function createNodeWorkerCodeCache(copyBytes: number): SharedArrayBuffer {
  return new SharedArrayBuffer(HEADER_BYTES + COPIES * copyBytes);
}

/** @internal How many copies are ready. */
export function nodeWorkerCodeCopies(cache: SharedArrayBuffer): number {
  return Atomics.load(new Int32Array(cache, 0, HEADER_WORDS), 0) >> 1;
}

/**
 * The Worker's first script: run the entry from the cached code, if any.
 *
 * WHY source text: a source checkout has no compiled file to start from, and
 * a function's own text is not safe to use, because bundlers add calls to
 * helpers the Worker does not have. `process.getBuiltinModule` works whether
 * the inherited options make Node read this as CommonJS or as a module.
 */
export const NODE_WORKER_CODE_BOOTSTRAP = `{
  const { readFileSync } = process.getBuiltinModule("node:fs");
  const { createRequire } = process.getBuiltinModule("node:module");
  const { dirname } = process.getBuiltinModule("node:path");
  const { Script } = process.getBuiltinModule("node:vm");
  const { entry, cache } = process.getBuiltinModule("node:worker_threads").workerData.code;
  const header = new Int32Array(cache, 0, ${HEADER_WORDS});
  const capacity = (cache.byteLength - ${HEADER_BYTES}) / ${COPIES};
  const copyAt = (index) => new Uint8Array(cache, ${HEADER_BYTES} + index * capacity, capacity);
  const copies = Atomics.load(header, 0) >> 1;
  const last = copies - 1;
  // V8 checks the cache against its own version, flags and this source, and
  // compiles normally if one differs.
  const cachedData = copies === 0
    ? undefined : new Uint8Array(copyAt(last).subarray(0, header[1 + 2 * last]));
  const script = new Script(
    "(function (exports, require, module, __filename, __dirname) { " + readFileSync(entry, "utf8") + "\\n})",
    { filename: entry, cachedData },
  );
  if (copies < ${COPIES}) {
    globalThis[Symbol.for("${STORE.description}")] = (kind) => {
      if (copies === 1 && header[2] === kind) return;
      // Only a Worker that began with the newest copy may add to it.
      if (Atomics.compareExchange(header, 0, 2 * copies, 2 * copies + 1) !== 2 * copies) return;
      const code = script.createCachedData();
      // A copy that does not fit leaves the state at "being written": no
      // Worker reads it, and none tries again.
      if (code.byteLength > capacity) return;
      copyAt(copies).set(code);
      header[1 + 2 * copies] = code.byteLength;
      header[2 + 2 * copies] = kind;
      Atomics.store(header, 0, 2 * copies + 2);
    };
  }
  const module = { exports: {} };
  script.runInThisContext()(module.exports, createRequire(entry), module, entry, dirname(entry));
}`;

/**
 * Store this Worker's compiled code if the cache lacks this kind of program.
 * Called once the program has ended, so the copy holds the functions it used.
 */
export function storeNodeWorkerCode(kind: NodeWorkerProgramKind): void {
  const realm = globalThis as Record<symbol, unknown>;
  const store = realm[STORE] as ((kind: number) => void) | undefined;
  delete realm[STORE];
  try {
    store?.(kind === "program" ? 1 : 2);
  } catch {
    // Without a cache, later Workers compile the entry as this one did.
  }
}
