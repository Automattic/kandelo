/**
 * Adding retirement checks to the programs a JavaScriptCore host loads.
 *
 * [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP] WebKit's
 * `Worker.terminate()` does not stop a running Wasm loop, so a killed thread
 * that makes no system call has to leave Wasm by itself. The rewriter
 * (crates/retirement-checks, run as Wasm) makes it: the rewritten program
 * reads its thread's retirement word at every loop header, in recursion and
 * around its own atomic waits, and traps once the kernel has cleared it
 * (`kernel_channel_retire`). The Worker then
 * drains and ends as any other does (docs/in-thread-kernel.md, "Ending
 * Workers on JavaScriptCore"). Now and then a check also waits for no time at
 * all: there the engine itself ends a Worker whose page was reloaded, when no
 * kernel is left to clear the word. A program in a memory group has safe
 * points of its own and only gets these waits.
 *
 * Main programs are rewritten once, by the kernel's rewriter Worker
 * (`kernel/retirement-checks-service.ts`), and find their channel through
 * `env.__channel_base`. A process Worker rewrites what it compiles itself,
 * its side modules above all, for its own channel address. Generated fork
 * resume code is rewritten where it is generated, and imports the address. So
 * does a library that other Workers will run too (`kernel/shared-libraries.ts`).
 *
 * WHY TypeScript: this file moves bytes in and out of the Rust rewriter and
 * calls the engine's compiler.
 */
import {
  RETIREMENT_CHECKS_BASE_ADDRESS,
  RETIREMENT_CHECKS_BASE_CHANNEL_GLOBAL,
  RETIREMENT_CHECKS_BASE_GROUPED,
  RETIREMENT_CHECKS_BASE_IMPORT,
  RETIREMENT_CHECKS_BASE_MEMORY64,
  RETIREMENT_CHECKS_INITIAL_PAGES,
  RETIREMENT_CHECKS_MAX_PAGES,
  RETIREMENT_CHECKS_PLAN_NO_CHANNEL_BASE,
  RETIREMENT_CHECKS_PLAN_REWRITE,
  RETIREMENT_CHECKS_VERSION,
  RETIREMENT_IMPORT_CHANNEL,
  RETIREMENT_IMPORT_MEMORY,
  RETIREMENT_IMPORT_MODULE,
} from "../generated/abi.ts";

/**
 * Where a module's checks find the channel: in its `env.__channel_base`, in
 * an import the rewriter adds, or at an address. `wide` says the process
 * memory is memory64. `grouped` code has no channel word; a module that names
 * its memory group is treated so whatever is asked for.
 */
export type RetirementChecksBase =
  | "channel-global"
  | "grouped"
  | { readonly wide: boolean; readonly channelOffset?: number };

export type RetirementChecksResult =
  | { readonly bytes: Uint8Array<ArrayBuffer>; readonly skippedFunctions: number }
  /** The module is to be used as it is. */
  | { readonly bytes?: undefined; readonly needsChannelAddress: boolean };

interface RewriterExports {
  rc_version(): number;
  rc_plan(length: number, base: number, low: number, high: number): number;
  rc_output_length(): number;
  rc_skipped(): number;
  rc_emit(): number;
  rc_error(): number;
  rc_error_length(): number;
}

interface Instance {
  readonly exports: RewriterExports;
  readonly memory: WebAssembly.Memory;
  readonly maximumPages: number;
}

/** An instance whose memory grew past this is not kept. */
const KEPT_MEMORY_BYTES = 8 * 1024 * 1024;

/**
 * The rewriter memory's ceiling for a program of `length` bytes, in 64 KiB
 * pages. JavaScriptCore charges declared ceilings, so a process Worker that
 * loads a small side module does not declare the most a rewrite can use. The
 * lists the rewriter keeps take at most about 15 bytes per program byte (a
 * program of empty functions), and the rest holds its windows. Real programs
 * need far less: 17 MiB for a 52 MB clang. A program that needs more than
 * the whole ceiling runs without checks, which is reported.
 */
export function retirementChecksMaxPages(length: number): number {
  return Math.min(RETIREMENT_CHECKS_MAX_PAGES, Math.ceil((8 * 1024 * 1024 + 16 * length) / 65536));
}

export class RetirementChecksRewriter {
  readonly #module: WebAssembly.Module;
  #instance: Instance | undefined;
  #input: Uint8Array = new Uint8Array(0);
  #output: Uint8Array<ArrayBuffer> = new Uint8Array(0);
  #written = 0;

  constructor(module: WebAssembly.Module) {
    this.#module = module;
  }

  #start(maximumPages: number): Instance {
    const memory = new WebAssembly.Memory({
      initial: RETIREMENT_CHECKS_INITIAL_PAGES,
      maximum: maximumPages,
    });
    const instance = new WebAssembly.Instance(this.#module, {
      env: {
        memory,
        rc_read: (offset: number, length: number, destination: number): number => {
          offset >>>= 0;
          length >>>= 0;
          if (offset + length > this.#input.byteLength) return 1;
          new Uint8Array(memory.buffer, destination >>> 0, length)
            .set(this.#input.subarray(offset, offset + length));
          return 0;
        },
        rc_write: (source: number, length: number): number => {
          length >>>= 0;
          if (this.#written + length > this.#output.byteLength) return 1;
          this.#output.set(new Uint8Array(memory.buffer, source >>> 0, length), this.#written);
          this.#written += length;
          return 0;
        },
      },
    });
    const exports = instance.exports as unknown as RewriterExports;
    if (exports.rc_version() !== RETIREMENT_CHECKS_VERSION) {
      throw new Error(
        `retirement checks interface ${exports.rc_version()} is not ${RETIREMENT_CHECKS_VERSION}`,
      );
    }
    return { exports, memory, maximumPages };
  }

  /** Rewrite `program`, which may lie in shared memory and is not changed. */
  rewrite(program: Uint8Array, base: RetirementChecksBase): RetirementChecksResult {
    const pages = retirementChecksMaxPages(program.byteLength);
    if (this.#instance === undefined || this.#instance.maximumPages < pages) {
      this.#instance = this.#start(pages);
    }
    const { exports, memory } = this.#instance;
    let keep = false;
    this.#input = program;
    try {
      const [kind, address] = base === "channel-global"
        ? [RETIREMENT_CHECKS_BASE_CHANNEL_GLOBAL, 0]
        : base === "grouped" ? [RETIREMENT_CHECKS_BASE_GROUPED, 0] : [
            (base.channelOffset === undefined ? RETIREMENT_CHECKS_BASE_IMPORT : RETIREMENT_CHECKS_BASE_ADDRESS)
              + (base.wide ? RETIREMENT_CHECKS_BASE_MEMORY64 : 0),
            base.channelOffset ?? 0,
          ];
      const failed = (): Error => new Error(new TextDecoder().decode(
        new Uint8Array(memory.buffer, exports.rc_error() >>> 0, exports.rc_error_length()).slice(),
      ));
      const plan = exports.rc_plan(
        program.byteLength, kind, address >>> 0, Math.floor(address / 0x1_0000_0000),
      );
      if (plan < 0) throw failed();
      if (plan !== RETIREMENT_CHECKS_PLAN_REWRITE) {
        keep = true;
        return { needsChannelAddress: plan === RETIREMENT_CHECKS_PLAN_NO_CHANNEL_BASE };
      }
      const skippedFunctions = exports.rc_skipped();
      this.#output = new Uint8Array(exports.rc_output_length() >>> 0);
      this.#written = 0;
      if (exports.rc_emit() !== 0) throw failed();
      if (this.#written !== this.#output.byteLength) {
        throw new Error("the rewritten program has the wrong length");
      }
      keep = memory.buffer.byteLength <= KEPT_MEMORY_BYTES;
      return { bytes: this.#output, skippedFunctions };
    } finally {
      this.#input = this.#output = new Uint8Array(0);
      if (!keep) this.#instance = undefined;
    }
  }
}

/**
 * Report that a module runs without some of its checks. It still runs
 * correctly: only killing it while it computes would leave its Worker
 * running.
 */
export function reportMissingRetirementChecks(what: string, why: unknown): void {
  console.warn(
    `[retirement-checks] ${what} runs without retirement checks; if it is killed while it computes, `
    + `its Worker runs until the computer ends: ${why instanceof Error ? why.message : String(why)}`,
  );
}

/**
 * What rewritten side modules and fork resume code may import besides what
 * they were built with: this thread's channel and the process memory. Empty
 * on an engine that needs no checks, whose modules never import them.
 */
export function retirementImports(): Record<string, Record<string, WebAssembly.ImportValue>> {
  if (current === undefined || current.base === "grouped") return {};
  const { base: { channelOffset, wide }, memory } = current;
  return {
    [RETIREMENT_IMPORT_MODULE]: {
      [RETIREMENT_IMPORT_CHANNEL]: wide
        ? new WebAssembly.Global({ value: "i64" }, BigInt(channelOffset))
        : new WebAssembly.Global({ value: "i32" }, channelOffset),
      [RETIREMENT_IMPORT_MEMORY]: memory,
    },
  };
}

/** What checks to add to generated fork resume code. */
export type ResumeCodeChecks = "grouped" | { readonly wide: boolean };

/**
 * What to add to fork resume code generated for this Worker: checks that
 * import {@link retirementImports}, or none. The requesting Worker says so,
 * because it is the one that supplies the imports.
 */
export function resumeCodeChecks(): ResumeCodeChecks | undefined {
  return current && (current.base === "grouped" ? "grouped" : { wide: current.base.wide });
}

/** The process or pthread this Worker runs, when its host adds checks. */
let current: {
  readonly rewriter: RetirementChecksRewriter;
  readonly base: "grouped" | { readonly channelOffset: number; readonly wide: boolean };
  readonly memory: WebAssembly.Memory;
} | undefined;

/**
 * Set how this Worker compiles guest code. Called once per activation, with
 * the init message's rewriter, or undefined on an engine that needs none.
 */
export function useRetirementChecks(
  module: WebAssembly.Module | undefined,
  channelOffset: number,
  ptrWidth: 4 | 8,
  memory: WebAssembly.Memory,
  grouped = false,
): void {
  current = module && {
    rewriter: new RetirementChecksRewriter(module), memory,
    base: grouped ? "grouped" : { channelOffset, wide: ptrWidth === 8 },
  };
}

/** Whether this Worker adds checks to the guest code it compiles. */
export function addsRetirementChecks(): boolean {
  return current !== undefined;
}

/**
 * Compile guest code in the Worker that runs it. The checks name this
 * thread's channel, so the module must not be sent to another Worker, unless
 * it is `shared`. Then every instance imports its channel
 * ({@link retirementImports}).
 */
export function compileGuestModule(
  bytes: Uint8Array<ArrayBuffer>, what: string, shared = false,
): WebAssembly.Module {
  if (current === undefined) return new WebAssembly.Module(bytes);
  let checked: Uint8Array<ArrayBuffer> | undefined;
  try {
    const { base } = current;
    const result = current.rewriter.rewrite(bytes, shared && base !== "grouped" ? { wide: base.wide } : base);
    checked = result.bytes;
    if (result.bytes && result.skippedFunctions > 0) {
      reportMissingRetirementChecks(what, `${result.skippedFunctions} functions are too large to add checks to`);
    }
  } catch (error) {
    // Let the engine judge the module: its error is the one to report.
    const module = new WebAssembly.Module(bytes);
    reportMissingRetirementChecks(what, error);
    return module;
  }
  return new WebAssembly.Module(checked ?? bytes);
}
