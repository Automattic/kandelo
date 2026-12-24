/**
 * Test helper for running Wasm programs via CentralizedKernelWorker.
 *
 * By default, runs the kernel in a dedicated worker_thread via NodeKernelHost
 * for optimal performance. Falls back to main-thread mode when a custom
 * PlatformIO is provided (PlatformIO can't be serialized across threads).
 */
import { readFileSync, existsSync, mkdtempSync, mkdirSync } from "node:fs";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { CAPTURED_STDIO, CentralizedKernelWorker } from "../src/kernel-worker";
import { resolveBinary } from "../src/binary-resolver";
import { retryKernelEntryResult } from "../src/kernel-entry-retry";
import { NodePlatformIO } from "../src/platform/node";
import { NodeWorkerAdapter } from "../src/worker-adapter";
import { readThreadTlsRequirements, ThreadPageAllocator } from "../src/thread-allocator";
import { detectPtrWidth, extractHeapBase, WASM_PAGE_SIZE } from "../src/constants";
import {
  computeProcessMemoryLayout,
  createProcessMemory,
  type ForkAddressSpaceCopy,
  type ProcessMemoryLayout,
} from "../src/process-memory";
import {
  NodeKernelHost,
  resolveRootfsArtifact,
} from "../src/node-kernel-host";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { DEFAULT_MOUNT_SPEC } from "../src/vfs/default-mounts";
import { configureRootfsOverlayFromImage } from "../src/process-lifecycle";
import { imageReadFromContainer } from "../src/vfs/rootfs-lazy-archives";
import { maybeDecompressImage } from "../src/vfs/vfs-image-transport";
import {
  ensureDirRecursive,
  writeVfsBinary,
} from "../src/vfs/image-helpers";
import {
  ForkHostImportOwnerRuntime,
  type ForkHostImportOwnerWorker,
} from "../src/fork-host-import-runtime";
import { ForkExternrefProcessOwner } from "../src/fork-externref-process-owner";
import {
  ForkReplayGateCoordinator,
  observeForkReplayWorker,
} from "../src/fork-replay-gate";
import type { ForkExternrefGeneration } from "../src/fork-reference-broker";
import type { HostDiagnostic } from "../src/host-diagnostic";
import type { CentralizedWorkerInitMessage, CentralizedThreadInitMessage, WorkerToHostMessage } from "../src/worker-protocol";
import type { MachineUsage, PlatformIO } from "../src/types";
import type { MemoryGroupLaunch, MemoryGroupMachineOptions } from "../src/memory-group-launch";
import { nodeKgpuConfig } from "../src/kgpu-node";
import { createNodeForkResumeServiceWorker } from "../src/fork-resume-service-node";
import type { KgpuHostStatus } from "../src/kgpu/kgpu-host";
import type { DirectSyscallCount } from "../src/kernel-protocol-shared";
import type { SyscallTraceEvent } from "../src/kernel-worker";
import { ABI_SYSCALLS } from "../src/generated/abi";
import { groupedFixture, writeGroupedFixtureVariant } from "./support/grouped-fixture";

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
const SIGSEGV = 11;
const CH_TOTAL_SIZE = 72 + 65536;

function createSharedProcessMemory(
  ptrWidth: 4 | 8,
  initialPages: number,
  maximumPages: number,
): WebAssembly.Memory {
  if (ptrWidth === 8) {
    return new WebAssembly.Memory({
      initial: BigInt(initialPages) as any,
      maximum: BigInt(maximumPages) as any,
      shared: true,
      address: "i64",
    } as any);
  }
  return new WebAssembly.Memory({
    initial: initialPages,
    maximum: maximumPages,
    shared: true,
  });
}

function threadAllocatorForLayout(
  layout: ProcessMemoryLayout,
  ptrWidth: 4 | 8,
  programBytes: ArrayBuffer,
  reserveSlotStartPage?: (byteLength: number) => number,
): ThreadPageAllocator {
  return new ThreadPageAllocator({
    firstBasePage: layout.firstThreadBasePage,
    maxPageExclusive: layout.threadArenaEndPage,
    ptrWidth,
    reservedSlots: layout.threadSlotCount,
    tlsRequirements: readThreadTlsRequirements(programBytes),
    reserveSlotStartPage,
  });
}

function createFreshProcessMemory(
  programBytes: ArrayBuffer,
  ptrWidth: 4 | 8,
  reserveSlotStartPage?: (byteLength: number) => number,
  maximumPages: number = MAX_PAGES,
): {
  memory: WebAssembly.Memory;
  layout: ProcessMemoryLayout;
  threadAllocator: ThreadPageAllocator;
} {
  const heapBase = extractHeapBase(programBytes);
  const layout = computeProcessMemoryLayout({
    maxPages: maximumPages,
    ptrWidth,
    programBytes,
    heapBase,
  });
  const memory = createProcessMemory(ptrWidth, layout);
  new Uint8Array(memory.buffer, layout.channelOffset, CH_TOTAL_SIZE).fill(0);
  return {
    memory,
    layout,
    threadAllocator: threadAllocatorForLayout(layout, ptrWidth, programBytes, reserveSlotStartPage),
  };
}

function loadKernelWasm(): ArrayBuffer {
  const buf = readFileSync(resolveBinary("kernel.wasm"));
  return buf.buffer.slice(buf.byteOffset, buf.byteOffset + buf.byteLength);
}

function loadProgramWasm(path: string): ArrayBuffer {
  const buf = readFileSync(path);
  return buf.buffer.slice(buf.byteOffset, buf.byteOffset + buf.byteLength);
}


/** The memory group of a test display machine, in 64 KiB pages: room for
 * a KMS test program and the exec and spawn children some tests start. */
export const KGPU_DISPLAY_GROUP_PAGES = 4096;

/** Proxy for sending stdin data to the kernel when it runs in a worker_thread */
export interface KernelStdinProxy {
  appendStdinData(pid: number, data: Uint8Array): void;
}

export interface RunProgramOptions {
  /** Path to the .wasm program file */
  programPath: string;
  /** Optional pre-compiled module for programPath. */
  programModule?: WebAssembly.Module;
  /** Environment variables as KEY=VALUE strings */
  env?: string[];
  /** Program arguments */
  argv?: string[];
  /** Initial real/effective user ID. */
  uid?: number;
  /** Initial real/effective group ID. */
  gid?: number;
  /** The machine's memory-group budget (NodeKernelHost default when omitted). */
  memoryGroups?: MemoryGroupMachineOptions;
  /** Start the program in a memory group, as `NodeKernelHost.spawn` takes it. */
  memoryGroup?: MemoryGroupLaunch;
  /** Timeout in ms (default: 30000) */
  timeout?: number;
  /** Process memory ceiling for bounded allocation-failure tests. */
  maxPages?: number;
  /** Aggregate process-memory admission budget for allocation-path tests. */
  maxProcessMemoryBytes?: number;
  /** Fork address-space copy mode (NodeKernelHost default when omitted). */
  forkCopy?: ForkAddressSpaceCopy;
  /** Processors the machine reports (NodeKernelHost default when omitted). */
  cpuCount?: number;
  /** Memory and load the machine reports (the Node host's own when omitted). */
  machineUsage?: MachineUsage;
  /** Custom PlatformIO (defaults to NodePlatformIO).
   *  When provided, forces main-thread mode (PlatformIO can't be serialized). */
  io?: PlatformIO;
  /** Attach `TcpNetworkBackend` inside the kernel worker_thread so wasm
   *  programs can dial external hosts via real Node sockets. Worker-thread
   *  mode only — incompatible with `io`. */
  enableTcpNetwork?: boolean;
  /**
   * Map of virtual path → .wasm file path staged into the test rootfs for
   * exact-target exec. The map also remains available to spawn preflight.
   */
  execPrograms?: Map<string, string>;
  /** Data to provide on stdin (process will see EOF after this data) */
  stdin?: string;
  /** Binary data to provide on stdin (alternative to stdin string) */
  stdinBytes?: Uint8Array;
  /** Callback invoked after the process starts.
   *  Use this to call appendStdinData() for interactive stdin testing. */
  onStarted?: (kernelProxy: KernelStdinProxy, pid: number) => void | Promise<void>;
  /**
   * Main-thread harness hook invoked after process registration but before its
   * Worker starts. Supplying this forces main-thread mode so tests can attach
   * host devices that need direct access to `CentralizedKernelWorker` while
   * retaining the production-equivalent pthread/fork/exec worker wiring.
   */
  onKernelReady?: (
    kernelWorker: CentralizedKernelWorker,
    pid: number,
  ) => void | Promise<void>;
  /** If `true`, the helper queries `kernel_get_fork_count(pid)` whenever
   *  the running program creates a guest child and surfaces those live-parent
   *  snapshots on `RunProgramResult.forkCountSamples`. Used by the
   *  non-forking-spawn regression tests. Worker-thread mode uses live samples;
   *  main-thread fixtures still return the final value as `forkCount`. */
  captureForkCount?: boolean;
  /** Capture kernel-owned large-spawn retention and memory pages immediately
   * after program exit, before the dedicated kernel worker is destroyed. */
  captureSpawnScratchStats?: boolean;
  /** Use the canonical rootfs image in worker-thread mode. Defaults to true. */
  useDefaultRootfs?: boolean;
  /** Exact VFS image for tests that stage package runtime files. Overrides
   * `useDefaultRootfs`; omitted means the canonical image. */
  rootfsImage?: "default" | ArrayBuffer | Uint8Array;
  /**
   * Whether the `/` image mount is declared `nosuid` (worker-thread mode).
   * Omitted keeps `DEFAULT_MOUNT_SPEC`'s declaration.
   *
   * The kernel owns `/`, so this declaration travels with the boot as a
   * `rootfsMountSpec` rather than as a `VirtualPlatformIO` mount passed via
   * `io:` (which would also force main-thread mode). A test asserting set-ID
   * behaviour can therefore run where the product runs it.
   */
  rootfsNosuid?: boolean;
  /** Exact kernel wasm to boot (worker-thread mode). Omitted resolves the
   * kernel through the normal binary resolver. A caller that already holds
   * the kernel artifact — e.g. a build-time step that cannot rely on the
   * source-only program projection — passes it here to avoid resolution. */
  kernelWasmBytes?: ArrayBuffer | Uint8Array;
  /**
   * Launch the program as a KMS or GL launch is launched: in a memory group
   * (Rust GPU slice 6 ruling H10). Every test machine is a kgpu display
   * machine, as every machine is since the Rust GPU switch, and it refuses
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
  /** Read the kgpu GPU host's status (`NodeKernelHost.getGpuStatus`) after
   * the program exits, before the kernel worker is destroyed. Worker-thread
   * mode only. */
  captureGpuStatus?: boolean;
  /** Read the in-thread kernel's per-syscall counters
   * (`NodeKernelHost.getDirectSyscallCounts`) after the program exits.
   * Worker-thread mode only. */
  captureDirectSyscallCounts?: boolean;
  /** NodeKernelHost's `directSyscalls` (default on). Worker-thread mode only. */
  directSyscalls?: boolean;
  /** Record the kernel's syscall trace (`NodeKernelHost.subscribeSyscalls`)
   * from before the spawn through the program's own exit_group. Worker-thread
   * mode only. */
  captureSyscallTrace?: boolean;
  /** Observe process lifecycle events emitted by NodeKernelHost. Worker-thread mode only. */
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
   *  events while the worker-hosted parent still exists. Only populated when
   *  `captureForkCount: true` is set in worker-thread mode. */
  forkCountSamples?: bigint[];
  /** Final fork counter captured before main-thread-mode teardown. Main-thread
   *  test fixtures do not use the production host-owned reaping path. */
  forkCount?: bigint;
  kernelMemoryPages?: number;
  /** `captureGpuStatus`: the GPU host's status after exit; null on a
   * machine without one. */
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
// Worker-thread mode (default, fast path) — uses NodeKernelHost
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
  let stdinData: Uint8Array | undefined;
  if (options.stdinBytes != null) {
    stdinData = options.stdinBytes;
  } else if (options.stdin != null) {
    stdinData = new TextEncoder().encode(options.stdin);
  } else if (!options.onStarted) {
    stdinData = new Uint8Array();
  }

  // Default to mount-based VFS (rootfs.vfs at /, scratch dirs at /tmp etc.).
  // Tests that need raw host filesystem access opt out by passing
  // `io: new NodePlatformIO()` (which routes through `runOnMainThread` and
  // does not engage NodeKernelHost at all).
  const host = new NodeKernelHost({
    maxWorkers: 4,
    maxPages: options.maxPages,
    maxProcessMemoryBytes: options.maxProcessMemoryBytes,
    forkCopy: options.forkCopy,
    ...(options.directSyscalls === undefined ? {} : { directSyscalls: options.directSyscalls }),
    cpuCount: options.cpuCount,
    machineUsage: options.machineUsage,
    rootfsImage,
    rootfsMountSpec: options.rootfsNosuid === undefined
      ? undefined
      : DEFAULT_MOUNT_SPEC.map((mount) =>
        mount.path === "/" && mount.source === "image"
          ? { ...mount, nosuid: options.rootfsNosuid }
          : mount
      ),
    enableTcpNetwork: options.enableTcpNetwork,
    // Every machine is a kgpu display machine. A grouped run adds a memory
    // group, whose program gives the GPU worker the group's backing: the
    // worker runs over the null backend and its vblanks complete KMS flips
    // (Rust GPU slice 6 ruling H10).
    ...(options.memoryGroups === undefined ? {} : { memoryGroups: options.memoryGroups }),
    onStdout: (_pid: number, data: Uint8Array) => {
      stdout += new TextDecoder().decode(data);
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
        forkCountSamplePromises.push(host.getForkCount(capturedPid));
      }
      options.onProcessEvent?.(event);
    },
  });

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
  await host.init(kernelInitBytes);
  const syscallTrace: SyscallTraceEvent[] = [];
  const unsubscribeTrace = options.captureSyscallTrace
    ? host.subscribeSyscalls(event => { syscallTrace.push(event); })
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

  const exitPromise = host.spawn(programBytes, options.argv ?? [options.programPath], {
    env: options.env,
    uid: options.uid,
    gid: options.gid,
    stdin: stdinData,
    // A supplied module is the ordinary program's.
    programModule: display ? undefined : options.programModule,
    // The display launch asks the kernel for a GPU group of its own, as a
    // KMS computer's start command does with kandelo-memgroup.
    ...(display
      ? { memoryGroup: { create: { memoryBytes: KGPU_DISPLAY_GROUP_PAGES * 65536, gpu: true, name: 'display', mode: 0o777 }, joinExisting: true } }
      : options.memoryGroup === undefined ? {} : { memoryGroup: options.memoryGroup }),
    onStarted: onStartedWrapper,
  });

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
    if (options.captureGpuStatus || display) gpuStatus = await host.getGpuStatus();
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
      kernelMemoryPages = await host.getKernelMemoryPages();
    }
    if (options.captureDirectSyscallCounts) {
      directSyscallCounts = await host.getDirectSyscallCounts();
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

interface ForkReplayContext {
  fnPtr: number;
  argPtr: number;
  forkBufAddr: number;
}

async function runOnMainThread(options: RunProgramOptions): Promise<RunProgramResult> {
  const suppliedKernel = options.kernelWasmBytes;
  const kernelWasmBytes = suppliedKernel instanceof Uint8Array
    ? Uint8Array.from(suppliedKernel).buffer
    : suppliedKernel ?? loadKernelWasm();
  const programBytes = loadProgramWasm(options.programPath);
  const timeout = options.timeout ?? 30_000;
  const ptrWidth = detectPtrWidth(programBytes);

  let stdout = "";
  let stderr = "";
  const stdoutChunks: Uint8Array[] = [];
  const workers = new Map<number, ReturnType<NodeWorkerAdapter["createWorker"]>>();

  const io = options.io ?? new NodePlatformIO();
  const workerAdapter = new NodeWorkerAdapter();

  let resolveExit: (status: number) => void;
  let rejectExit: (err: Error) => void;
  const exitPromise = new Promise<number>((resolve, reject) => {
    resolveExit = resolve;
    rejectExit = reject;
  });

  const processProgramBytes = new Map<number, SharedArrayBuffer>();
  const processMemories = new Map<number, WebAssembly.Memory>();
  const processLayouts = new Map<number, ProcessMemoryLayout>();
  const threadAllocators = new Map<number, ThreadPageAllocator>();
  const processPtrWidths = new Map<number, 4 | 8>();
  const forkReplayContexts = new Map<number, ForkReplayContext>();
  const externrefProcessOwner = new ForkExternrefProcessOwner();
  const forkHostImportOwnerRuntime =
    new ForkHostImportOwnerRuntime(externrefProcessOwner);
  const externrefGenerations = new Map<number, ForkExternrefGeneration>();
  const processForkHostImports = new Map<number, ForkHostImportOwnerWorker>();
  let mainThreadForkCount: bigint | undefined;
  let kernelMemoryPages: number | undefined;

  let pid = 0;

  const releaseProcessReferenceOwner = (releasePid: number): void => {
    processForkHostImports.get(releasePid)?.close();
    processForkHostImports.delete(releasePid);
    const generation = externrefGenerations.get(releasePid);
    if (generation) {
      externrefProcessOwner.releaseGeneration(generation);
      externrefGenerations.delete(releasePid);
    }
  };

  // Callbacks close over this worker during construction. Fix its type so
  // callback result inference cannot recursively define the worker itself.
  const kernelWorker: CentralizedKernelWorker = new CentralizedKernelWorker(
    {
      maxWorkers: 4, dataBufferSize: 65536, useSharedMemory: true, enableSyscallLog: !!process.env.KERNEL_SYSCALL_LOG,
      // A kgpu display machine, as every machine is. This path runs ordinary
      // programs with no memory group, so no GPU worker can start: the
      // device is down and the kernel worker's down-mode timer completes
      // flips (Task 8a). The worker-thread path can run them grouped.
      kgpu: nodeKgpuConfig(undefined),
      forkResumeServiceWorker: createNodeForkResumeServiceWorker,
    },
    io,
    {
      onSpawn: async (_parentPid, childPid, program, envp) => {
        if (!kernelWorker.shouldLaunchPendingChild(childPid)) return 0;
        const childPtrWidth = detectPtrWidth(program.programBytes);
        const {
          memory: childMemory,
          layout: childLayout,
          threadAllocator: childThreadAllocator,
        } = createFreshProcessMemory(
          program.programBytes,
          childPtrWidth,
          (byteLength) => kernelWorker.reserveHostRegion(
            childPid,
            byteLength,
          ) / WASM_PAGE_SIZE,
          options.maxPages,
        );
        if (!kernelWorker.shouldLaunchPendingChild(childPid)) return 0;

        const childChannelOffset = childLayout.channelOffset;
        kernelWorker.registerProcess(childPid, childMemory, [childChannelOffset], {
          ptrWidth: childPtrWidth,
          brkBase: childLayout.brkBase,
          mmapBase: childLayout.mmapBase,
          maxAddr: childLayout.maxAddr,
        });

        const childGeneration = externrefProcessOwner.startGeneration(childPid);
        let childWorker: ReturnType<NodeWorkerAdapter["createWorker"]>;
        const childForkHostImports = forkHostImportOwnerRuntime.createWorker({
          pid: childPid,
          generationId: childGeneration.id,
          authorizeSender: () => {
            if (
              workers.get(childPid) !== childWorker
              || externrefGenerations.get(childPid) !== childGeneration
            ) {
              throw new Error(
                `stale centralized-test host-import sender for spawn pid=${childPid}`,
              );
            }
          },
        });
        const childInitData: CentralizedWorkerInitMessage = {
          type: "centralized_init",
          syscallSubmit: kernelWorker.syscallSubmitModules(),
          forkResumeStatus: kernelWorker.forkResumeStatus(),
          pid: childPid,
          programBytes: program.programBytes,
          programModule: program.programModule,
          memory: childMemory,
          channelOffset: childChannelOffset,
          secureExec: kernelWorker.processSecureExec(childPid),
          argv: program.argv,
          env: envp,
          ptrWidth: childPtrWidth,
          externrefGenerationId: childGeneration.id,
          forkHostImports: childForkHostImports.init,
        };

        try {
          childWorker = workerAdapter.createWorker(childInitData);
        } catch (error) {
          childForkHostImports.close();
          externrefProcessOwner.releaseGeneration(childGeneration);
          kernelWorker.deactivateProcess(childPid);
          throw error;
        }
        workers.set(childPid, childWorker);
        externrefGenerations.set(childPid, childGeneration);
        processForkHostImports.set(childPid, childForkHostImports);
        processProgramBytes.set(childPid, program.programBytes);
        processMemories.set(childPid, childMemory);
        processLayouts.set(childPid, childLayout);
        threadAllocators.set(childPid, childThreadAllocator);
        processPtrWidths.set(childPid, childPtrWidth);

        const finalizeSpawnWorkerError = (reason: unknown): void => {
          if (workers.get(childPid) !== childWorker) return;
          const message = reason instanceof Error ? reason.message : String(reason);
          stderr += `[spawn child ${childPid}] ${message}\n`;
          try { kernelWorker.notifyHostProcessCrashed(childPid, "workerLost"); } catch { /* best-effort */ }
          try { kernelWorker.deactivateProcess(childPid); } catch { /* best-effort */ }
          workers.delete(childPid);
          processProgramBytes.delete(childPid);
          processMemories.delete(childPid);
          processLayouts.delete(childPid);
          threadAllocators.delete(childPid);
          processPtrWidths.delete(childPid);
          releaseProcessReferenceOwner(childPid);
          childWorker.terminate().catch(() => {});
        };
        childWorker.on("error", finalizeSpawnWorkerError);
        childWorker.on("message", (msg: unknown) => {
          const message = msg as WorkerToHostMessage;
          if (message.type === "error" && message.pid === childPid) {
            finalizeSpawnWorkerError(message.message);
          } else if (message.type === "fork_host_import") {
            childForkHostImports.dispatch(message.wake);
          } else if (message.type === "fork_resume_connect") {
            kernelWorker.connectForkResume(message);
          }
        });
        return 0;
      },
      onFork: async ({
        parentPid,
        childPid,
        mode,
        parentMemory,
        continuation,
      }) => {
        const parentBuf = new Uint8Array(parentMemory.buffer);
        const parentPages = Math.ceil(parentBuf.byteLength / 65536);
        const childLayout = processLayouts.get(parentPid);
        if (!childLayout) throw new Error(`Unknown layout for parent pid ${parentPid}`);
        const parentPtrWidth = processPtrWidths.get(parentPid) ?? ptrWidth;
        const childMemory = createSharedProcessMemory(
          parentPtrWidth,
          parentPages,
          childLayout.maximumPages,
        );
        new Uint8Array(childMemory.buffer).set(parentBuf);

        const childChannelOffset = childLayout.channelOffset;
        new Uint8Array(childMemory.buffer, childChannelOffset, CH_TOTAL_SIZE).fill(0);

        // Same as the Node host's fork launch: the fork callback can run
        // while another kernel entry is active, so registration and
        // inheritance wait for it rather than failing the fork with a
        // reentrancy error ("Cannot fork" in the guest).
        await retryKernelEntryResult(() =>
          kernelWorker.registerProcess(childPid, childMemory, [childChannelOffset], {
            ptrWidth: parentPtrWidth,
            maxAddr: childLayout.maxAddr,
            mmapBase: childLayout.mmapBase,
          inheritedThreadSlot: continuation.slot,
          }));
        await retryKernelEntryResult(() =>
          kernelWorker.inheritProcessSharedMappings(parentPid, childPid));

        const activeForkBufAddr = continuation.forkBufAddr;
        const parentForkReplayContext = forkReplayContexts.get(parentPid);
        const forkReplayContext: ForkReplayContext | undefined =
          continuation.kind === "thread"
          ? {
              fnPtr: continuation.fnPtr,
              argPtr: continuation.argPtr,
              forkBufAddr: activeForkBufAddr,
            }
          : parentForkReplayContext
            ? { ...parentForkReplayContext, forkBufAddr: activeForkBufAddr }
            : undefined;
        const forkBufAddr = activeForkBufAddr;
        const forkReplay = new ForkReplayGateCoordinator(
          `centralized test fork child pid=${childPid}`,
        );

        const parentProgram = processProgramBytes.get(parentPid)!;
        const parentGeneration = externrefGenerations.get(parentPid);
        if (!parentGeneration) {
          throw new Error(
            `Unknown externref generation for fork parent pid ${parentPid}`,
          );
        }
        const childGeneration =
          externrefProcessOwner.forkGenerationFromContinuation(
            parentGeneration,
            childPid,
            parentMemory,
            parentPtrWidth,
            forkBufAddr,
            `centralized test fork child pid=${childPid}`,
          ).generation;
        let childWorker:
          ReturnType<NodeWorkerAdapter["createWorker"]>;
        const childForkHostImports = forkHostImportOwnerRuntime.createWorker({
          pid: childPid,
          generationId: childGeneration.id,
          authorizeSender: () => {
            if (
              workers.get(childPid) !== childWorker
              || externrefGenerations.get(childPid) !== childGeneration
            ) {
              throw new Error(
                `stale centralized-test host-import sender for pid=${childPid}`,
              );
            }
          },
        });

        const childInitData: CentralizedWorkerInitMessage = {
          type: "centralized_init",
          syscallSubmit: kernelWorker.syscallSubmitModules(),
          forkResumeStatus: kernelWorker.forkResumeStatus(),
          pid: childPid,
          programBytes: parentProgram,
          memory: childMemory,
          channelOffset: childChannelOffset,
          secureExec: kernelWorker.processSecureExec(childPid),
          isForkChild: true,
          forkMode: mode,
          forkBufAddr,
          forkReplayGate: forkReplay.gate,
          forkChildThreadFnPtr: forkReplayContext?.fnPtr,
          forkChildThreadArgPtr: forkReplayContext?.argPtr,
          ptrWidth: parentPtrWidth,
          externrefGenerationId: childGeneration.id,
          forkHostImports: childForkHostImports.init,
        };

        try {
          childWorker = workerAdapter.createWorker(childInitData);
        } catch (error) {
          childForkHostImports.close();
          externrefProcessOwner.releaseGeneration(childGeneration);
          throw error;
        }
        workers.set(childPid, childWorker);
        externrefGenerations.set(childPid, childGeneration);
        processForkHostImports.set(childPid, childForkHostImports);
        processProgramBytes.set(childPid, parentProgram);
        processMemories.set(childPid, childMemory);
        processLayouts.set(childPid, childLayout);
        threadAllocators.set(childPid, threadAllocatorForLayout(
          childLayout,
          parentPtrWidth,
          parentProgram,
          (byteLength) => kernelWorker.reserveHostRegion(
            childPid,
            byteLength,
          ) / WASM_PAGE_SIZE,
        ));
        processPtrWidths.set(childPid, parentPtrWidth);
        if (forkReplayContext) forkReplayContexts.set(childPid, forkReplayContext);
        const finalizeChildWorkerError = (reason: unknown): void => {
          // Match the production hosts: an unexpected worker failure is a
          // signal-style process death, not an unregister that makes the
          // child disappear while its parent remains blocked in waitpid().
          // The worker identity guard also prevents a late event from an old
          // generation tearing down a replacement process after exec.
          if (workers.get(childPid) !== childWorker) return;
          const message = reason instanceof Error ? reason.message : String(reason);
          stderr += `[fork child ${childPid}] ${message}\n`;
          try { kernelWorker.notifyHostProcessCrashed(childPid, "workerLost"); } catch { /* best-effort */ }
          try { kernelWorker.deactivateProcess(childPid); } catch { /* best-effort */ }
          workers.delete(childPid);
          processProgramBytes.delete(childPid);
          processMemories.delete(childPid);
          processLayouts.delete(childPid);
          threadAllocators.delete(childPid);
          processPtrWidths.delete(childPid);
          forkReplayContexts.delete(childPid);
          releaseProcessReferenceOwner(childPid);
          childWorker.terminate().catch(() => {});
        };
        childWorker.on("error", finalizeChildWorkerError);
        childWorker.on("message", (msg: unknown) => {
          const m = msg as WorkerToHostMessage;
          if (m.type === "error" && m.pid === childPid) {
            finalizeChildWorkerError(m.message);
          } else if (m.type === "fork_host_import") {
            childForkHostImports.dispatch(m.wake);
          } else if (m.type === "fork_resume_connect") {
            kernelWorker.connectForkResume(m);
          }
        });
        observeForkReplayWorker(
          forkReplay,
          childWorker,
          childPid,
          () => workers.get(childPid) === childWorker,
        );

        try {
          await forkReplay.waitUntilReady();
          if (workers.get(childPid) !== childWorker) {
            throw new Error(
              `Fork child ${childPid} changed generation before replay commit`,
            );
          }
          if (!kernelWorker.shouldLaunchPendingChild(childPid)) {
            throw new Error(`Fork child ${childPid} exited before replay commit`);
          }
          // Match the real Node/browser host: the parent cannot observe the
          // child until replay has reached the inherited fork import and this
          // separate commit wakes that exact Worker generation.
          forkReplay.commit();
          return [childChannelOffset];
        } catch (error) {
          forkReplay.cancel(error);
          if (workers.get(childPid) === childWorker) {
            workers.delete(childPid);
            processProgramBytes.delete(childPid);
            processMemories.delete(childPid);
            processLayouts.delete(childPid);
            threadAllocators.delete(childPid);
            processPtrWidths.delete(childPid);
            forkReplayContexts.delete(childPid);
            releaseProcessReferenceOwner(childPid);
          }
          childWorker.terminate().catch(() => {});
          throw error;
        }
      },
      onExec: async (request) => {
        const {
          pid: execPid,
          targetBytes: newProgramBytes,
          targetModule: newProgramModule,
          argv,
          envp,
        } = request;
        const newPtrWidth = detectPtrWidth(newProgramBytes);
        const sourcePtrWidth = processPtrWidths.get(execPid) ?? newPtrWidth;
        const metadataResult = kernelWorker.validateExecMetadata(argv, envp, sourcePtrWidth);
        if (metadataResult < 0) return metadataResult;

        const {
          memory: newMemory,
          layout: newLayout,
          threadAllocator: newThreadAllocator,
        } = createFreshProcessMemory(
          newProgramBytes,
          newPtrWidth,
          (byteLength) => kernelWorker.reserveHostRegion(
            execPid,
            byteLength,
          ) / WASM_PAGE_SIZE,
          options.maxPages,
        );
        const newChannelOffset = newLayout.channelOffset;

        const addressSpaceResult = kernelWorker.prepareAddressSpaceForExec(execPid);
        if (addressSpaceResult < 0) return addressSpaceResult;
        const oldMemory = processMemories.get(execPid);
        if (!oldMemory) {
          throw new Error(`Unknown process memory for exec pid ${execPid}`);
        }
        let replacementWorker: ReturnType<NodeWorkerAdapter["createWorker"]> | undefined;
        let replacementGeneration: ForkExternrefGeneration | undefined;
        let replacementForkHostImports: ForkHostImportOwnerWorker | undefined;
        let launchPlanState: "ready" | "discarded" | "started" = "ready";
        return {
          onCommitFailure: () => {
            if (launchPlanState !== "ready") return;
            launchPlanState = "discarded";
          },
          startAfterCommit: async () => {
            if (launchPlanState !== "ready") {
              throw new Error(
                `Centralized-test exec plan for pid ${execPid} was already consumed`,
              );
            }
            launchPlanState = "started";
            try {
              const transition = kernelWorker.takeCommittedExecTransition(
                execPid,
                oldMemory,
              );
              const secureExec = transition.secureExec;
              kernelWorker.prepareProcessForExec(execPid, oldMemory);
              const previousGeneration = externrefGenerations.get(execPid);
              if (!previousGeneration) {
                throw new Error(
                  `Unknown externref generation for exec pid ${execPid}`,
                );
              }
              replacementGeneration =
                externrefProcessOwner.replaceGeneration(previousGeneration);
              externrefGenerations.set(execPid, replacementGeneration);

              if (transition.addressSpaceResult < 0) {
                throw new Error("failed to detach the discarded address space");
              }

              const oldWorker = workers.get(execPid);
              processForkHostImports.get(execPid)?.close();
              processForkHostImports.delete(execPid);
              if (oldWorker) {
                await oldWorker.terminate().catch(() => {});
                workers.delete(execPid);
              }
              if (kernelWorker.finalizeExecHandoffTermination(execPid) > 0) {
                externrefProcessOwner.releaseGeneration(replacementGeneration);
                externrefGenerations.delete(execPid);
                replacementGeneration = undefined;
                return 0;
              }

              kernelWorker.registerProcess(execPid, newMemory, [newChannelOffset], {
                preserveProcessState: true,
                ptrWidth: newPtrWidth,
                metadataPtrWidth: sourcePtrWidth,
                brkBase: newLayout.brkBase,
                mmapBase: newLayout.mmapBase,
                maxAddr: newLayout.maxAddr,
                argv,
                env: envp,
              });
              processProgramBytes.set(execPid, newProgramBytes);
              processMemories.set(execPid, newMemory);
              processLayouts.set(execPid, newLayout);
              threadAllocators.set(execPid, newThreadAllocator);
              processPtrWidths.set(execPid, newPtrWidth);
              forkReplayContexts.delete(execPid);

              replacementForkHostImports =
                forkHostImportOwnerRuntime.createWorker({
                  pid: execPid,
                  generationId: replacementGeneration.id,
                  authorizeSender: () => {
                    if (
                      !replacementWorker
                      || workers.get(execPid) !== replacementWorker
                      || externrefGenerations.get(execPid)
                        !== replacementGeneration
                    ) {
                      throw new Error(
                        `stale centralized-test host-import sender for exec pid=${execPid}`,
                      );
                    }
                  },
                });
              const initData: CentralizedWorkerInitMessage = {
                type: "centralized_init",
                syscallSubmit: kernelWorker.syscallSubmitModules(),
                forkResumeStatus: kernelWorker.forkResumeStatus(),
                pid: execPid,
                programBytes: newProgramBytes,
                programModule: newProgramModule,
                memory: newMemory,
                channelOffset: newChannelOffset,
                secureExec,
                argv,
                env: envp,
                ptrWidth: newPtrWidth,
                externrefGenerationId: replacementGeneration.id,
                forkHostImports: replacementForkHostImports.init,
              };

              replacementWorker = workerAdapter.createWorker(initData);
              workers.set(execPid, replacementWorker);
              processForkHostImports.set(execPid, replacementForkHostImports);
              replacementWorker.on("error", (err: Error) => {
                console.error(`[exec] worker error for pid ${execPid}:`, err);
              });
              replacementWorker.on("message", (msg: unknown) => {
                const m = msg as WorkerToHostMessage;
                if (m.type === "fork_host_import") {
                  replacementForkHostImports?.dispatch(m.wake);
                } else if (m.type === "fork_resume_connect") {
                  kernelWorker.connectForkResume(m);
                }
              });
              kernelWorker.finishProcessExecHandoff(execPid);
              return 0;
            } catch (err) {
              replacementForkHostImports?.close();
              try { kernelWorker.prepareProcessForExec(execPid); } catch { /* best-effort */ }
              if (replacementWorker && workers.get(execPid) !== replacementWorker) {
                await replacementWorker.terminate().catch(() => {});
              }
              const currentWorker = workers.get(execPid);
              if (currentWorker) {
                await currentWorker.terminate().catch(() => {});
                workers.delete(execPid);
              }
              try { kernelWorker.notifyHostProcessCrashed(execPid, "workerLost"); } catch { /* best-effort */ }
              try { kernelWorker.deactivateProcess(execPid); } catch { /* best-effort */ }
              processProgramBytes.delete(execPid);
              processMemories.delete(execPid);
              processLayouts.delete(execPid);
              threadAllocators.delete(execPid);
              processPtrWidths.delete(execPid);
              forkReplayContexts.delete(execPid);
              releaseProcessReferenceOwner(execPid);
              const message = err instanceof Error ? err.message : String(err);
              stderr += `[exec] post-commit transition failed: ${message}\n`;
              if (execPid === pid) resolveExit(128 + SIGSEGV);
              return 0;
            }
          },
        };
      },
      onClone: async (attachment) => {
        const {
          pid: clonePid,
          tid,
          fnPtr,
          argPtr,
          stackPtr,
          tlsPtr,
          ctidPtr,
          memory,
        } = attachment;
        const threadAllocator = threadAllocators.get(clonePid);
        if (!threadAllocator) throw new Error(`Unknown thread allocator for pid ${clonePid}`);
        const clonePtrWidth = processPtrWidths.get(clonePid) ?? ptrWidth;
        const processChannelOffset = processLayouts.get(clonePid)?.channelOffset;
        if (processChannelOffset === undefined) {
          throw new Error(`Unknown process channel for pid ${clonePid}`);
        }
        const alloc = threadAllocator.allocate(memory);
        try {
          kernelWorker.attachThreadChannel(attachment, alloc.channelOffset, alloc.slotByteLength);
        } catch (err) {
          threadAllocator.free(alloc.basePage);
          throw err;
        }
        const processGeneration = externrefGenerations.get(clonePid);
        if (!processGeneration) {
          threadAllocator.free(alloc.basePage);
          throw new Error(
            `Unknown externref generation for pthread pid ${clonePid}`,
          );
        }
        let threadWorker: ReturnType<NodeWorkerAdapter["createWorker"]>;
        let threadWorkerLive = true;
        const threadForkHostImports = forkHostImportOwnerRuntime.createWorker({
          pid: clonePid,
          generationId: processGeneration.id,
          authorizeSender: () => {
            if (
              !threadWorkerLive
              || externrefGenerations.get(clonePid) !== processGeneration
            ) {
              throw new Error(
                `stale centralized-test pthread host-import sender `
                + `for pid=${clonePid} tid=${tid}`,
              );
            }
          },
        });

        const threadInitData: CentralizedThreadInitMessage = {
          type: "centralized_thread_init",
          syscallSubmit: kernelWorker.syscallSubmitModules(),
          forkResumeStatus: kernelWorker.forkResumeStatus(),
          pid: clonePid,
          tid,
          programBytes: processProgramBytes.get(clonePid)!,
          memory,
          processChannelOffset,
          channelOffset: alloc.channelOffset,
          secureExec: kernelWorker.processSecureExec(clonePid),
          fnPtr,
          argPtr,
          stackPtr,
          tlsPtr,
          ctidPtr,
          tls: alloc.tls,
          ptrWidth: clonePtrWidth,
          externrefGenerationId: processGeneration.id,
          forkHostImports: threadForkHostImports.init,
        };

        try {
          threadWorker = workerAdapter.createWorker(threadInitData);
        } catch (error) {
          threadWorkerLive = false;
          threadForkHostImports.close();
          threadAllocator.free(alloc.basePage);
          throw error;
        }
        threadWorker.on("message", (msg: unknown) => {
          const m = msg as WorkerToHostMessage;
          if (m.type === "thread_exit") {
            threadWorkerLive = false;
            threadForkHostImports.close();
            threadAllocator.free(alloc.basePage);
            threadWorker.terminate().catch(() => {});
          } else if (m.type === "fork_host_import") {
            threadForkHostImports.dispatch(m.wake);
          } else if (m.type === "fork_resume_connect") {
            kernelWorker.connectForkResume(m);
          }
        });
        threadWorker.on("error", () => {
          threadWorkerLive = false;
          threadForkHostImports.close();
          kernelWorker.notifyThreadExit(clonePid, tid);
          kernelWorker.removeChannel(clonePid, alloc.channelOffset);
          threadAllocator.free(alloc.basePage);
        });

      },
      onExit: (exitPid, exitStatus) => {
        if (exitPid === pid) {
          processProgramBytes.delete(exitPid);
          processMemories.delete(exitPid);
          processLayouts.delete(exitPid);
          threadAllocators.delete(exitPid);
          processPtrWidths.delete(exitPid);
          forkReplayContexts.delete(exitPid);
          releaseProcessReferenceOwner(exitPid);
          const w = workers.get(exitPid);
          if (w) {
            w.terminate().catch(() => {});
            workers.delete(exitPid);
          }
          resolveExit(exitStatus);
        } else {
          // WHY: onExit runs as a protocol-publication effect. Its kernel
          // capability is revoked, but the entry gate is still draining that
          // effect batch, so a nested export is correctly rejected as
          // reentrant. Move child deactivation to the next fresh host turn,
          // like the production Node and browser teardown paths do after
          // their worker-quiescence await. A macrotask, not a microtask: a
          // microtask can still run while another export's effects drain
          // (seen when a parent execs right after reaping the child).
          setTimeout(() => {
            try {
              kernelWorker.deactivateProcess(exitPid);
              processProgramBytes.delete(exitPid);
              processMemories.delete(exitPid);
              processLayouts.delete(exitPid);
              threadAllocators.delete(exitPid);
              processPtrWidths.delete(exitPid);
              forkReplayContexts.delete(exitPid);
              releaseProcessReferenceOwner(exitPid);
              const w = workers.get(exitPid);
              if (w) {
                w.terminate().catch(() => {});
                workers.delete(exitPid);
              }
            } catch (error) {
              rejectExit(
                error instanceof Error ? error : new Error(String(error)),
              );
            }
          }, 0);
        }
      },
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
      imageRead: imageReadFromContainer(container),
      imageLength: container.byteLength,
      foreignPrefixes: [],
      nosuid: options.rootfsNosuid ?? false,
    });
  }
  await kernelWorker.init(kernelWasmBytes);
  pid = kernelWorker.createProcess(CAPTURED_STDIO);

  const {
    memory,
    layout,
    threadAllocator,
  } = createFreshProcessMemory(
    programBytes,
    ptrWidth,
    (byteLength) => kernelWorker.reserveHostRegion(
      pid,
      byteLength,
    ) / WASM_PAGE_SIZE,
    options.maxPages,
  );
  const channelOffset = layout.channelOffset;

  kernelWorker.registerProcess(pid, memory, [channelOffset], {
    ptrWidth,
    brkBase: layout.brkBase,
    mmapBase: layout.mmapBase,
    maxAddr: layout.maxAddr,
  });
  kernelWorker.setCredentials(pid, { uid: options.uid, gid: options.gid });
  // The production spawn's step: the kernel holds what the process runs.
  const attached = kernelWorker.attachProgram(pid, {
    bytes: new Uint8Array(programBytes),
    name: options.argv?.[0] || options.programPath,
  });
  if (attached < 0) {
    throw new Error(`attachProgram(pid=${pid}) failed: errno ${-attached}`);
  }
  // Query before stdin is installed, as the Node and browser worker entries
  // do: delivering stdin wakes blocked readers through a deferred effect, and
  // a synchronous kernel query must not run while that effect is queued.
  const secureExec = kernelWorker.processSecureExec(pid);
  const programImage = kernelWorker.wasmModules.sharedProgramImage(programBytes);
  processProgramBytes.set(pid, programImage);
  processMemories.set(pid, memory);
  processLayouts.set(pid, layout);
  threadAllocators.set(pid, threadAllocator);
  processPtrWidths.set(pid, ptrWidth);

  kernelWorker.installHostStdinPipe(pid);
  if (options.stdinBytes != null) {
    kernelWorker.setStdinData(pid, options.stdinBytes);
  } else if (options.stdin != null) {
    kernelWorker.setStdinData(pid, new TextEncoder().encode(options.stdin));
  }

  if (options.onKernelReady) {
    await options.onKernelReady(kernelWorker, pid);
  }

  const mainGeneration = externrefProcessOwner.startGeneration(pid);
  externrefGenerations.set(pid, mainGeneration);
  let mainWorker: ReturnType<NodeWorkerAdapter["createWorker"]>;
  const mainForkHostImports = forkHostImportOwnerRuntime.createWorker({
    pid,
    generationId: mainGeneration.id,
    authorizeSender: () => {
      if (
        workers.get(pid) !== mainWorker
        || externrefGenerations.get(pid) !== mainGeneration
      ) {
        throw new Error(
          `stale centralized-test host-import sender for pid=${pid}`,
        );
      }
    },
  });
  const initData: CentralizedWorkerInitMessage = {
    type: "centralized_init",
    syscallSubmit: kernelWorker.syscallSubmitModules(),
    forkResumeStatus: kernelWorker.forkResumeStatus(),
    pid,
    programBytes: programImage,
    memory,
    channelOffset,
    secureExec,
    env: options.env,
    argv: options.argv ?? [options.programPath],
    ptrWidth,
    externrefGenerationId: mainGeneration.id,
    forkHostImports: mainForkHostImports.init,
  };

  try {
    mainWorker = workerAdapter.createWorker(initData);
  } catch (error) {
    mainForkHostImports.close();
    externrefProcessOwner.releaseGeneration(mainGeneration);
    externrefGenerations.delete(pid);
    throw error;
  }
  workers.set(pid, mainWorker);
  processForkHostImports.set(pid, mainForkHostImports);

  if (options.onStarted) {
    await options.onStarted(kernelWorker, pid);
  }

  const timer = setTimeout(() => {
    for (const [, w] of workers) w.terminate().catch(() => {});
    for (const livePid of [...externrefGenerations.keys()]) {
      releaseProcessReferenceOwner(livePid);
    }
    rejectExit(new Error(`Program timed out after ${timeout}ms`));
  }, timeout);

  mainWorker.on("error", (err: Error) => {
    clearTimeout(timer);
    releaseProcessReferenceOwner(pid);
    rejectExit(err);
  });

  // The worker posts {type:"error"} from its top-level catch (e.g. ABI
  // mismatch, instantiate failure). Without a handler here the test would
  // wait for an "exit" message that's never coming and look like a 5s/30s
  // timeout instead of surfacing the real error. Reject the exit promise
  // so the failure shows the kernel's diagnostic verbatim.
  mainWorker.on("message", (msg: unknown) => {
    const m = msg as WorkerToHostMessage;
    if (m.type === "error" && m.pid === pid) {
      clearTimeout(timer);
      for (const [, w] of workers) w.terminate().catch(() => {});
      releaseProcessReferenceOwner(pid);
      rejectExit(new Error(m.message));
    } else if (m.type === "fork_host_import") {
      mainForkHostImports.dispatch(m.wake);
    } else if (m.type === "fork_resume_connect") {
      kernelWorker.connectForkResume(m);
    }
  });

  const exitCode = await exitPromise;
  clearTimeout(timer);
  // WHY: onExit is a detached protocol-publication callback. A result-bearing
  // kernel query there would be rejected as reentrant, while unregister would
  // merely queue and could retire the zombie before its counter is observed.
  // The resolved promise resumes only after that detached stack has unwound,
  // so capture first from this fresh caller root. Always request unregister
  // even if a broken counter query exposes a separate lifecycle failure.
  try {
    if (options.captureForkCount) {
      mainThreadForkCount = kernelWorker.getForkCount(pid);
    }
  } finally {
    kernelWorker.unregisterProcess(pid);
  }
  if (options.captureSpawnScratchStats) {
    kernelMemoryPages = kernelWorker.getKernelMemoryPages();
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
    hostDiagnostics: [],
    stdoutBytes,
    forkCount: mainThreadForkCount,
    kernelMemoryPages,
  };
}
