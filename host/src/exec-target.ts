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
import type { ProgramBytes } from "./program-bytes";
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
// kernel's read returns EAGAIN until the kernel has it, then either bytes or
// a terminal error. So EAGAIN here is transient and retrying is safe: the
// kernel's exec-target read records nothing before it fails, making a
// same-offset retry idempotent. The retry waits for the fetch to settle
// (`waitForDeferredFetch`), which also yields the worker's event loop so the
// in-flight fetch can run; waiting a fixed timer instead added the rest of a
// timer period to every first exec of a lazy file. Only an EAGAIN with no
// fetch in flight falls back to this plain delay between retries.
const EXEC_TARGET_EAGAIN_RETRY_DELAY_MS = 10;
// Budget for EAGAIN while no deferred fetch is in flight. A fetch in flight is
// bounded by the transport's own deadlines (`withLazyResponse` in
// `vfs/lazy-fetch-bytes.ts`), so a clock here could only misjudge a slow but
// healthy fetch, such as one still preparing, as stuck.
const EXEC_TARGET_EAGAIN_MAX_WAIT_MS = 30_000;

/** What the kernel decides a retained target is (`kernel_exec_target_admit`). */
export type ExecTargetAdmission =
  | { readonly kind: "program" }
  | { readonly kind: "script"; readonly interpreter: string; readonly argument?: ProcessMetadataEntry }
  | { readonly kind: "refused"; readonly reason: string };

export interface PreparedExecKernel {
  execTargetSize(ownerPid: number, target: number): bigint;
  execTargetRead(
    ownerPid: number,
    target: number,
    offset: bigint,
    destination: Uint8Array,
  ): number;
  execTargetCancel(ownerPid: number, target: number): number;
  execTargetAdmit(ownerPid: number, target: number, expectedAbi: number): ExecTargetAdmission;
  /** Attest the exact fully observed bytes of a kernel-owned file version. */
  execTargetContentIdentity?(ownerPid: number, target: number): KernelExecContentIdentity | undefined;
  /** The next settlement of a deferred fetch in flight, or `null` when none
   *  is; see `CentralizedKernelWorker.deferredFetchSettled`. Optional: a
   *  kernel without a deferred pipe never returns EAGAIN for one. */
  deferredFetchSettled?(): Promise<void> | null;
}

export class PreparedExecTargetError extends Error {
  readonly errno: number;
  targetCancelled: boolean;

  constructor(message: string, errno: number, targetCancelled = false) {
    super(message);
    this.name = "PreparedExecTargetError";
    this.errno = errno;
    this.targetCancelled = targetCancelled;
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

async function cancelPreparedTarget(
  kernel: PreparedExecKernel,
  ownerPid: number,
  target: number,
  error: PreparedExecTargetError,
): Promise<PreparedExecTargetError> {
  if (error.targetCancelled) return error;
  // Only pre-entry contention is retried. An actual cancellation attempt
  // consumes this obligation even when a corrupt kernel reports an error;
  // repeating that attempt could consume a reused token.
  error.targetCancelled = true;
  try {
    await retryKernelEntryResult(() => kernel.execTargetCancel(ownerPid, target));
  } catch {
    // Preserve the original precommit failure. The kernel entry/fatal boundary
    // owns any exception raised while trying to release its retained target.
  }
  return error;
}

export async function readPreparedExecTarget(
  kernel: PreparedExecKernel,
  ownerPid: number,
  target: number,
): Promise<Uint8Array<ArrayBuffer>> {
  try {
    const size = await retryKernelEntryResult(() => kernel.execTargetSize(ownerPid, target));
    if (size < 0n) {
      throw new PreparedExecTargetError(
        "prepared exec target size failed",
        errnoFromNegativeResult(size),
      );
    }
    if (size > BigInt(Number.MAX_SAFE_INTEGER)) {
      throw new PreparedExecTargetError(
        "prepared exec target size is not a safe JavaScript length",
        EOVERFLOW,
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
      // This is the sole target-sized allocation. Every kernel read is copied
      // into a bounded view of this exact destination.
      output = new Uint8Array(Number(size));
    } catch (cause) {
      throw new PreparedExecTargetError(
        cause instanceof Error
          ? `unable to allocate prepared exec target: ${cause.message}`
          : "unable to allocate prepared exec target",
        ENOMEM,
      );
    }

    let offset = 0n;
    let idleEagainMs = 0;
    while (offset < size) {
      const start = Number(offset);
      const capacity = Math.min(
        CH_DATA_SIZE,
        output.byteLength - start,
      );
      const destination = output.subarray(start, start + capacity);
      let read: number;
      try {
        // Keep ordinary reads synchronous, without a promise for every chunk.
        // A lazy fetch can yield, so the next read may encounter queued ingress.
        read = kernel.execTargetRead(ownerPid, target, offset, destination);
      } catch (cause) {
        if (!(cause instanceof KernelReentrantEntryError)) throw cause;
        read = await retryKernelEntryResult(() =>
          kernel.execTargetRead(ownerPid, target, offset, destination));
      }
      if (read === -EAGAIN) {
        // The deferred bytes are still being fetched: retry the same offset
        // once the fetch has settled.
        const inFlight = kernel.deferredFetchSettled?.() ?? null;
        if (inFlight !== null) {
          await inFlight;
          continue;
        }
        if (idleEagainMs >= EXEC_TARGET_EAGAIN_MAX_WAIT_MS) {
          throw new PreparedExecTargetError(
            "prepared exec target read did not become available after "
              + `${EXEC_TARGET_EAGAIN_MAX_WAIT_MS}ms of retrying a transient `
              + "EAGAIN",
            ETIMEDOUT,
          );
        }
        const started = performance.now();
        await waitForDeferredFetch(null, EXEC_TARGET_EAGAIN_RETRY_DELAY_MS);
        idleEagainMs += performance.now() - started;
        continue;
      }
      if (read < 0) {
        throw new PreparedExecTargetError(
          "prepared exec target read failed",
          errnoFromNegativeResult(read),
        );
      }
      if (!Number.isSafeInteger(read) || read === 0 || read > capacity) {
        throw new PreparedExecTargetError(
          "prepared exec target returned a non-progressing or oversized read",
          EIO,
        );
      }
      offset += BigInt(read);
    }
    return output;
  } catch (cause) {
    throw await cancelPreparedTarget(
      kernel,
      ownerPid,
      target,
      targetError(cause, "prepared exec target read failed"),
    );
  }
}

/**
 * Retain, read and bind the SDK-prepared group image at `variantPath`, the
 * installed variant path of a grouped program's exact source bytes. `null`
 * when the image carries no variant for this source; the exec then proceeds
 * with the source alone. Otherwise the image bytes the kernel bound, which
 * commit revalidates. The image token is this function's own and is
 * cancelled exactly once before it returns; the caller's exec target stays
 * the caller's.
 */
export async function prepareSdkGroupImage(
  kernel: PreparedExecKernel,
  ownerPid: number,
  variantPath: string,
  prepareImageTarget: (path: string) => number,
  bindImage: (image: number) => number,
): Promise<Uint8Array<ArrayBuffer> | null> {
  const image = await retryKernelEntryResult(() => prepareImageTarget(variantPath));
  if (image === -ENOENT) return null;
  if (image <= 0) {
    throw new PreparedExecTargetError("Cannot retain SDK program variant", image < 0 ? -image : EIO);
  }
  let imageCancelled = false;
  try {
    // Populate the retained candidate before Rust checks its exact bytes,
    // source digest, ABI, permissions and executable binding.
    let observedImage: Uint8Array<ArrayBuffer>;
    try {
      observedImage = await readPreparedExecTarget(kernel, ownerPid, image);
    } catch (cause) {
      if (!(cause instanceof PreparedExecTargetError) || !cause.targetCancelled) throw cause;
      // WHY: a failed read has already cancelled the image token. A second
      // cancel finds no token and fails with EINVAL, which used to replace
      // the read's own errno (an ENOMEM became EINVAL). The flag spoke for
      // the image token only, so the caller gets a fresh error and still
      // cancels its own exec target.
      imageCancelled = true;
      throw new PreparedExecTargetError(cause.message, cause.errno);
    }
    const result = await retryKernelEntryResult(() => bindImage(image));
    if (result < 0) throw new PreparedExecTargetError("Kernel refused SDK group image binding", -result);
    // Binding verified this observation against the retained executable
    // and installed the image as the target's snapshot.
    return observedImage;
  } finally {
    if (!imageCancelled) {
      const cancelled = await retryKernelEntryResult(() => kernel.execTargetCancel(ownerPid, image));
      if (cancelled < 0) throw new PreparedExecTargetError("Cannot release SDK image target", -cancelled);
    }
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
  readonly ownerPid: number;
  readonly pid: number;
  readonly callerTid: number;
  readonly diagnosticPath: string;
  readonly argv: ProcessMetadataEntry[];
  readonly envp: ProcessMetadataEntry[];
  readonly expectedAbi: number;
  /** May wait for a persistent checkpoint the kernel requested first. */
  readonly prepareInitialTarget: () => number | Promise<number>;
  readonly prepareInterpreterTarget: (interpreterPath: string) => number;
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
  readonly passedArtifactPolicy?: (bytes: ArrayBuffer, identity: KernelExecContentIdentity) => boolean;
  /** The one shared copy of the compiled image for every Worker that runs
   * it, after `compileModule` identified these bytes. */
  readonly shareProgramImage: (bytes: ArrayBuffer) => SharedArrayBuffer;
  /** Only the shared launcher sees the retained token. Backend preparation
   * returns an opaque context, never commit/target authority to callbacks. */
  readonly prepareBackend?: (target: number, bytes: ArrayBuffer) => PreparedExecBackend | Promise<PreparedExecBackend>;
  /** Bind a descriptor-backed SDK implementation before final admission.
   * Return the exact bytes the kernel bound, or null when no variant exists. */
  readonly prepareImage?: (target: number, bytes: ArrayBuffer,
    prepareImageTarget: (path: string) => number) => Promise<Uint8Array<ArrayBuffer> | null>;
  /** The extension set a grouped image may import. It applies only when the
   * kernel decides the image runs in a group. */
  readonly groupedProgramExtensions?: ReadonlySet<string>;
  /** Ask the kernel which backend the retained target runs on: 0 for
   * ordinary, a group id, or a negated errno. Omitted where no memory group
   * can apply. */
  readonly decideBackend?: (target: number) => number;
}

export type CompileWasmModule = (
  bytes: ArrayBuffer,
  identity?: KernelExecContentIdentity,
) => Promise<WebAssembly.Module>;

/** Decode the record `kernel_exec_target_admit` writes. */
export function decodeExecTargetAdmission(record: Uint8Array): ExecTargetAdmission {
  const decoder = new TextDecoder();
  const view = new DataView(record.buffer, record.byteOffset, record.byteLength);
  if (record[0] === 0 && record.byteLength === 1) return { kind: "program" };
  if (record[0] === 2) return { kind: "refused", reason: decoder.decode(record.subarray(1)) };
  if (record[0] === 1 && record.byteLength >= 10) {
    const end = 10 + view.getUint32(2, true);
    if (end + view.getUint32(6, true) === record.byteLength) {
      const interpreter = decoder.decode(record.subarray(10, end));
      return record[1] === 1
        ? { kind: "script", interpreter, argument: record.slice(end) }
        : { kind: "script", interpreter };
    }
  }
  throw new PreparedExecTargetError("kernel returned a malformed admission record", EIO);
}

function preparedTargetToken(result: number): number {
  if (Number.isSafeInteger(result) && result > 0) return result;
  throw new PreparedExecTargetError(
    "prepared exec target creation failed",
    result < 0 ? errnoFromNegativeResult(result) : EIO,
  );
}

export async function launchPreparedExecTarget(
  options: PreparedExecLaunchOptions,
  callback: ExecLaunchCallback,
): Promise<number> {
  // Every kernel call here rejects a busy gate without running. The launch has
  // yielded, so another process's entry may hold the gate; that contention is
  // waited out on a later turn rather than reported as an exec failure.
  let target = preparedTargetToken(await retryKernelEntryResult(options.prepareInitialTarget));
  let targetLive = true;
  let backend: PreparedExecBackend | undefined;
  let backendSettled = false;
  const rollbackBackend = async (outcome: "uncommitted" | "rejected" | "uncertain"): Promise<void> => {
    if (!backend || backendSettled) return;
    backendSettled = true;
    await backend.rollback(outcome);
  };
  let launchArgv = [...options.argv];
  let finalDiagnosticPath = options.diagnosticPath;
  try {
    const admit = () => retryKernelEntryResult(() =>
      options.kernel.execTargetAdmit(options.ownerPid, target, options.expectedAbi)
    );
    let bytes = await readPreparedExecTarget(options.kernel, options.ownerPid, target);
    let admission = await admit();
    if (admission.kind === "script") {
      // Script set-ID state is deliberately never committed. Consume the
      // script token before preparing the interpreter as the sole final
      // authority.
      targetLive = false;
      const cancelResult = await retryKernelEntryResult(() =>
        options.kernel.execTargetCancel(options.ownerPid, target)
      );
      if (cancelResult < 0) {
        throw new PreparedExecTargetError(
          "unable to cancel prepared script target",
          errnoFromNegativeResult(cancelResult),
          true,
        );
      }
      launchArgv = [
        admission.interpreter,
        ...(admission.argument ? [admission.argument] : []),
        options.diagnosticPath,
        ...options.argv.slice(1),
      ];
      finalDiagnosticPath = admission.interpreter;
      const interpreter = admission.interpreter;
      target = preparedTargetToken(
        await retryKernelEntryResult(() => options.prepareInterpreterTarget(interpreter)),
      );
      targetLive = true;
      bytes = await readPreparedExecTarget(options.kernel, options.ownerPid, target);
      admission = await admit();
      if (admission.kind === "script") {
        throw new PreparedExecTargetError(
          "the prepared shebang interpreter is itself a script",
          ENOEXEC,
        );
      }
    }
    if (options.prepareImage) {
      const boundImage = await options.prepareImage(
        target, bytes.buffer, options.prepareInterpreterTarget,
      );
      if (boundImage) {
        bytes = boundImage;
        admission = await admit();
      }
    }
    const targetBytes = bytes.buffer;
    // The kernel decides the backend from the exact bytes it admitted: a
    // group the process asked for, a group it inherits and has a build for,
    // or ordinary. The host only follows the answer.
    let memoryGroup = 0;
    if (admission.kind !== "refused" && options.decideBackend) {
      memoryGroup = await retryKernelEntryResult(() => options.decideBackend!(target));
      if (memoryGroup < 0) {
        throw new PreparedExecTargetError(
          "the kernel refused this program for its memory group",
          errnoFromNegativeResult(memoryGroup),
        );
      }
    }
    const grouped = memoryGroup > 0 || (!options.decideBackend && options.prepareBackend !== undefined);
    if (admission.kind !== "refused" && options.prepareBackend && grouped) {
      backend = await retryKernelEntryResult(() => options.prepareBackend!(target, targetBytes));
    }
    // All admission checks run on these bytes. The kernel can attest their
    // verified archive extent or identify a file version it has seen before.
    const identity = admission.kind !== "refused" && options.kernel.execTargetContentIdentity
      ? await retryKernelEntryResult(() => options.kernel.execTargetContentIdentity!(options.ownerPid, target))
      : undefined;
    // The kernel judged these exact bytes; the host adds only the fork
    // contract, which the kernel cannot judge until the fork work lands. It
    // need not read bytes that passed the same check in an earlier launch.
    const refusal = admission.kind === "refused"
      ? admission.reason
      : !backend && memoryGroup === 0 && identity !== undefined
          && options.passedArtifactPolicy?.(targetBytes, identity) === true
      ? ""
      : describeWasmArtifactPolicyFailures(targetBytes, {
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
      targetModule = await options.compileModule(targetBytes, identity);
    } catch (cause) {
      if (cause instanceof WebAssembly.CompileError) {
        throw new PreparedExecTargetError(
          "prepared exec target failed WebAssembly compilation",
          ENOEXEC,
        );
      }
      throw cause;
    }

    await options.prepareLibraries?.(targetModule, targetBytes, grouped);

    const request: PreparedExecLaunchRequest = {
      pid: options.pid,
      diagnosticPath: finalDiagnosticPath,
      argv: launchArgv,
      envp: [...options.envp],
      targetBytes: options.shareProgramImage(targetBytes),
      targetModule,
      ...(backend ? { groupedExec: backend.reservation } : {}),
      ...(memoryGroup > 0 ? { memoryGroup } : {}),
    };
    const decision = await callback(request);
    if (typeof decision === "number") {
      await rollbackBackend("uncommitted");
      targetLive = false;
      await retryKernelEntryResult(() => options.kernel.execTargetCancel(options.ownerPid, target));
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
          targetBytes.byteLength,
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
      const error = targetError(cause, "prepared exec launch failed");
      throw await cancelPreparedTarget(
        options.kernel,
        options.ownerPid,
        target,
        error,
      );
    }
    throw cause;
  }
}
