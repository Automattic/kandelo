export interface WorkerHandle {
  postMessage(message: unknown, transfer?: Transferable[]): void;
  on(event: "message", handler: (message: unknown) => void): void;
  on(event: "error", handler: (error: Error) => void): void;
  on(event: "exit", handler: (code: number) => void): void;
  off(event: "message", handler: (message: unknown) => void): void;
  off(event: "error", handler: (error: Error) => void): void;
  off(event: "exit", handler: (code: number) => void): void;
  off(event: string, handler: (...args: unknown[]) => void): void;
  terminate(): Promise<number>;
}

export interface WorkerAdapter {
  /**
   * Start a Worker with `workerData`. `transfer` moves objects in it (the
   * Worker supervisor's `KernelPortMessage` port) instead of copying them.
   * If this throws, or the handle reports a `WorkerRefusedError`, no Worker
   * got `workerData`: whoever owns a memory in it can use that again.
   */
  createWorker(workerData: unknown, transfer?: Transferable[]): WorkerHandle;
  /**
   * In-thread kernel: what the adapter sends each spare Worker it starts, so
   * the spare instantiates its kernel instance before a launch takes it
   * (`DirectPrepareMessage`). Undefined: send nothing.
   */
  setSparePreparation?(preparation: () => DirectKernelPreparation | undefined): void;
}

// --- Mock implementation for testing ---

export class MockWorkerHandle implements WorkerHandle {
  sentMessages: unknown[] = [];
  private messageHandlers: ((msg: unknown) => void)[] = [];
  private errorHandlers: ((err: Error) => void)[] = [];
  private exitHandlers: ((code: number) => void)[] = [];

  postMessage(message: unknown): void {
    this.sentMessages.push(message);
  }

  on(event: "message", handler: (msg: unknown) => void): void;
  on(event: "error", handler: (err: Error) => void): void;
  on(event: "exit", handler: (code: number) => void): void;
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  on(event: string, handler: (...args: any[]) => void): void {
    switch (event) {
      case "message":
        this.messageHandlers.push(handler as (msg: unknown) => void);
        break;
      case "error":
        this.errorHandlers.push(handler as (err: Error) => void);
        break;
      case "exit":
        this.exitHandlers.push(handler as (code: number) => void);
        break;
    }
  }

  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  off(event: string, handler: (...args: any[]) => void): void {
    switch (event) {
      case "message": {
        const idx = this.messageHandlers.indexOf(handler as (msg: unknown) => void);
        if (idx >= 0) this.messageHandlers.splice(idx, 1);
        break;
      }
      case "error": {
        const idx = this.errorHandlers.indexOf(handler as (err: Error) => void);
        if (idx >= 0) this.errorHandlers.splice(idx, 1);
        break;
      }
      case "exit": {
        const idx = this.exitHandlers.indexOf(handler as (code: number) => void);
        if (idx >= 0) this.exitHandlers.splice(idx, 1);
        break;
      }
    }
  }

  async terminate(): Promise<number> {
    return 0;
  }

  // --- Test helpers ---

  simulateMessage(msg: unknown): void {
    for (const h of this.messageHandlers) h(msg);
  }

  simulateError(err: Error): void {
    for (const h of this.errorHandlers) h(err);
  }

  simulateExit(code: number): void {
    for (const h of this.exitHandlers) h(code);
  }
}

export class MockWorkerAdapter implements WorkerAdapter {
  lastWorker: MockWorkerHandle | null = null;
  lastWorkerData: unknown = null;
  allWorkers: MockWorkerHandle[] = [];

  createWorker(workerData: unknown): WorkerHandle {
    const handle = new MockWorkerHandle();
    this.lastWorker = handle;
    this.lastWorkerData = workerData;
    this.allWorkers.push(handle);
    return handle;
  }
}

// --- Node.js implementation ---

import { Worker, type WorkerOptions } from "node:worker_threads";
import { fileURLToPath, pathToFileURL } from "node:url";
import { createRequire } from "node:module";
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { NODE_WORKER_INIT_BY_MESSAGE } from "./node/worker-initialization";
import { createNodeWorkerCodeCache, NODE_WORKER_CODE_BOOTSTRAP, NODE_WORKER_CODE_ROOM, type NodeWorkerCode } from "./node/worker-code-cache";
import { compiledWorkerEntryIsCurrent } from "./compiled-worker-entry";
import { nodeWorkerCompiled, nodeWorkerSource, type NodeWorkerFile } from "./node/worker-files";
import { postSparePreparation, SPARE_WORKERS, SpareWorkerPool } from "./spare-worker-pool";
import { avoidWasmCodeCollectorCrash } from "./v8-wasm-code-gc";
import type { DirectKernelPreparation } from "../direct/direct-workers";

// Wasm guest stacks consume the embedding worker's native stack when engines
// recurse through Wasm frames. Keep the default high enough for stack-heavy
// POSIX workloads while retaining an environment override for constrained
// embedders.
const DEFAULT_NODE_WORKER_STACK_SIZE_MB = 32;

function currentModuleUrl(): string {
  if (typeof __filename !== "undefined") return pathToFileURL(__filename).href;
  return import.meta.url;
}

/** @internal Exported so the host policy can be validated without spawning a worker. */
export function nodeWorkerStackSizeMb(
  raw = process.env.KANDELO_NODE_WORKER_STACK_SIZE_MB,
): number {
  if (raw === undefined || raw === "") return DEFAULT_NODE_WORKER_STACK_SIZE_MB;
  const parsed = Number(raw);
  if (!Number.isFinite(parsed) || parsed <= 0) {
    throw new Error(`invalid KANDELO_NODE_WORKER_STACK_SIZE_MB: ${raw}`);
  }
  return parsed;
}

/**
 * WHY for programs' Workers: a file one opens in a host directory belongs to
 * the kernel, which other processes may share it with. Node would close it
 * with the Worker, and warn when another Worker closes it before. The Worker
 * supervisor, which starts them, needs this too: a Worker cannot opt out if
 * the one that starts it has not.
 */
export const SHARED_DESCRIPTORS = { trackUnmanagedFds: false } as const;

/** @internal Exported so tests can verify resource-limit composition. */
export function nodeWorkerOptions(
  workerData: unknown,
  options: WorkerOptions = {},
): WorkerOptions {
  return {
    ...options,
    workerData,
    resourceLimits: {
      ...options.resourceLimits,
      stackSizeMb: nodeWorkerStackSizeMb(),
    },
  };
}

const TSX_LOADER_SPECIFIER = /^tsx(?:\/|$)|[\\/]tsx[\\/]dist[\\/]/;

/**
 * @internal Exported so the kernel worker shares the rule and tests can
 * verify it.
 *
 * WHY: the tsx CLI (`--require .../tsx/dist/preflight.cjs --import
 * file:///.../tsx/dist/loader.mjs`) and `node --import tsx/esm` put the tsx
 * loader in process.execArgv. A Worker created without `execArgv` inherits
 * the list, so every Worker loads tsx again although a compiled or bundled
 * entry is already JavaScript. Node rejects V8 flags in an explicit Worker
 * `execArgv` (ERR_WORKER_INVALID_EXEC_ARGV), so the other arguments cannot be
 * passed on selectively. The result is an empty list: V8 flags are
 * process-wide and stay in effect, and Node per-thread options are not
 * inherited. Without a tsx loader the result is `undefined`, which keeps
 * Node's inheritance.
 */
export function nodeCompiledWorkerExecArgv(
  execArgv: readonly string[] = process.execArgv,
): string[] | undefined {
  const loadsTsx = execArgv.some((argument, index) => {
    const inline = /^--(?:require|import)=(.*)$/.exec(argument);
    const specifier = inline
      ? inline[1]
      : /^(?:--require|-r|--import)$/.test(argument)
        ? execArgv[index + 1]
        : undefined;
    return specifier !== undefined && TSX_LOADER_SPECIFIER.test(specifier);
  });
  return loadsTsx ? [] : undefined;
}

/** @internal Exported so the process-memory ownership policy stays testable. */
export function nodeWorkerInitialization(
  init: unknown,
  initializeByMessage: boolean,
):
  | {
    transport: "worker-data";
    workerDataValue: unknown;
  }
  | {
    transport: "message";
    workerDataValue: typeof NODE_WORKER_INIT_BY_MESSAGE;
    initialMessage: unknown;
  } {
  if (!initializeByMessage) {
    return {
      transport: "worker-data",
      workerDataValue: init,
    };
  }
  // WHY: built-in process init carries Shared WebAssembly.Memory. Node exposes
  // the structured clone as the worker module's workerData value. The matched
  // lifecycle reached lower peak RSS when Kandelo avoided that startup route.
  // A one-shot message keeps the same structured-clone semantics while letting
  // its listener and message be released after delivery.
  return {
    transport: "message",
    workerDataValue: NODE_WORKER_INIT_BY_MESSAGE,
    initialMessage: init,
  };
}

export class NodeWorkerAdapter implements WorkerAdapter {
  private entryUrl: URL;
  /** The entry if it is one of ours, which are not found by their address alone. */
  private readonly ours: NodeWorkerFile | undefined;
  private _compiledEntry: URL | false | undefined;
  private _bundledSourceEntry: URL | false | undefined;
  private readonly initializeByMessage: boolean;
  private _programCode: NodeWorkerCode | false | undefined;
  private sparePreparation: (() => DirectKernelPreparation | undefined) | undefined;
  // WHY: a spare waits for Kandelo's init message, so only the built-in
  // entry, which reads that message, takes spares. An unused spare is
  // unref'd: it must not keep the embedding Node process alive.
  private readonly spares = new SpareWorkerPool<Worker>(
    SPARE_WORKERS,
    (failed) => {
      const worker = this.constructWorker(NODE_WORKER_INIT_BY_MESSAGE);
      worker.unref();
      worker.once("error", failed);
      worker.once("exit", failed);
      postSparePreparation(worker, this.sparePreparation);
      return worker;
    },
    // A Node Worker can be terminated mid-start: it has no module requests to
    // cancel. terminate() resolves once the thread has stopped.
    (worker) => worker.terminate(),
  );

  constructor(
    entry: URL | NodeWorkerFile = "worker-entry",
    private readonly sourceOptions: { bundleSource?: boolean } = {},
  ) {
    avoidWasmCodeCollectorCrash();
    // WHY: arbitrary custom entries may read workerData directly and do not
    // understand the marker and the message. Only the built-in entry does.
    this.initializeByMessage = entry === "worker-entry";
    this.ours = typeof entry === "string" ? entry : undefined;
    this.entryUrl = typeof entry === "string" ? pathToFileURL(nodeWorkerSource(entry)) : entry;
  }

  /**
   * Try to find a compiled .js version of the entry file.
   * Checks: ../dist/<basename>.js (tsup output), then sibling .js.
   *
   * A compiled entry is used only if it embeds the current host source
   * fingerprint — the same rule the kernel worker follows in
   * owner/node/computer.ts. Without it, a source checkout silently ran a stale
   * dist/worker-entry.js for every process and thread Worker after any
   * host/src edit, so tests and debugging exercised old code. A stale bundle
   * falls through to the source-bundling path below.
   */
  private resolveCompiledEntry(): URL | null {
    if (this._compiledEntry !== undefined) {
      return this._compiledEntry || null;
    }
    if (this.entryUrl.protocol !== "file:") {
      this._compiledEntry = false;
      return null;
    }
    if (this.ours !== undefined) {
      const compiled = nodeWorkerCompiled(this.ours);
      this._compiledEntry = compiled !== null && pathToFileURL(compiled);
      return this._compiledEntry || null;
    }
    const href = this.entryUrl.href;
    const sourcePath = fileURLToPath(this.entryUrl);

    // Check tsup dist output: src/worker-entry.ts → dist/worker-entry.js
    const distUrl = new URL(href.replace(/\/src\/([^/]+)\.ts$/, "/dist/$1.js"));
    if (
      distUrl.href !== href &&
      compiledWorkerEntryIsCurrent(sourcePath, fileURLToPath(distUrl))
    ) {
      this._compiledEntry = distUrl;
      return distUrl;
    }

    // Check sibling .js file
    const jsUrl = new URL(href.replace(/\.ts$/, ".js"));
    if (
      jsUrl.href !== href &&
      compiledWorkerEntryIsCurrent(sourcePath, fileURLToPath(jsUrl))
    ) {
      this._compiledEntry = jsUrl;
      return jsUrl;
    }

    this._compiledEntry = false;
    return null;
  }

  /**
   * The built-in entry as CommonJS, with the code cache its Workers share
   * (shared/node/worker-code-cache.ts). `node:vm` can start CommonJS from cached
   * code, but not a module.
   */
  private resolveProgramCode(): NodeWorkerCode | null {
    if (this._programCode === undefined) {
      const entry = this.initializeByMessage && process.versions.bun === undefined
        ? this.resolveCompiledCommonJsEntry() ?? this.bundleSourceEntry("cjs")
        : null;
      this._programCode = entry === null ? false : {
        entry: fileURLToPath(entry),
        cache: createNodeWorkerCodeCache(NODE_WORKER_CODE_ROOM * statSync(entry).size),
      };
    }
    return this._programCode || null;
  }

  private resolveCompiledCommonJsEntry(): URL | null {
    const compiled = this.resolveCompiledEntry();
    if (compiled === null) return null;
    const commonJs = new URL(compiled.href.replace(/\.js$/, ".cjs"));
    return commonJs.href !== compiled.href
      && compiledWorkerEntryIsCurrent(fileURLToPath(this.entryUrl), fileURLToPath(commonJs))
      ? commonJs : null;
  }

  private initializeWorker(
    worker: Worker,
    initialization: ReturnType<typeof nodeWorkerInitialization>,
    transfer: Transferable[],
  ): WorkerHandle {
    if (initialization.transport === "message") {
      try {
        worker.postMessage(
          initialization.initialMessage,
          transfer as unknown as import("node:worker_threads").Transferable[],
        );
      } catch (error) {
        // The Worker exists by this point. Do not leave a realm waiting
        // forever for an init value that structured clone rejected.
        void worker.terminate();
        throw error;
      }
    }
    return new NodeWorkerHandle(worker);
  }

  /**
   * Source checkouts often run without host/dist/*.js. Avoid spawning a fresh
   * tsx loader for every guest process; a build can launch hundreds of short
   * lived workers and the per-worker loader path can stall under that churn.
   * Browser workers already pass through the browser build's bundling path;
   * this fallback is specific to Node.js running directly from source.
   */
  private resolveBundledSourceEntry(): URL | null {
    this._bundledSourceEntry ??= this.bundleSourceEntry("esm") ?? false;
    return this._bundledSourceEntry || null;
  }

  private bundleSourceEntry(format: "esm" | "cjs"): URL | null {
    if (
      this.entryUrl.protocol !== "file:" ||
      !this.entryUrl.pathname.endsWith(".ts")
    ) return null;
    const name = format === "esm" ? "worker-entry.mjs" : "worker-entry.cjs";

    try {
      const require = createRequire(currentModuleUrl());
      const esbuild = require("esbuild") as {
        buildSync: (options: Record<string, unknown>) => {
          outputFiles?: { path: string; contents: Uint8Array }[];
        };
      };
      const result = esbuild.buildSync({
        entryPoints: [fileURLToPath(this.entryUrl)],
        bundle: true,
        platform: "node",
        format,
        target: "es2022",
        // Nothing is written here. The name only anchors the source map's
        // relative paths, and it sits at the same depth under tmpdir() as
        // the directory the bundle is installed in below.
        outfile: join(tmpdir(), "kandelo-worker-entry", name),
        write: false,
        // WHY linked, not inline: every guest process Worker parses the
        // bundle. An inline map (about 3.5 MB of base64) stays in each
        // Worker's source string and cost about 14 MiB per process; a linked
        // map is read only when source maps are enabled and a stack is mapped.
        sourcemap: "linked",
        logLevel: "silent",
      });
      const outputs = result.outputFiles ?? [];
      const contents = outputs.find((file) => file.path.endsWith(name))?.contents;
      const map = outputs.find((file) => file.path.endsWith(`${name}.map`))?.contents;
      if (!contents || !map) throw new Error("esbuild produced no worker entry");
      // WHY a content-addressed path: every adapter (each kernel session,
      // test host and tool run) bundles the same source. A fresh temporary
      // directory per adapter was never removed, because a Worker may start
      // from the file at any point in the adapter's life and terminated
      // Worker threads skip exit handlers. Source checkouts collected
      // hundreds of 4 MB copies. Identical bundles now share one directory,
      // so a checkout leaves one copy per distinct source state, and nothing
      // a running host may still start a Worker from is ever deleted.
      const digest = createHash("sha256").update(contents).update(map).digest("hex").slice(0, 32);
      const outdir = join(tmpdir(), `kandelo-worker-entry-${digest}`);
      const outfile = join(outdir, name);
      // The path is predictable and the temporary directory may be shared
      // with other users, so never run a file found there on trust: reuse
      // it only when its bytes are exactly this bundle.
      mkdirSync(outdir, { recursive: true, mode: 0o700 });
      const owner = statSync(outdir);
      if (typeof process.getuid === "function"
          && (owner.uid !== process.getuid() || (owner.mode & 0o022) !== 0)) {
        // Someone else owns or can write this directory and could swap the
        // file after the check below. Use the tsx fallback instead.
        throw new Error("worker entry bundle directory is not private");
      }
      // The map first, so a Worker that starts from the bundle finds it.
      for (const [file, bytes] of [[`${outfile}.map`, map], [outfile, contents]] as const) {
        let installed = false;
        try {
          installed = Buffer.from(bytes).equals(readFileSync(file));
        } catch {
          // Missing or unreadable: install it below.
        }
        if (installed) continue;
        // Concurrent hosts may write the same bundle. Each writes its own
        // file and renames it into place, so no Worker reads a partial file
        // and every rename installs identical bytes.
        const partial = `${file}.${process.pid}.${Date.now()}.tmp`;
        try {
          writeFileSync(partial, bytes);
          renameSync(partial, file);
        } finally {
          rmSync(partial, { force: true });
        }
      }
      return pathToFileURL(outfile);
    } catch {
      // A failed build writes nothing, so falling back to tsx leaves no
      // abandoned output behind.
      return null;
    }
  }

  createWorker(workerData: unknown, transfer: Transferable[] = []): WorkerHandle {
    // The kernel Worker's adapter (SupervisedWorkerAdapter) carries the
    // test-only vfork start failure; this adapter runs in the supervisor.
    const initialization = nodeWorkerInitialization(
      workerData,
      this.initializeByMessage,
    );
    // A custom entry reads workerData, which this adapter starts without a
    // transfer list; only the built-in entry's init message carries one.
    if (transfer.length > 0 && initialization.transport !== "message") {
      throw new Error("a custom Worker entry cannot receive transferred objects");
    }
    const spare = initialization.transport === "message"
      ? this.spares.take()
      : undefined;
    spare?.ref();
    return this.initializeWorker(
      spare ?? this.constructWorker(initialization.workerDataValue),
      initialization,
      transfer,
    );
  }

  setSparePreparation(preparation: () => DirectKernelPreparation | undefined): void {
    this.sparePreparation = preparation;
  }

  /**
   * Terminate the spare Workers; resolves once each has stopped. Launched
   * Workers keep their own owners.
   */
  dispose(): Promise<void> {
    return this.spares.dispose();
  }

  private constructWorker(workerDataValue: unknown): Worker {
    const code = this.resolveProgramCode();
    if (code !== null) {
      return new Worker(
        NODE_WORKER_CODE_BOOTSTRAP,
        nodeWorkerOptions({ ...NODE_WORKER_INIT_BY_MESSAGE, code }, {
          ...SHARED_DESCRIPTORS,
          eval: true,
          execArgv: nodeCompiledWorkerExecArgv(),
        }),
      );
    }

    // Try the compiled JS entry first (much faster startup — avoids tsx
    // bootstrap which takes >500ms with 10+ concurrent workers).
    const compiledEntry =
      this.resolveCompiledEntry() ?? (this.sourceOptions.bundleSource === false
        ? null : this.resolveBundledSourceEntry());
    if (compiledEntry) {
      return new Worker(
        compiledEntry,
        nodeWorkerOptions(workerDataValue, {
          ...SHARED_DESCRIPTORS,
          execArgv: nodeCompiledWorkerExecArgv(),
        }),
      );
    }

    // Fallback: tsx eval bootstrap for running from TypeScript source.
    const require = createRequire(currentModuleUrl());
    const tsxApiPath = require.resolve("tsx/esm/api");
    const tsxApiUrl = pathToFileURL(tsxApiPath).href;
    const entryUrl = this.entryUrl.href;

    const bootstrap = [
      `import { register } from '${tsxApiUrl}';`,
      `register();`,
      `await import('${entryUrl}');`,
    ].join("\n");

    return new Worker(
      bootstrap,
      nodeWorkerOptions(workerDataValue, { ...SHARED_DESCRIPTORS, eval: true }),
    );
  }
}

export class NodeWorkerHandle implements WorkerHandle {
  constructor(private worker: Worker) {}

  postMessage(message: unknown, transfer?: Transferable[]): void {
    if (transfer) {
      // WHY: WorkerHandle exposes the browser transfer vocabulary so shared
      // callers use one host-neutral contract. Narrow it only at the Node
      // adapter boundary, where worker_threads validates the actual values.
      this.worker.postMessage(
        message,
        transfer as import("node:worker_threads").Transferable[],
      );
    } else {
      this.worker.postMessage(message);
    }
  }

  on(event: "message", handler: (msg: unknown) => void): void;
  on(event: "error", handler: (err: Error) => void): void;
  on(event: "exit", handler: (code: number) => void): void;
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  on(event: string, handler: (...args: any[]) => void): void {
    this.worker.on(event, handler);
  }

  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  off(event: string, handler: (...args: any[]) => void): void {
    this.worker.off(event, handler);
  }

  async terminate(): Promise<number> {
    return this.worker.terminate();
  }
}
