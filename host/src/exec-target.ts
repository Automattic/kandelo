import type { ProcessMetadataEntry } from "./process-metadata-entry";
import type { ProcessLayout, ProcessMemoryLimits } from "./process-layout";
import {
  CH_DATA_SIZE,
  MAX_REPORTABLE_TRANSFER_BYTES,
} from "./generated/abi";
import { retryKernelEntryResult } from "./kernel-entry-retry";
import { AnswerReader, joinPieces } from "./machine-request";
import { isSharedProgramBytes, releaseBytes, type ProgramBytes } from "./program-bytes";
import type { KernelExecContentIdentity } from "./wasm-module-cache";

const EAGAIN = 11;
const EFBIG = 27;
const EIO = 5;
const ENOENT = 2;
const ENOEXEC = 8;
const ENOMEM = 12;
const ETIMEDOUT = 110;

// An exec target the image only names (a lazy file, or a lazy-archive member)
// is resolved by the host on first read (`host_resolve_resource`), and the
// kernel answers EAGAIN until it has the bytes. It keeps what it has read, so
// the host only waits for the fetch to settle and asks again. Waiting a fixed
// timer instead added the rest of a timer period to every first exec of a lazy
// file. Only an EAGAIN with no fetch in flight falls back to this plain delay.
const EXEC_EAGAIN_RETRY_DELAY_MS = 10;
// Budget for EAGAIN while no deferred fetch is in flight. A fetch in flight is
// bounded by the kernel, which gives up on a silent source, so a clock here could only misjudge a slow but
// healthy fetch, such as one still preparing, as stuck.
const EXEC_EAGAIN_MAX_WAIT_MS = 30_000;

/** What an exec request's program gets, once the kernel found it. */
export interface ExecRequestArguments {
  /** For messages only. */
  readonly name: string;
  readonly argv: ProcessMetadataEntry[];
  readonly envp: ProcessMetadataEntry[];
}

export interface PreparedExecKernel {
  execRequestArguments(pid: number, request: number): ExecRequestArguments;
  /** Why the program cannot run, or "" when the errno says it all. */
  execRequestRefusal(pid: number, request: number): string;
  execTargetSize(ownerPid: number, target: number): bigint;
  /** Copy the bytes the kernel holds of a target it has read completely. */
  execTargetRead(
    ownerPid: number,
    target: number,
    offset: bigint,
    destination: Uint8Array,
  ): number;
  execTargetCancel(ownerPid: number, target: number): number;
  /** Where the kernel puts things in the program's memory, or a negated errno. */
  execTargetLayout(ownerPid: number, target: number, limits: ProcessMemoryLimits): ProcessLayout | number;
  /** Attest the exact fully observed bytes of a kernel-owned file version. */
  execTargetContentIdentity?(ownerPid: number, target: number): KernelExecContentIdentity | undefined;
  /** The next settlement of a deferred fetch in flight, or `null` when none
   *  is; see `CentralizedKernelWorker.deferredFetchSettled`. Optional: a
   *  kernel without a deferred pipe never returns EAGAIN for one. */
  deferredFetchSettled?(): Promise<void> | null;
}

export class PreparedExecTargetError extends Error {
  readonly errno: number;

  /** `saysWhy` if the message says more than the errno. */
  constructor(message: string, errno: number, readonly saysWhy = true) {
    super(message);
    this.name = "PreparedExecTargetError";
    this.errno = errno;
  }
}

/** What an embedder asked for cannot run. Its message is the whole answer. */
export class ProgramRefusedError extends Error {}

/**
 * The message a failed spawn reports. A missing program keeps the
 * `ENOENT: <path>` form that callers map to "file not found".
 */
export function spawnFailureMessage(error: unknown, programPath?: string): string {
  if (error instanceof ProgramRefusedError) return error.message;
  if (!(error instanceof PreparedExecTargetError)) return String(error);
  if (error.errno === ENOENT && programPath !== undefined && !error.saysWhy) {
    return `ENOENT: ${programPath} (errno ${ENOENT})`;
  }
  return `${error.name}: ${error.message} (errno ${error.errno})`;
}

/**
 * Listen to the answer to a request to run a program. `made` hears the number
 * of the process, before anything of the program runs. `over` hears that it is
 * about to, or why it cannot.
 */
export function ownerProgramAnswer(
  made: (pid: number) => void, over: (pid: number | undefined, refusal?: PreparedExecTargetError) => void,
): (pieces: Uint8Array[], end?: number) => void {
  const all: Uint8Array[] = [];
  let pid: number | undefined;
  return (pieces, end) => {
    all.push(...pieces);
    if (pid === undefined && all.length > 0) made(pid = new AnswerReader(joinPieces(all)).word());
    if (end === undefined) return;
    if (end === 0) return over(pid);
    const reason = pid === undefined ? "" : new TextDecoder().decode(joinPieces(all, 4));
    over(pid, reason === ""
      ? new PreparedExecTargetError("the kernel could not start the program", end, false)
      : new PreparedExecTargetError(`the program is not runnable: ${reason}`, end));
  };
}

function errnoFromNegativeResult(result: number | bigint): number {
  const errno = typeof result === "bigint" ? -result : -result;
  if (errno > 0 && errno <= 4095) return Number(errno);
  return EIO;
}

/** Wait until bytes that the kernel said are not here may have arrived.
 * `onTheWay` is false if nothing says that they are coming. */
export async function awaitContent(
  kernel: Pick<PreparedExecKernel, "deferredFetchSettled">,
): Promise<{ onTheWay: boolean }> {
  const inFlight = kernel.deferredFetchSettled?.() ?? null;
  await (inFlight ?? new Promise((resolve) => setTimeout(resolve, EXEC_EAGAIN_RETRY_DELAY_MS)));
  return { onTheWay: inFlight !== null };
}

/** Call `attempt` until the bytes it needs have arrived. */
async function untilArrived(kernel: PreparedExecKernel, attempt: () => number): Promise<number> {
  let idleMs = 0;
  for (;;) {
    const result = await retryKernelEntryResult(attempt);
    if (result !== -EAGAIN) return result;
    if (idleMs >= EXEC_EAGAIN_MAX_WAIT_MS) return -ETIMEDOUT;
    const started = performance.now();
    const { onTheWay } = await awaitContent(kernel);
    if (!onTheWay) idleMs += performance.now() - started;
  }
}

/** Copy a target the kernel has read out of kernel memory. */
export async function copyPreparedExecTarget(
  kernel: PreparedExecKernel,
  ownerPid: number,
  target: number,
): Promise<Uint8Array<ArrayBuffer>> {
  return await retryKernelEntryResult(() => {
    const size = kernel.execTargetSize(ownerPid, target);
    if (size < 0n) {
      throw new PreparedExecTargetError(
        "prepared exec target size failed",
        errnoFromNegativeResult(size),
      );
    }
    if (size > BigInt(MAX_REPORTABLE_TRANSFER_BYTES)) {
      throw new PreparedExecTargetError(
        "prepared exec target exceeds the program-size limit",
        EFBIG,
      );
    }
    let output: Uint8Array<ArrayBuffer>;
    try {
      output = new Uint8Array(Number(size));
    } catch (cause) {
      throw new PreparedExecTargetError(
        cause instanceof Error
          ? `unable to allocate prepared exec target: ${cause.message}`
          : "unable to allocate prepared exec target",
        ENOMEM,
      );
    }
    for (let offset = 0; offset < output.byteLength;) {
      const destination = output.subarray(offset, offset + CH_DATA_SIZE);
      const read = kernel.execTargetRead(ownerPid, target, BigInt(offset), destination);
      if (!Number.isSafeInteger(read) || read <= 0 || read > destination.byteLength) {
        throw new PreparedExecTargetError(
          "prepared exec target read failed",
          read < 0 ? errnoFromNegativeResult(read) : EIO,
        );
      }
      offset += read;
    }
    return output;
  });
}

/**
 * Retain, read and bind the SDK-prepared group image, the installed variant
 * of a grouped program's exact source bytes. `resolveImage` finds it. `null`
 * when the image carries no variant for this source; the exec then proceeds
 * with the source alone. Otherwise the image bytes the kernel bound, which
 * commit revalidates. The image token is this function's own and is
 * cancelled exactly once before it returns; the caller's exec target stays
 * the caller's.
 */
export async function prepareSdkGroupImage(
  kernel: PreparedExecKernel,
  ownerPid: number,
  resolveImage: () => number,
  bindImage: (image: number) => number,
): Promise<Uint8Array<ArrayBuffer> | null> {
  const image = await untilArrived(kernel, resolveImage);
  if (image === -ENOENT) return null;
  if (image <= 0) {
    throw new PreparedExecTargetError("Cannot retain SDK program variant", image < 0 ? -image : EIO);
  }
  try {
    const observedImage = await copyPreparedExecTarget(kernel, ownerPid, image);
    const result = await retryKernelEntryResult(() => bindImage(image));
    if (result < 0) throw new PreparedExecTargetError("Kernel refused SDK group image binding", -result);
    // Binding verified this observation against the retained executable
    // and installed the image as the target's snapshot.
    return observedImage;
  } finally {
    const cancelled = await retryKernelEntryResult(() => kernel.execTargetCancel(ownerPid, image));
    if (cancelled < 0) throw new PreparedExecTargetError("Cannot release SDK image target", -cancelled);
  }
}

/** A program that the kernel found, ready to run. */
export interface PreparedProgram {
  readonly diagnosticPath: string;
  readonly argv: ProcessMetadataEntry[];
  readonly envp: ProcessMetadataEntry[];
  /** The kernel-admitted image, shared by every Worker that runs it. */
  readonly targetBytes: SharedArrayBuffer;
  readonly targetModule: WebAssembly.Module;
  /** The memory to make for an ordinary image. */
  readonly layout?: ProcessLayout;
}

/** A program whose bytes the embedder gave. */
export interface SuppliedProgram {
  readonly targetBytes: SharedArrayBuffer;
  readonly targetModule: WebAssembly.Module;
}

export interface ProgramPreparation {
  readonly kernel: PreparedExecKernel;
  readonly pid: number;
  /** The kernel's request for the program. */
  readonly request: number;
  readonly limits: ProcessMemoryLimits;
  /** The program, if it need not be copied out of the kernel. */
  readonly supplied?: SuppliedProgram;
  /** Compile, or reuse the module already compiled for, exactly these bytes. */
  readonly compileModule: CompileWasmModule;
  /** Have the libraries the target was linked against compiled for its launch. */
  readonly prepareLibraries: (module: WebAssembly.Module, grouped: boolean) => Promise<void>;
  /** The one shared copy of the compiled image for every Worker that runs
   * it, after `compileModule` identified these bytes. */
  readonly shareProgramImage: (bytes: ProgramBytes) => SharedArrayBuffer;
  /** That shared copy, if an earlier launch of the same content made one that
   * is still in use. The bytes then need not be copied out of the kernel. */
  readonly sharedImageOf: (
    identity: KernelExecContentIdentity, byteLength: number,
  ) => SharedArrayBuffer | undefined;
}

export type CompileWasmModule = (
  bytes: ProgramBytes,
  identity?: KernelExecContentIdentity,
) => Promise<WebAssembly.Module>;

/** Compile what `target` holds, and read what its program gets. */
export async function prepareProgram(
  options: ProgramPreparation, target: number, grouped: boolean,
): Promise<PreparedProgram> {
  const { kernel, pid } = options;
  const { name, argv, envp } = await retryKernelEntryResult(() => kernel.execRequestArguments(pid, options.request));
  let layout: ProcessLayout | undefined;
  if (!grouped) {
    const answer = await retryKernelEntryResult(() => kernel.execTargetLayout(pid, target, options.limits));
    if (typeof answer === "number") {
      throw new PreparedExecTargetError("the program does not fit in a process", errnoFromNegativeResult(answer));
    }
    layout = answer;
  }
  if (options.supplied && !grouped) {
    await options.prepareLibraries(options.supplied.targetModule, grouped);
    return { diagnosticPath: name, argv, envp, ...options.supplied, layout };
  }
  // The kernel can attest their verified archive extent or identify a file
  // version it has seen before.
  const identity = await retryKernelEntryResult(() => kernel.execTargetContentIdentity?.(pid, target));
  let shared: SharedArrayBuffer | undefined;
  if (identity !== undefined) {
    const size = await retryKernelEntryResult(() => kernel.execTargetSize(pid, target));
    shared = options.sharedImageOf(identity, Number(size));
  }
  const programBytes = shared ?? (await copyPreparedExecTarget(kernel, pid, target)).buffer;
  let targetModule: WebAssembly.Module;
  try {
    targetModule = await options.compileModule(programBytes, identity);
  } catch (cause) {
    if (!(cause instanceof WebAssembly.CompileError)) throw cause;
    throw new PreparedExecTargetError("prepared exec target failed WebAssembly compilation", ENOEXEC);
  }
  await options.prepareLibraries(targetModule, grouped);
  const targetBytes = options.shareProgramImage(programBytes);
  // Every reader uses the shared image from here on.
  if (!isSharedProgramBytes(programBytes)) releaseBytes(programBytes);
  return {
    diagnosticPath: name, argv, envp, targetBytes, targetModule,
    ...(layout ? { layout } : {}),
  };
}
