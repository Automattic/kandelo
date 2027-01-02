/**
 * Test helper for running Wasm programs via KernelDriver.
 *
 * By default, runs the kernel in a dedicated worker_thread via NodeComputer
 * for optimal performance. Falls back to main-thread mode when a custom
 * PlatformIO is provided (PlatformIO can't be serialized across threads).
 */
import { readFileSync, existsSync, mkdtempSync, mkdirSync } from "node:fs";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { KernelDriver } from "../src/kernel/driver";
import { resolveBinary } from "../src/shared/binary-resolver";
import { NodePlatformIO } from "../src/vfs/host-directories";
import { NodeWorkerAdapter } from "../src/shared/worker-adapter";
import { WASM_PAGE_SIZE } from "../src/shared/constants";
import { programMemoryPages } from "../src/shared/runtime-memory-profile";
import { detectPtrWidth } from "./support/pointer-width";
import {
  type ForkAddressSpaceCopy,
} from "../src/program/process-memory";
import {
  NodeComputer,
  resolveRootfsArtifact, internals, nodeOptions,
} from "../src/owner/node/computer";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { configureRootfsOverlayFromImage } from "../src/kernel/process-lifecycle";
import { imageReadFromContainer } from "../src/vfs/deferred-fetch";
import { maybeDecompressImage } from "../src/vfs/vfs-image-transport";
import {
  ensureDirRecursive,
  writeVfsBinary,
} from "../../images/vfs/lib/image-helpers";
import { encodeOwnerProgram } from "../src/shared/owner-program";
import type { ProcessMemories } from "../src/kernel/process-memories";
import { ProgramRuntime, type ProgramMessage } from "../src/kernel/program-runtime";
import type { HostDiagnostic } from "../src/shared/host-diagnostic";
import type { ImageBuildDeterminism, ComputerUsage, PlatformIO } from "../src/shared/types";
import type { MemoryGroupLaunch, MemoryGroupComputerOptions } from "../src/shared/memory-group-launch";
import { nodeKgpuConfig } from "../src/kgpu/node/start";
import { createNodeForkResumeServiceWorker } from "../src/kernel/node/fork-resume-service";
import type { KgpuHostStatus } from "../src/kgpu/kgpu-host";
import type { DirectSyscallCount, SyscallTraceEvent } from "../src/owner/process-answers";
import { ABI_SYSCALLS } from "../src/generated/abi";
import { groupedFixture, writeGroupedFixtureVariant } from "./support/grouped-fixture";
import { forkCount, kernelMemoryPages as memoryPagesOf } from "./support/computer-requests";

export { groupedFixture } from "./support/grouped-fixture";

const __dirname = dirname(fileURLToPath(import.meta.url));

/**
 * Create a fresh host temp directory that the in-kernel tmpfs never claims.
 *
 * The in-kernel tmpfs is the unconditional authority for its scratch prefixes
 * (`/tmp`, `/var/tmp`, `/var/run`, `/home/maker`, `/root`, `/srv`,
 * `/dev/shm`). `os.tmpdir()` frequently resolves under `/tmp` (the nix dev
 * shell sets `TMPDIR=/tmp/nix-shell.*`, and Linux defaults to `/tmp`), so a
 * kernel-routed guest open of a path there is served by the empty in-kernel
 * tmpfs, not the host directory. Tests that need the guest to reach a real host
 * file through `NodePlatformIO` must therefore stage it outside every scratch
 * prefix. `<repoRoot>/target` is git-ignored and never a scratch prefix, so it
 * gives raw host-filesystem coverage on every platform. Callers own cleanup.
 */
export function makeHostScratchTempRoot(prefix: string): string {
  const base = join(__dirname, "../..", "target", "host-fs-test-scratch");
  mkdirSync(base, { recursive: true });
  return mkdtempSync(join(base, prefix));
}

const MAX_PAGES = 16384;

function loadKernelWasm(): ArrayBuffer {
  const buf = readFileSync(resolveBinary("kernel.wasm"));
  return buf.buffer.slice(buf.byteOffset, buf.byteOffset + buf.byteLength);
}

function loadProgramWasm(path: string): ArrayBuffer {
  const buf = readFileSync(path);
  return buf.buffer.slice(buf.byteOffset, buf.byteOffset + buf.byteLength);
}


/** The memory group of a test display computer, in 64 KiB pages: room for
 * a KMS test program and the exec and spawn children some tests start. */
export const KGPU_DISPLAY_GROUP_PAGES = 4096;

/** Proxy for sending stdin data to the kernel when it runs in a worker_thread */
export interface KernelStdinProxy {
  appendStdinData(pid: number, data: Uint8Array): void;
}

export interface RunProgramOptions {
  /** Path to the .wasm program file */
  programPath: string;
  /** Environment variables as KEY=VALUE strings */
  env?: string[];
  /** Program arguments */
  argv?: string[];
  /** Initial working directory. */
  cwd?: string;
  /** Initial real/effective user ID. */
  uid?: number;
  /** Initial real/effective group ID. */
  gid?: number;
  groups?: readonly number[];
  /** The computer's memory-group budget (NodeComputer default when omitted). */
  memoryGroups?: MemoryGroupComputerOptions;
  /** Start the program in a memory group, as `NodeComputer.spawn` takes it. */
  memoryGroup?: MemoryGroupLaunch;
  /** Timeout in ms (default: 30000) */
  timeout?: number;
  /** Process memory ceiling for bounded allocation-failure tests. */
  maxProgramMemoryBytes?: number;
  /** Aggregate process-memory admission budget for allocation-path tests. */
  maxProcessMemoryBytes?: number;
  /** Fork address-space copy mode (NodeComputer default when omitted). */
  forkCopy?: ForkAddressSpaceCopy;
  /** Processors the computer reports (NodeComputer default when omitted). */
  cpuCount?: number;
  /** Memory and load the computer reports (the Node host's own when omitted). */
  computerUsage?: ComputerUsage;
  /** Boots the kernel as an image builder does (`NodeComputer`). */
  imageBuildDeterminism?: ImageBuildDeterminism;
  /** Custom PlatformIO (defaults to NodePlatformIO).
   *  When provided, forces main-thread mode (PlatformIO can't be serialized). */
  io?: PlatformIO;
  /** Attach `TcpNetworkBackend` inside the kernel worker_thread so wasm
   *  programs can dial external hosts via real Node sockets. Worker-thread
   *  mode only — incompatible with `io`. */
  enableTcpNetwork?: boolean;
  /** Open the program's TCP listeners on the host system, for a test that
   * connects to them from outside the computer. */
  publishTcpListeners?: boolean;
  /**
   * Map of virtual path → .wasm file path staged into the test rootfs for
   * exact-target exec. The map also remains available to spawn preflight.
   */
  execPrograms?: Map<string, string>;
  /** Data to provide on stdin (process will see EOF after this data) */
  stdin?: string;
  /** Binary data to provide on stdin (alternative to stdin string) */
  stdinBytes?: Uint8Array;
  /** Worker-thread mode only: called with each piece of text that a program
   * writes, and the computer, which a test can then ask for something. */
  onOutput?: (text: string, computer: NodeComputer) => void;
  /** Callback invoked after the process starts.
   *  Use this to call appendStdinData() for interactive stdin testing. */
  onStarted?: (kernelProxy: KernelStdinProxy, pid: number) => void | Promise<void>;
  /**
   * Called with the kernel before the program is made. Supplying this forces
   * main-thread mode, so that tests can attach host devices that need direct
   * access to `KernelDriver`.
   */
  onKernelReady?: (kernelWorker: KernelDriver) => void | Promise<void>;
  /** If `true`, the helper asks for the fork count of the program whenever
   *  the running program creates a guest child and surfaces those live-parent
   *  snapshots on `RunProgramResult.forkCountSamples`. Used by the
   *  non-forking-spawn regression tests. */
  captureForkCount?: boolean;
  /** Capture kernel-owned large-spawn retention and memory pages immediately
   * after program exit, before the dedicated kernel worker is destroyed. */
  captureSpawnScratchStats?: boolean;
  /** Use the canonical rootfs image in worker-thread mode. Defaults to true. */
  useDefaultRootfs?: boolean;
  /** Exact VFS image for tests that stage package runtime files. Overrides
   * `useDefaultRootfs`; omitted means the canonical image. */
  rootfsImage?: "default" | ArrayBuffer | Uint8Array;
  /** Ignore set-ID mode bits on `/` (worker-thread mode). */
  rootfsNosuid?: boolean;
  /** Exact kernel wasm to boot (worker-thread mode). Omitted resolves the
   * kernel through the normal binary resolver. A caller that already holds
   * the kernel artifact — e.g. a build-time step that cannot rely on the
   * source-only program projection — passes it here to avoid resolution. */
  kernelWasmBytes?: ArrayBuffer | Uint8Array;
  /**
   * Launch the program as a KMS or GL launch is launched: in a memory group
   * (Rust GPU slice 6 ruling H10). Every test computer has a kgpu display, as every computer is since the Rust GPU switch, and it refuses
   * an ordinary process a dumb buffer or a GL context. In worker-thread
   * mode the program and every `execPrograms` target are converted to
   * memory-group modules with the SDK translator; the image holds each
   * target's ordinary bytes at its path and its grouped module where the
   * shell composer installs grouped outputs, and the program is launched
   * into a new GPU memory group, so the GPU worker has the group's
   * backing and its vblank clock (the null backend's, on Node) drives KMS.
   * A wasm64 program is not converted (groups and kgpu are memory32 only):
   * it runs ordinary. In main-thread mode (`io`, `onKernelReady`) the
   * program always runs ordinary, with no memory group, so the device
   * stays down and the kernel worker's down-mode timer completes flips.
   */
  grouped?: boolean;
  /** Read the kgpu GPU host's status (`NodeComputer.getGpuStatus`) after
   * the program exits, before the kernel worker is destroyed. Worker-thread
   * mode only. */
  captureGpuStatus?: boolean;
  /** Read the in-thread kernel's per-syscall counters
   * (`NodeComputer.getDirectSyscallCounts`) after the program exits.
   * Worker-thread mode only. */
  captureDirectSyscallCounts?: boolean;
  /** NodeComputer's `directSyscalls` (default on). Worker-thread mode only. */
  directSyscalls?: boolean;
  /** Record the kernel's syscall trace (`NodeComputer.subscribeSyscalls`)
   * from before the spawn through the program's own exit_group. Worker-thread
   * mode only. */
  captureSyscallTrace?: boolean;
  /** Observe process lifecycle events emitted by NodeComputer. Worker-thread mode only. */
  onProcessEvent?: (event: {
    kind: "spawn" | "exec" | "exit";
    pid: number;
    ppid?: number;
    exitStatus?: number;
  }) => void;
}

export interface RunProgramResult {
  exitCode: number;
  stdout: string;
  stderr: string;
  /** Host-owned lifecycle/protocol diagnostics, never guest fd 2 bytes. */
  hostDiagnostics: HostDiagnostic[];
  /** Raw stdout bytes (for binary output like compressed data) */
  stdoutBytes: Uint8Array;
  /** Per-process fork-counter snapshots captured after guest child-creation
   *  events while the parent still exists. Only populated when
   *  `captureForkCount: true` is set. */
  forkCountSamples?: bigint[];
  kernelMemoryPages?: number;
  /** `captureGpuStatus`: the GPU host's status after exit; null on a
   * computer without one. */
  gpuStatus?: KgpuHostStatus | null;
  /** `captureDirectSyscallCounts`: null without a direct-entry kernel. */
  directSyscallCounts?: DirectSyscallCount[] | null;
  /** `captureSyscallTrace`: every traced call, oldest first. */
  syscallTrace?: SyscallTraceEvent[];
}

/**
 * Run a Wasm program using the shared-kernel architecture.
 *
 * By default, spawns the kernel in a dedicated worker_thread for optimal
 * syscall throughput. Falls back to main-thread mode when `options.io` is
 * provided (custom PlatformIO instances can't be serialized across threads).
 */
export async function runCentralizedProgram(
  options: RunProgramOptions,
): Promise<RunProgramResult> {
  if (options.io || options.onKernelReady) {
    return runOnMainThread(options);
  }
  return runInWorkerThread(options);
}

// ---------------------------------------------------------------------------
// Worker-thread mode (default, fast path) — uses NodeComputer
// ---------------------------------------------------------------------------

async function runInWorkerThread(options: RunProgramOptions): Promise<RunProgramResult> {
  const ordinaryBytes = loadProgramWasm(options.programPath);
  // A grouped run converts a wasm32 program (`grouped` above). Memory
  // groups and kgpu are memory32 only (the SDK translator refuses wasm64;
  // slice 2 ruling S3), so a wasm64 program runs ordinary.
  const display = options.grouped === true && detectPtrWidth(ordinaryBytes) === 4;
  const programBytes = display
    ? Uint8Array.from(groupedFixture(new Uint8Array(ordinaryBytes))).buffer
    : ordinaryBytes;
  const timeout = options.timeout ?? 30_000;

  let stdout = "";
  let stderr = "";
  const hostDiagnostics: HostDiagnostic[] = [];
  const stdoutChunks: Uint8Array[] = [];
  let capturedPid: number | undefined;
  const forkCountSamplePromises: Promise<bigint>[] = [];


  const rootfsImage = await prepareExecTargetTestRootfs(options, display);

  // Prepare stdin
  const stdinData = options.stdinBytes
    ?? (options.stdin != null ? new TextEncoder().encode(options.stdin) : options.onStarted ? "open" : undefined);

  // Default to mount-based VFS (rootfs.vfs at /, scratch dirs at /tmp etc.).
  // Tests that need raw host filesystem access opt out by passing
  // `io: new NodePlatformIO()` (which routes through `runOnMainThread` and
  // does not engage NodeComputer at all).
  const host = new NodeComputer(...nodeOptions({
    maxWorkers: 4,
    maxProgramMemoryBytes: options.maxProgramMemoryBytes,
    maxProcessMemoryBytes: options.maxProcessMemoryBytes,
    forkCopy: options.forkCopy,
    ...(options.directSyscalls === undefined ? {} : { directSyscalls: options.directSyscalls }),
    cpuCount: options.cpuCount,
    computerUsage: options.computerUsage,
    imageBuildDeterminism: options.imageBuildDeterminism,
    enableTcpNetwork: options.enableTcpNetwork,
    publishTcpListeners: options.publishTcpListeners,
    // Every computer has a kgpu display. A grouped run adds a memory
    // group, whose program gives the GPU worker the group's backing: the
    // worker runs over the null backend and its vblanks complete KMS flips
    // (Rust GPU slice 6 ruling H10).
    ...(options.memoryGroups === undefined ? {} : { memoryGroups: options.memoryGroups }),
    onStdout: (_pid: number, data: Uint8Array) => {
      const text = new TextDecoder().decode(data);
      stdout += text;
      options.onOutput?.(text, host);
      stdoutChunks.push(new Uint8Array(data));
    },
    onStderr: (_pid: number, data: Uint8Array) => {
      stderr += new TextDecoder().decode(data);
    },
    onHostDiagnostic: (diagnostic) => {
      hostDiagnostics.push(diagnostic);
    },
    onProcessEvent: (event) => {
      // A top-level host spawn has event.pid === capturedPid (or arrives
      // before onStarted captures it). Every other spawn is a guest child.
      // Snapshot the monotonic parent counter now: host-owned top-level
      // processes are correctly reaped before a post-exit query is reliable.
      if (
        options.captureForkCount &&
        capturedPid !== undefined &&
        event.kind === "spawn" &&
        event.pid !== capturedPid
      ) {
        forkCountSamplePromises.push(internals(host).getForkCount(capturedPid));
      }
      options.onProcessEvent?.(event);
    },
  }));

  let kernelInitBytes: ArrayBuffer | undefined;
  if (options.kernelWasmBytes !== undefined) {
    const src = options.kernelWasmBytes;
    if (src instanceof Uint8Array) {
      // Copy into a fresh, non-shared ArrayBuffer: the source may be a Buffer
      // view over a larger/pooled (or shared) allocation, which the worker
      // init protocol does not accept.
      const out = new ArrayBuffer(src.byteLength);
      new Uint8Array(out).set(src);
      kernelInitBytes = out;
    } else {
      kernelInitBytes = src;
    }
  }
  await host.start({ from: rootfsImage ?? "host", kernel: kernelInitBytes, nosuid: options.rootfsNosuid });
  const syscallTrace: SyscallTraceEvent[] = [];
  const unsubscribeTrace = options.captureSyscallTrace
    ? internals(host).subscribeSyscalls(event => { syscallTrace.push(event); })
    : undefined;

  // Capture the spawned pid so child process events can sample its
  // kernel-side fork_count. The user-supplied onStarted (if any) still runs.
  const onStartedWrapper = (pid: number) => {
    capturedPid = pid;
    if (!options.onStarted) return;
    const proxy: KernelStdinProxy = {
      appendStdinData(stdinPid: number, data: Uint8Array) {
        host.appendStdinData(stdinPid, data);
      },
    };
    return options.onStarted(proxy, pid);
  };

  const exitPromise = internals(host).spawn(programBytes, options.argv ?? [options.programPath], {
    env: options.env,
    cwd: options.cwd,
    uid: options.uid,
    gid: options.gid,
    groups: options.groups,
    stdin: stdinData,
    // The display launch asks the kernel for a GPU group of its own, as a
    // KMS computer's start command does with kandelo-memgroup.
    ...(display
      ? { memoryGroup: { create: { memoryBytes: KGPU_DISPLAY_GROUP_PAGES * 65536, gpu: true, name: 'display', mode: 0o777 }, joinExisting: true } }
      : options.memoryGroup === undefined ? {} : { memoryGroup: options.memoryGroup }),
  }).then(async ({ pid, exit }) => { await onStartedWrapper(pid); return exit; });

  // Race spawn exit against timeout
  let timeoutId: ReturnType<typeof setTimeout> | undefined;
  const timeoutPromise = new Promise<never>((_, reject) => {
    timeoutId = setTimeout(
      // Carry what the program said before it stopped: a hang is otherwise
      // indistinguishable from slowness.
      () => reject(new Error(
        `Program timed out after ${timeout}ms\n`
        + `stdout (tail): ${JSON.stringify(stdout.slice(-2000))}\n`
        + `stderr (tail): ${JSON.stringify(stderr.slice(-2000))}\n`
        + `host diagnostics: ${JSON.stringify(hostDiagnostics.slice(-20))}`,
      )),
      timeout,
    );
  });

  let exitCode: number;
  let forkCountSamples: bigint[] | undefined;
  let kernelMemoryPages: number | undefined;
  let gpuStatus: KgpuHostStatus | null | undefined;
  let directSyscallCounts: DirectSyscallCount[] | null | undefined;
  try {
    exitCode = await Promise.race([exitPromise, timeoutPromise]);
    if (options.captureGpuStatus || display) gpuStatus = await internals(host).getGpuStatus();
    // A grouped display run exists to give the GPU worker the group's
    // backing; a worker refused for it, one that failed or reset, or a
    // device kept down is the state this mode replaces, so the run must
    // not pass as a live-worker one (Tasks 6-7 review m1). Any kgpu or GPU
    // worker diagnostic says so, as does the GPU host's status.
    if (display) {
      const said = hostDiagnostics.find(d => /^kgpu[: ]|GPU worker/.test(d.message));
      if (said) throw new Error(`kgpu display run had no live GPU worker: ${said.message}`);
      if (gpuStatus && (gpuStatus.resets > 0 || (gpuStatus.workersStarted > 0 && gpuStatus.state === "down"))) {
        throw new Error(`kgpu display run's GPU worker did not stay live: ${JSON.stringify(gpuStatus)}`);
      }
    }
    if (options.captureForkCount) {
      forkCountSamples = await Promise.all(forkCountSamplePromises);
      if (forkCountSamples.length === 0) {
        throw new Error("captureForkCount observed no guest child creation");
      }
    }
    if (options.captureSpawnScratchStats) {
      kernelMemoryPages = await internals(host).getKernelMemoryPages();
    }
    if (options.captureDirectSyscallCounts) {
      directSyscallCounts = await internals(host).getDirectSyscallCounts();
    }
    if (unsubscribeTrace) {
      // The trace is FIFO and exit_group is the program's last call: once it
      // arrives, every earlier record has too.
      const traced = () => syscallTrace.some(event => event.pid === capturedPid && event.nr === ABI_SYSCALLS.ExitGroup);
      const deadline = performance.now() + 10_000;
      while (!traced()) {
        if (performance.now() > deadline) throw new Error(`syscall trace never showed pid ${capturedPid}'s exit_group`);
        await new Promise(resolve => setTimeout(resolve, 50));
      }
      unsubscribeTrace();
    }
  } finally {
    if (timeoutId !== undefined) clearTimeout(timeoutId);
    const destroyStarted = performance.now();
    await host.destroy().catch(() => {});
    const destroyMs = performance.now() - destroyStarted;
    // A teardown this slow is a bug to find, not a cost to absorb.
    if (destroyMs > 5_000) {
      console.warn(`[centralized-test-helper] host.destroy() took ${Math.round(destroyMs)} ms for ${options.programPath}`);
    }
  }

  const totalLen = stdoutChunks.reduce((sum, c) => sum + c.length, 0);
  const stdoutBytes = new Uint8Array(totalLen);
  let offset = 0;
  for (const chunk of stdoutChunks) {
    stdoutBytes.set(chunk, offset);
    offset += chunk.length;
  }

  return {
    exitCode,
    stdout,
    stderr,
    hostDiagnostics,
    stdoutBytes,
    forkCountSamples,
    kernelMemoryPages,
    ...(options.captureGpuStatus ? { gpuStatus } : {}),
    ...(options.captureDirectSyscallCounts ? { directSyscallCounts } : {}),
    ...(options.captureSyscallTrace ? { syscallTrace } : {}),
  };
}

async function prepareExecTargetTestRootfs(
  options: RunProgramOptions,
  display = false,
): Promise<"default" | ArrayBuffer | Uint8Array | undefined> {
  const configured = options.rootfsImage
    ?? (options.useDefaultRootfs === false ? undefined : "default");
  if (!options.execPrograms || options.execPrograms.size === 0) {
    return configured;
  }
  // On a grouped run each exec target also has its grouped module,
  // which a grouped exec or spawn of its path runs (`grouped` above).
  const targets = [...options.execPrograms].map(([path, hostPath]) => {
    const ordinary = new Uint8Array(readFileSync(hostPath));
    return { path, ordinary, grouped: display ? groupedFixture(ordinary) : undefined };
  });

  // Built by the Rust image writer every image builder uses, so the image the
  // kernel parses here has the same shape as a shipped one.
  const rootfs = KandeloImageFs.create(
    readFileSync(resolveBinary("kandelo_image_module32.wasm")),
  );
  if (configured === undefined) {
    let programBytes = 0;
    for (const { ordinary, grouped } of targets) {
      programBytes += ordinary.byteLength + (grouped?.byteLength ?? 0);
    }
    const unalignedCapacity = Math.max(
      4 * 1024 * 1024,
      programBytes + 1024 * 1024,
    );
    const capacity = Math.ceil(unalignedCapacity / 4) * 4;
    if (!Number.isSafeInteger(capacity)) {
      throw new Error("test exec target rootfs capacity overflows");
    }
    rootfs.setImageCapacity(capacity);
  } else {
    const image = configured === "default"
      ? new Uint8Array(readFileSync(resolveRootfsArtifact().selectedPath))
      : configured instanceof Uint8Array
        ? configured
        : new Uint8Array(configured);
    // `loadImage` restores the image's declared capacity ceiling, so the
    // re-saved image keeps the headroom the original declared.
    rootfs.loadImage(image);
  }

  for (const { path, ordinary, grouped } of targets) {
    if (!path.startsWith("/") || path.includes("\0")) {
      throw new Error(`test exec target is not an absolute guest path: ${path}`);
    }
    ensureDirRecursive(rootfs, dirname(path));
    writeVfsBinary(rootfs, path, ordinary, 0o755);
    if (grouped) {
      writeGroupedFixtureVariant(rootfs, ordinary, grouped);
    }
  }
  return rootfs.saveImage();
}

// ---------------------------------------------------------------------------
// Main-thread mode (fallback for custom PlatformIO)
// ---------------------------------------------------------------------------

/** The programs run as they do on the Node host, whose kernel is in this thread. */
async function runOnMainThread(options: RunProgramOptions): Promise<RunProgramResult> {
  const suppliedKernel = options.kernelWasmBytes;
  const kernelWasmBytes = suppliedKernel instanceof Uint8Array
    ? Uint8Array.from(suppliedKernel).buffer
    : suppliedKernel ?? loadKernelWasm();
  const timeout = options.timeout ?? 30_000;

  let stdout = "";
  let stderr = "";
  const hostDiagnostics: HostDiagnostic[] = [];
  const stdoutChunks: Uint8Array[] = [];
  const forkCountSamples: Promise<bigint>[] = [];
  const exits = new Map<number, number>();
  const response = Promise.withResolvers<number>();
  const failure = Promise.withResolvers<never>();
  let exited = Promise.withResolvers<void>();
  let pid: number | undefined;
  let memories: ProcessMemories | undefined;

  const workerAdapter = new NodeWorkerAdapter();
  const receive = (message: ProgramMessage): void => {
    if (message.type === "response") {
      if (message.error === undefined) response.resolve(message.result as number);
      else response.reject(new Error(message.error));
    } else if (message.type === "host_diagnostic") {
      hostDiagnostics.push(message);
    } else if (message.type === "proc_event" && message.kind === "spawn" && options.captureForkCount && pid !== undefined) {
      const parent = pid;
      forkCountSamples.push(forkCount(kernelWorker, parent));
    }
  };
  const runtime: ProgramRuntime = new ProgramRuntime({
    kernel: () => kernelWorker,
    memories: () => memories!,
    hasMemoryGroups: () => false,
    createWorker: (init) => workerAdapter.createWorker(init),
    post: receive,
    publishExit: (exitPid, _image, status) => {
      exits.set(exitPid, status);
      exited.resolve();
      exited = Promise.withResolvers<void>();
    },
    imageFields: () => ({}),
    terminationProvesQuiescence: true,
    tracing: () => false,
    wantsTestFault: () => false,
    fatal: (error) => {
      runtime.terminateAll();
      failure.reject(error);
    },
  });
  const kernelWorker: KernelDriver = new KernelDriver(
    {
      maxProcessPages: programMemoryPages(options.maxProgramMemoryBytes) ?? MAX_PAGES,
      enableSyscallLog: !!process.env.KERNEL_SYSCALL_LOG,
      publishTcpListeners: options.publishTcpListeners,
      // A kgpu display computer, as every computer is. This path runs ordinary
      // programs with no memory group, so no GPU worker can start: the
      // device is down and the kernel worker's down-mode timer completes
      // flips (Task 8a). The worker-thread path can run them grouped.
      kgpu: nodeKgpuConfig(undefined),
      forkResumeServiceWorker: createNodeForkResumeServiceWorker,
    },
    options.io ?? new NodePlatformIO(),
    {
      onProcessMemoryTarget: (memory, target) => memories?.observe(memory, target),
      onKernelFatal: (error) => {
        runtime.terminateAll();
        failure.reject(error);
      },
      onHostDiagnostic: (diagnostic) => { hostDiagnostics.push(diagnostic); },
      ...runtime.callbacks(),
    },
  );
  kernelWorker.setOutputCallbacks({
    onStdout: (data: Uint8Array) => {
      stdout += new TextDecoder().decode(data);
      stdoutChunks.push(new Uint8Array(data));
    },
    onStderr: (data: Uint8Array) => {
      stderr += new TextDecoder().decode(data);
    },
  });

  // An explicit root image boots the kernel-owned `/` in this mode too, the
  // same way the Node worker entry does; without one, `/` stays the raw host
  // filesystem of the `io` this mode was given.
  if (options.rootfsImage !== undefined) {
    const container = maybeDecompressImage(
      options.rootfsImage === "default"
        ? new Uint8Array(readFileSync(resolveRootfsArtifact().selectedPath))
        : options.rootfsImage instanceof Uint8Array
          ? options.rootfsImage
          : new Uint8Array(options.rootfsImage),
    );
    configureRootfsOverlayFromImage(kernelWorker, {
      image: { read: imageReadFromContainer(container), length: container.byteLength },
      nosuid: options.rootfsNosuid ?? false,
    });
  }
  await kernelWorker.init(kernelWasmBytes);
  memories = runtime.programs.openMemories({
    maxTotalBytes: options.maxProcessMemoryBytes ?? 4 * MAX_PAGES * WASM_PAGE_SIZE,
    forkCopy: options.forkCopy,
  });
  await options.onKernelReady?.(kernelWorker);

  const timer = setTimeout(() => failure.reject(new Error(
    `Program timed out after ${timeout}ms\n`
    + `stdout (tail): ${JSON.stringify(stdout.slice(-2000))}\n`
    + `stderr (tail): ${JSON.stringify(stderr.slice(-2000))}\n`
    + `host diagnostics: ${JSON.stringify(hostDiagnostics.slice(-20))}`,
  )), timeout);
  try {
    void runtime.spawn({
      type: "run_program", requestId: 1, program: loadProgramWasm(options.programPath), hear: false,
      order: encodeOwnerProgram({
        argv: options.argv ?? [options.programPath], env: options.env ?? [],
        cwd: options.cwd, uid: options.uid, gid: options.gid, groups: options.groups,
      }),
      stdin: options.stdinBytes ?? (options.stdin === undefined ? undefined : new TextEncoder().encode(options.stdin)),
    });
    const main = pid = await Promise.race([response.promise, failure.promise]);
    await options.onStarted?.(kernelWorker, main);
    while (!exits.has(main)) await Promise.race([exited.promise, failure.promise]);
    const totalLen = stdoutChunks.reduce((sum, c) => sum + c.length, 0);
    const stdoutBytes = new Uint8Array(totalLen);
    let offset = 0;
    for (const chunk of stdoutChunks) {
      stdoutBytes.set(chunk, offset);
      offset += chunk.length;
    }
    return {
      exitCode: exits.get(main)!,
      stdout,
      stderr,
      hostDiagnostics,
      stdoutBytes,
      ...(options.captureForkCount ? { forkCountSamples: await Promise.all(forkCountSamples) } : {}),
      ...(options.captureSpawnScratchStats
        ? { kernelMemoryPages: await memoryPagesOf(kernelWorker) } : {}),
    };
  } finally {
    clearTimeout(timer);
    // Other programs of the computer may still run.
    runtime.terminateAll();
  }
}
