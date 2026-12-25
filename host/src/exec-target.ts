import type { ProcessMetadataEntry } from "./process-metadata-entry";
import type { ProcessMemoryLayout } from "./process-memory";
import { describeWasmArtifactPolicyFailures } from "./constants";
import {
  CH_DATA_SIZE,
  MAX_REPORTABLE_TRANSFER_BYTES,
} from "./generated/abi";
import { waitForDeferredFetch } from "./vfs/rootfs-lazy-archives";
import { KernelReentrantEntryError } from "./kernel-entry-gate";
import { retryKernelEntryResult } from "./kernel-entry-retry";
import { privateProgramBytes, type ProgramBytes } from "./program-bytes";
import type { KernelExecContentIdentity } from "./wasm-module-cache";

const EAGAIN = 11;
const EFBIG = 27;
const EIO = 5;
const ENOENT = 2;
const ENOEXEC = 8;
const ENOMEM = 12;
const EOVERFLOW = 75;
const ETIMEDOUT = 110;

// An exec target the image only names (a lazy file, or a lazy-archive member)
// is resolved by the host on first read (`host_resolve_resource`), and the
// kernel answers EAGAIN until it has the bytes. It keeps what it has read, so
// the host only waits for the fetch to settle and asks again. Waiting a fixed
// timer instead added the rest of a timer period to every first exec of a lazy
// file. Only an EAGAIN with no fetch in flight falls back to this plain delay.
const EXEC_EAGAIN_RETRY_DELAY_MS = 10;
// Budget for EAGAIN while no deferred fetch is in flight. A fetch in flight is
// bounded by the transport's own deadlines (`withLazyResponse` in
// `vfs/lazy-fetch-bytes.ts`), so a clock here could only misjudge a slow but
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
  /** Find and read the program a request asks for: its target, or a negated
   * errno. `-EAGAIN` means that bytes are still arriving. */
  execRequestResolve(pid: number, request: number): number;
  execRequestArguments(pid: number, request: number): ExecRequestArguments;
  /** Why the program cannot run, or "" when the errno says it all. */
  execRequestRefusal(pid: number, request: number): string;
  execRequestEnd(pid: number, request: number): number;
  execTargetSize(ownerPid: number, target: number): bigint;
  /** Copy the bytes the kernel holds of a target it has read completely. */
  execTargetRead(
    ownerPid: number,
    target: number,
    offset: bigint,
    destination: Uint8Array,
  ): number;
  execTargetCancel(ownerPid: number, target: number): number;
  /** Attest the exact fully observed bytes of a kernel-owned file version. */
  execTargetContentIdentity?(ownerPid: number, target: number): KernelExecContentIdentity | undefined;
  /** The storage compaction the kernel waits for, which gives an errno, or
   * `null` when it waits for none. */
  storageCompaction?(): Promise<number> | null;
  /** The next settlement of a deferred fetch in flight, or `null` when none
   *  is; see `CentralizedKernelWorker.deferredFetchSettled`. Optional: a
   *  kernel without a deferred pipe never returns EAGAIN for one. */
  deferredFetchSettled?(): Promise<void> | null;
}

export class PreparedExecTargetError extends Error {
  readonly errno: number;

  constructor(message: string, errno: number) {
    super(message);
    this.name = "PreparedExecTargetError";
    this.errno = errno;
  }
}

/**
 * The message a failed spawn reports. A missing program keeps the
 * `ENOENT: <path>` form that callers map to "file not found".
 */
export function spawnFailureMessage(error: unknown, programPath?: string): string {
  if (!(error instanceof PreparedExecTargetError)) return String(error);
  if (error.errno === ENOENT && programPath !== undefined) {
    return `ENOENT: ${programPath} (errno ${ENOENT})`;
  }
  return `${error.name}: ${error.message} (errno ${error.errno})`;
}

function targetError(cause: unknown, fallback: string): PreparedExecTargetError {
  if (cause instanceof PreparedExecTargetError) return cause;
  return new PreparedExecTargetError(
    cause instanceof Error ? `${fallback}: ${cause.message}` : fallback,
    EIO,
  );
}

function errnoFromNegativeResult(result: number | bigint): number {
  const errno = typeof result === "bigint" ? -result : -result;
  if (errno > 0 && errno <= 4095) return Number(errno);
  return EIO;
}

/** Give up a target before its commit. Only pre-entry contention is retried:
 * a cancellation the kernel ran has consumed the token, whatever it says. */
async function cancelPreparedTarget(
  kernel: PreparedExecKernel,
  ownerPid: number,
  target: number,
): Promise<void> {
  try {
    await retryKernelEntryResult(() => kernel.execTargetCancel(ownerPid, target));
  } catch {
    // The caller reports what failed before. The kernel entry/fatal boundary
    // owns any exception raised while trying to release its retained target.
  }
}

/** Call `attempt` until the bytes it needs have arrived. */
async function untilArrived(kernel: PreparedExecKernel, attempt: () => number): Promise<number> {
  let idleMs = 0;
  for (;;) {
    const result = await retryKernelEntryResult(attempt);
    if (result !== -EAGAIN) return result;
    const compactionErrno = await retryKernelEntryResult(() => kernel.storageCompaction?.() ?? null);
    if (compactionErrno !== null) {
      if (compactionErrno !== 0) return -compactionErrno;
      continue;
    }
    const inFlight = kernel.deferredFetchSettled?.() ?? null;
    if (inFlight !== null) {
      await inFlight;
      continue;
    }
    if (idleMs >= EXEC_EAGAIN_MAX_WAIT_MS) return -ETIMEDOUT;
    const started = performance.now();
    await waitForDeferredFetch(null, EXEC_EAGAIN_RETRY_DELAY_MS);
    idleMs += performance.now() - started;
  }
}

/** Have the kernel find the program `request` asks for. A request that finds
 * none has ended when this throws. */
export async function resolveExecRequest(
  kernel: PreparedExecKernel,
  pid: number,
  request: number,
): Promise<number> {
  const target = await untilArrived(kernel, () => kernel.execRequestResolve(pid, request));
  if (target > 0) return target;
  let refusal = "";
  try {
    refusal = await retryKernelEntryResult(() => kernel.execRequestRefusal(pid, request));
    await retryKernelEntryResult(() => kernel.execRequestEnd(pid, request));
  } catch {
    // The errno is what the caller acts on. The kernel entry boundary owns
    // any failure of these two calls.
  }
  throw new PreparedExecTargetError(
    refusal === ""
      ? "the kernel could not prepare the exec target"
      : `prepared exec target is not runnable: ${refusal}`,
    errnoFromNegativeResult(target),
  );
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

/** Copied layout only. KernelWorker's private association supplies authority;
 * a matching object shape cannot select or attach a memory backend. */
export interface GroupedExecReservation {
  readonly kind: "memory-group-exec";
  readonly layout: Readonly<ProcessMemoryLayout>;
}

export interface PreparedExecBackend {
  readonly reservation: GroupedExecReservation;
  readonly supportedProgramExtensions: ReadonlySet<string>;
  readonly rollback: (outcome: "uncommitted" | "rejected" | "uncertain") => void | Promise<void>;
  /** Synchronous publication before startAfterCommit, without yielding. */
  readonly committed: () => void;
}

export interface PreparedExecLaunchRequest {
  readonly pid: number;
  diagnosticPath: string;
  readonly argv: ProcessMetadataEntry[];
  readonly envp: ProcessMetadataEntry[];
  /** The kernel-admitted image, shared by every Worker that runs it. */
  readonly targetBytes: SharedArrayBuffer;
  readonly targetModule: WebAssembly.Module;
  readonly groupedExec?: GroupedExecReservation;
  /** The memory group the kernel decided this image runs in, or undefined
   * for an ordinary image. It selects a launch path and grants nothing: the
   * kernel admits an image only to the group it decided for it. */
  readonly memoryGroup?: number;
}

/** Host work that becomes legal only after the shared launcher commits. */
export interface PreparedExecLaunchPlan {
  /** Release replacement resources when the kernel rejects the commit. */
  readonly onCommitFailure: (result?: number) => void | Promise<void>;
  /** Retire the old image and start the replacement without another commit. */
  readonly startAfterCommit: () => Promise<number>;
}

export type ExecLaunchCallback = (
  request: PreparedExecLaunchRequest,
) => Promise<number | PreparedExecLaunchPlan>;

export interface PreparedExecLaunchOptions {
  readonly kernel: PreparedExecKernel;
  readonly pid: number;
  /** The kernel's request for the program to launch. The launch ends it. */
  readonly request: number;
  readonly commitTarget: (
    target: number,
    expectedSize: number,
    markTargetConsumed: () => void,
  ) => number;
  /** Compile, or reuse the module already compiled for, exactly these bytes. */
  readonly compileModule: CompileWasmModule;
  /** Have the libraries the target was linked against compiled for its launch. */
  readonly prepareLibraries?: (
    module: WebAssembly.Module, bytes: ProgramBytes, grouped: boolean,
  ) => Promise<void>;
  /** Whether bytes of this identity already passed the ordinary artifact
   * policy in this kernel. Omitted, every launch checks them. */
  readonly passedArtifactPolicy?: (bytes: ProgramBytes, identity: KernelExecContentIdentity) => boolean;
  /** The one shared copy of the compiled image for every Worker that runs
   * it, after `compileModule` identified these bytes. */
  readonly shareProgramImage: (bytes: ProgramBytes) => SharedArrayBuffer;
  /** That shared copy, if an earlier launch of the same content made one that
   * is still in use. The bytes then need not be copied out of the kernel. */
  readonly sharedImageOf?: (
    identity: KernelExecContentIdentity, byteLength: number,
  ) => SharedArrayBuffer | undefined;
  /** Only the shared launcher sees the retained token. Backend preparation
   * returns an opaque context, never commit/target authority to callbacks. */
  readonly prepareBackend?: (target: number) => PreparedExecBackend | Promise<PreparedExecBackend>;
  /** Bind a descriptor-backed SDK implementation before final admission.
   * Return the exact bytes the kernel bound, or null when no variant exists. */
  readonly prepareImage?: (target: number, bytes: ArrayBuffer) => Promise<Uint8Array<ArrayBuffer> | null>;
  /** The extension set a grouped image may import. It applies only when the
   * kernel decides the image runs in a group. */
  readonly groupedProgramExtensions?: ReadonlySet<string>;
  /** Ask the kernel which backend the retained target runs on: 0 for
   * ordinary, a group id, or a negated errno. Omitted where no memory group
   * can apply. */
  readonly decideBackend?: (target: number) => number;
}

export type CompileWasmModule = (
  bytes: ProgramBytes,
  identity?: KernelExecContentIdentity,
) => Promise<WebAssembly.Module>;

export async function launchPreparedExecTarget(
  options: PreparedExecLaunchOptions,
  callback: ExecLaunchCallback,
): Promise<number> {
  // Every kernel call here rejects a busy gate without running. The launch has
  // yielded, so another process's entry may hold the gate; that contention is
  // waited out on a later turn rather than reported as an exec failure.
  const { kernel, pid } = options;
  let target = await resolveExecRequest(kernel, pid, options.request);
  let targetLive = true;
  let backend: PreparedExecBackend | undefined;
  let backendSettled = false;
  const rollbackBackend = async (outcome: "uncommitted" | "rejected" | "uncertain"): Promise<void> => {
    if (!backend || backendSettled) return;
    backendSettled = true;
    await backend.rollback(outcome);
  };
  try {
    const launch = await retryKernelEntryResult(() => kernel.execRequestArguments(pid, options.request));
    let targetBytes: ProgramBytes | undefined;
    if (options.prepareImage) {
      const source = (await copyPreparedExecTarget(kernel, pid, target)).buffer;
      const boundImage = await options.prepareImage(target, source);
      targetBytes = source;
      if (boundImage) {
        targetBytes = boundImage.buffer;
        // The kernel judges the bytes it will run, which are now the image's.
        targetLive = false;
        target = await resolveExecRequest(kernel, pid, options.request);
        targetLive = true;
      }
    }
    // The kernel decides the backend from the exact bytes it admitted: a
    // group the process asked for, a group it inherits and has a build for,
    // or ordinary. The host only follows the answer.
    let memoryGroup = 0;
    if (options.decideBackend) {
      memoryGroup = await retryKernelEntryResult(() => options.decideBackend!(target));
      if (memoryGroup < 0) {
        throw new PreparedExecTargetError(
          "the kernel refused this program for its memory group",
          errnoFromNegativeResult(memoryGroup),
        );
      }
    }
    const grouped = memoryGroup > 0 || (!options.decideBackend && options.prepareBackend !== undefined);
    if (options.prepareBackend && grouped) {
      backend = await retryKernelEntryResult(() => options.prepareBackend!(target));
    }
    // All admission checks run on these bytes. The kernel can attest their
    // verified archive extent or identify a file version it has seen before.
    const identity = await retryKernelEntryResult(() => kernel.execTargetContentIdentity?.(pid, target));
    if (targetBytes === undefined && identity !== undefined && options.sharedImageOf) {
      const size = await retryKernelEntryResult(() => kernel.execTargetSize(pid, target));
      targetBytes = options.sharedImageOf(identity, Number(size));
    }
    const programBytes = targetBytes ?? (await copyPreparedExecTarget(kernel, pid, target)).buffer;
    // The kernel judged these exact bytes; the host adds only the fork
    // contract, which the kernel cannot judge until the fork work lands. It
    // need not read bytes that passed the same check in an earlier launch.
    const refusal = !backend && memoryGroup === 0 && identity !== undefined
        && options.passedArtifactPolicy?.(programBytes, identity) === true
      ? ""
      : describeWasmArtifactPolicyFailures(privateProgramBytes(programBytes), {
          supportedProgramExtensions: backend?.supportedProgramExtensions
            ?? (memoryGroup > 0 ? options.groupedProgramExtensions : undefined),
        }).join("; ");
    if (refusal !== "") {
      throw new PreparedExecTargetError(
        `prepared exec target is not runnable: ${refusal}`,
        ENOEXEC,
      );
    }

    let targetModule: WebAssembly.Module;
    try {
      targetModule = await options.compileModule(programBytes, identity);
    } catch (cause) {
      if (cause instanceof WebAssembly.CompileError) {
        throw new PreparedExecTargetError(
          "prepared exec target failed WebAssembly compilation",
          ENOEXEC,
        );
      }
      throw cause;
    }

    await options.prepareLibraries?.(targetModule, programBytes, grouped);

    const request: PreparedExecLaunchRequest = {
      pid,
      diagnosticPath: launch.name,
      argv: launch.argv,
      envp: launch.envp,
      targetBytes: options.shareProgramImage(programBytes),
      targetModule,
      ...(backend ? { groupedExec: backend.reservation } : {}),
      ...(memoryGroup > 0 ? { memoryGroup } : {}),
    };
    const decision = await callback(request);
    if (typeof decision === "number") {
      await rollbackBackend("uncommitted");
      targetLive = false;
      await retryKernelEntryResult(() => kernel.execTargetCancel(pid, target));
      return decision < 0 ? decision : -EIO;
    }

    // The opaque token never entered the async callback. The shared launcher
    // alone owns this no-yield commit edge and invokes the postcommit action
    // immediately after Rust consumes the token.
    let commitResult: number;
    for (;;) {
      try {
        commitResult = options.commitTarget(
          target,
          programBytes.byteLength,
          () => {
            // The production wrapper calls this immediately before the raw
            // commit/cancel export. A throw before that edge leaves the token
            // cancellable; a host-import throw after it has uncertain/consumed
            // Rust ownership and must never retry the token.
            targetLive = false;
          },
        );
        // Every numeric kernel result has settled the exact token, including a
        // rejected commit. Test doubles may omit the marker because they cannot
        // throw from inside Rust after taking the target.
        targetLive = false;
        break;
      } catch (cause) {
        if (targetLive && cause instanceof KernelReentrantEntryError) {
          // Retry only a refusal before consuming the token. Keep a successful
          // commit and start below on one stack; awaiting a generic retry
          // promise after commit would expose a half-installed replacement.
          await new Promise<void>(resolve => setTimeout(resolve, 0));
          continue;
        }
        try { await rollbackBackend(targetLive ? "uncommitted" : "uncertain"); }
        finally { await decision.onCommitFailure(); }
        throw cause;
      }
    }
    if (commitResult < 0) {
      try { await rollbackBackend("rejected"); }
      finally { await decision.onCommitFailure(commitResult); }
      return commitResult;
    }
    // This stays on the commit stack: no await may expose a committed image
    // before its host owner starts the exact replacement transition.
    backendSettled = true;
    backend?.committed();
    return await decision.startAfterCommit();
  } catch (cause) {
    await rollbackBackend("uncommitted");
    if (targetLive) {
      targetLive = false;
      await cancelPreparedTarget(kernel, pid, target);
      throw targetError(cause, "prepared exec launch failed");
    }
    throw cause;
  }
}
