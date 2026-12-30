/**
 * The kernel's rewriter Worker on JavaScriptCore, and the kernel worker's
 * side of it (see `program/retirement-checks.ts`).
 *
 * [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP] A main program is rewritten
 * before it is compiled, while its launch waits: about 7 ms for a 2 MB
 * program and 143 ms for a 52 MB one. WHY a Worker: on the kernel worker that
 * time would stop every other process's system calls. It starts with the
 * kernel, so the first launch does not also wait for it to start.
 *
 * WHY TypeScript: this file only carries bytes between Workers.
 */
import { isSharedProgramBytes, type ProgramBytes } from "../shared/program-bytes";
import { reportMissingRetirementChecks, type RetirementChecksBase } from "../program/retirement-checks";

/** What the kernel worker sends the rewriter Worker. */
export type RetirementChecksRequest =
  | { readonly type: "init"; readonly rewriter: WebAssembly.Module }
  | {
      readonly type: "rewrite";
      readonly id: number;
      readonly program: SharedArrayBuffer;
      readonly base: RetirementChecksBase;
    };

/** What the rewriter Worker answers. */
export type RetirementChecksReply = { readonly id: number } & (
  | { readonly bytes: ArrayBuffer; readonly skippedFunctions: number }
  | { readonly bytes?: undefined; readonly error?: string }
);

/** The rewriter Worker as the kernel worker sees it. */
export interface RetirementChecksWorker {
  postMessage(message: RetirementChecksRequest): void;
  onMessage(received: (reply: RetirementChecksReply) => void): void;
  /** `failed` is called if the Worker errors. */
  onFailure(failed: (reason: string) => void): void;
  terminate(): void;
}

export class RetirementChecksService {
  readonly #create: () => RetirementChecksWorker;
  readonly #rewriter: WebAssembly.Module;
  #worker: RetirementChecksWorker | undefined;
  #next = 0;
  #ended = false;
  readonly #waiting = new Map<number, (reply: RetirementChecksReply) => void>();

  constructor(create: () => RetirementChecksWorker, rewriter: WebAssembly.Module) {
    this.#create = create;
    this.#rewriter = rewriter;
    this.#start();
  }

  #start(): RetirementChecksWorker {
    const worker = this.#create();
    worker.onMessage((reply) => {
      const settle = this.#waiting.get(reply.id);
      this.#waiting.delete(reply.id);
      settle?.(reply);
    });
    worker.onFailure((reason) => {
      if (this.#worker !== worker) return;
      this.#stop(`the rewriter Worker failed: ${reason}`);
    });
    worker.postMessage({ type: "init", rewriter: this.#rewriter });
    return this.#worker = worker;
  }

  #stop(reason: string): void {
    this.#worker?.terminate();
    this.#worker = undefined;
    const waiting = [...this.#waiting];
    this.#waiting.clear();
    for (const [id, settle] of waiting) settle({ id, error: reason });
  }

  /**
   * `program` with checks, or undefined if it is to be compiled as it is:
   * it needs none, or the rewriter could not add them, which is reported.
   * A shared library's checks import the channel's address (`base`), because
   * every thread of every program that uses it runs the same module.
   */
  async rewrite(
    program: ProgramBytes, base: RetirementChecksBase = "channel-global",
  ): Promise<ArrayBuffer | undefined> {
    if (this.#ended) return undefined;
    let shared: SharedArrayBuffer;
    if (isSharedProgramBytes(program)) {
      shared = program;
    } else {
      shared = new SharedArrayBuffer(program.byteLength);
      new Uint8Array(shared).set(new Uint8Array(program));
    }
    const worker = this.#worker ?? this.#start();
    const id = this.#next++;
    const reply = await new Promise<RetirementChecksReply>((resolve) => {
      this.#waiting.set(id, resolve);
      worker.postMessage({ type: "rewrite", id, program: shared, base });
    });
    const what = `a ${program.byteLength}-byte program`;
    if (reply.bytes === undefined) {
      if (reply.error !== undefined && !this.#ended) reportMissingRetirementChecks(what, reply.error);
      return undefined;
    }
    if (reply.skippedFunctions > 0) {
      reportMissingRetirementChecks(what, `${reply.skippedFunctions} functions are too large to add checks to`);
    }
    return reply.bytes;
  }

  /** Stop the Worker; programs still launching are compiled as they are. */
  terminate(): void {
    this.#ended = true;
    this.#stop("the kernel ended");
  }
}
