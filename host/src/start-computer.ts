/**
 * How a kernel Worker starts a computer. The steps are the same on both hosts,
 * and {@link ComputerPlatform} has what only one of them can give. The kernel
 * decides what a setting means (`computer-start.ts`).
 */
import type { SharedToOwner, StderrMessage, StdoutMessage } from "./kernel-protocol-shared";
import { CentralizedKernelWorker } from "./kernel-worker";
import type { MemoryGroupMachineOptions } from "./memory-group-launch";
import type { RemoteSegmentInit } from "./networking/remote-segment-port";
import { ServiceNetwork } from "./networking/service-network";
import type { ForkAddressSpaceCopy } from "./process-memory";
import type { ProcessMemories, ProcessMemoriesOptions } from "./process-memories";
import { configureRootfsOverlayFromImage } from "./process-lifecycle";
import { releaseBytes } from "./program-bytes";
import type { LaunchedImage } from "./program-launcher";
import type { ProgramRuntime } from "./program-runtime";
import { SupervisedWorkerAdapter } from "./supervised-worker-adapter";
import type { KernelConfig, PlatformIO } from "./types";
import type { ClosedLazyAsset } from "./vfs/closed-lazy-assets";
import type { LazyPrepare } from "./vfs/deferred-fetch";
import type { DiskDirectory } from "./vfs/disk-files";
import type { ImageIntegrity } from "./vfs/image-integrity";
import type { LazyFetch } from "./vfs/lazy-download-event";
import type { ResolvedStore } from "./vfs/resolved-store";
import type { SavedDiskSource } from "./vfs/saved-computer";

/** From the page or embedder to the kernel Worker. */
export interface StartMessage<Port, Platform> {
  type: "init";
  kernelWasmBytes: ArrayBuffer;
  /**
   * The kernel Worker's end of its channel to the Worker supervisor, which
   * owns every process and pthread Worker (worker-supervisor.ts).
   */
  supervisorPort: Port;
  /** Tell of each program that starts in a process, from the first one on. */
  observeProcessGenerations?: boolean;
  /** The session with other computers. Its port belongs to this Worker now. */
  remoteNetwork?: RemoteSegmentInit;
  /** Ignore set-user-ID and set-group-ID bits of the computer's files. */
  rootfsNosuid?: boolean;
  lazyFiles: LazyFileAddresses;
  savedComputer?: {
    /** An absolute path on Node.js, a name in a browser. */
    name: string;
    /** It is an error if it is not there. */
    mustExist?: boolean;
    disk?: SavedDiskSource;
  };
  config: ComputerConfig;
  /** What only this platform knows. */
  platform: Platform;
}

/** Where the files are that an image names but does not carry. */
export interface LazyFileAddresses {
  /** Relative addresses in the image begin here. */
  urlBase?: string;
  /**
   * Where this deployment serves addresses that the image records, if that is
   * somewhere else (hashed asset names, or an image-owned scheme such as
   * `kandelo-lazy:`). Consulted first. The image's address is canonical and
   * nothing rewrites it; this is transport policy, so it travels as data.
   */
  urlMap?: Readonly<Record<string, string>>;
  /**
   * Where this deployment serves package members (ends in `/`). Every address
   * in the image-owned grammar (`binaries/programs/...` or
   * `kandelo-lazy:programs/...`) resolves to its member path under it.
   * Consulted after `urlMap`.
   */
  assetDirectory?: string;
  /** All of these files. Nothing else is fetched. */
  closedAssets?: ClosedLazyAsset[];
}

/** Settings that both hosts have. */
export interface ComputerConfig {
  memoryGroups?: MemoryGroupMachineOptions;
  maxWorkers: number;
  /** The most memory a process may have, in pages. */
  maxMemoryPages?: number;
  /**
   * What all processes may use together. A program that grows its memory by
   * itself can exceed it until the next one starts.
   */
  maxProcessMemoryBytes: number;
  /** The most memory the kernel itself may have, in pages. */
  kernelMaxPages?: number;
  rootfsMetadataBytes?: number;
  /** How a fork copies its parent's memory. Defaults to `"sparse"`. */
  forkCopy?: ForkAddressSpaceCopy;
  directSyscalls?: boolean;
  /** Threads that a program can have if it does not say. */
  defaultThreadSlots?: number;
  exchange?: KernelConfig["exchange"];
}

export interface ComputerPlatform {
  /** The channel to the Worker supervisor (`StartMessage.supervisorPort`). */
  readonly supervisor: ConstructorParameters<typeof SupervisedWorkerAdapter>[0];
  /** Its network is this platform's way out of the computer. */
  readonly io: PlatformIO;
  /** Settings of the kernel Worker that only this platform has. */
  readonly config: Partial<KernelConfig>;
  /** The image's bytes, or null if the disk of a saved computer has them.
   * Absent if the computer uses the host's files. */
  readonly image?: { read(at: number, into: Uint8Array): number; length: number; integrity?: ImageIntegrity } | null;
  /** How this platform fetches a file that the image names. */
  readonly fetchLazyFile?: LazyFetch;
  readonly prepareLazyFile?: LazyPrepare;
  /** Keeps fetched files outside of memory. */
  readonly resolvedStore?: ResolvedStore;
  readonly memories: Pick<ProcessMemoriesOptions, "createMemoryAsync" | "pressCollector">;
  /** The rest of the Worker uses these from now on. */
  made(parts: { kernel: CentralizedKernelWorker; workers: SupervisedWorkerAdapter; services: ServiceNetwork }): void;
  openedMemories(memories: ProcessMemories): void;
  /** The kernel runs. A saved computer has no files yet. */
  kernelStarted?(kernel: CentralizedKernelWorker): void;
  /** The folder with a saved computer's disk. */
  disk?(): DiskDirectory | Promise<DiskDirectory>;
  /** The computer has its files, and no program has started. */
  filesReady?(kernel: CentralizedKernelWorker): void | Promise<void>;
  fatal(error: Error): void;
  post(message: SharedToOwner | StdoutMessage | StderrMessage): void;
}

/** Start the computer. A program can start once this resolves. */
export async function startComputer<Image extends LaunchedImage>(
  message: StartMessage<unknown, unknown>, runtime: ProgramRuntime<Image>, platform: ComputerPlatform,
): Promise<void> {
  const { config, lazyFiles, savedComputer } = message;
  const { io, image, post } = platform;
  if (message.observeProcessGenerations === true) runtime.observe();
  runtime.creators.assertOpen("kernel initialization");

  // Process and pthread Workers belong to the Worker supervisor, the kernel
  // Worker's sibling (worker-supervisor.ts).
  const workers = new SupervisedWorkerAdapter(platform.supervisor);
  const services = io.network = new ServiceNetwork(io.network);
  let memories: ProcessMemories | undefined;
  const kernel = new CentralizedKernelWorker({
    maxWorkers: config.maxWorkers,
    dataBufferSize: 65536,
    useSharedMemory: true,
    maxProcessPages: config.maxMemoryPages,
    defaultThreadSlots: config.defaultThreadSlots,
    kernelMaxPages: config.kernelMaxPages,
    rootfsMetadataBytes: config.rootfsMetadataBytes,
    directSyscalls: config.directSyscalls,
    memoryGroups: config.memoryGroups,
    exchange: config.exchange,
    ...platform.config,
  }, io, {
    onProcessMemoryTarget: (memory, target) => { memories?.observe(memory, target); },
    onKernelFatal: platform.fatal,
    onHostDiagnostic: (diagnostic) => {
      console.error(diagnostic.message);
      post({ type: "host_diagnostic", ...diagnostic });
    },
    onGpuDeviceState: (state) => post({ type: "gpu_device_state", state }),
    ...runtime.callbacks(),
  });
  // Read at each spare's start.
  workers.setSparePreparation(() => kernel.directPreparation());
  platform.made({ kernel, workers, services });

  kernel.setProcessOutputCallbacks({
    // On Node.js the bytes can be a view of a larger buffer.
    onStdout: (pid, data) => post({ type: "stdout", pid, data: new Uint8Array(data) }),
    onStderr: (pid, data) => post({ type: "stderr", pid, data: new Uint8Array(data) }),
  });
  if (image !== undefined) {
    configureRootfsOverlayFromImage(kernel, {
      ...(image === null ? { standaloneVolume: true as const }
        : { imageRead: image.read, imageLength: image.length, integrity: image.integrity }),
      onLazyProgress: (event) => post({ type: "lazy_download", event }),
      nosuid: message.rootfsNosuid === true,
      lazyFetcher: platform.fetchLazyFile,
      lazyPrepare: platform.prepareLazyFile,
      resolvedStore: platform.resolvedStore,
      lazyUrlBase: lazyFiles.urlBase,
      lazyUrlMap: lazyFiles.urlMap,
      lazyAssetDirectory: lazyFiles.assetDirectory,
    });
  }
  // The page has the bytes of the files that it offers.
  kernel.setExchangeRangeRequester((source, offset, length) =>
    post({ type: "exchange_range_request", source, offset, length }));

  await kernel.init(message.kernelWasmBytes, savedComputer !== undefined);
  // The start message, which outlives this, would keep the compiled file.
  releaseBytes(message.kernelWasmBytes);
  memories = runtime.programs.openMemories({
    maxTotalBytes: config.maxProcessMemoryBytes, forkCopy: config.forkCopy, ...platform.memories,
  });
  platform.openedMemories(memories);
  platform.kernelStarted?.(kernel);

  if (savedComputer !== undefined) {
    if (image === undefined || platform.disk === undefined) throw new Error("A saved computer needs an image or its own disk");
    await kernel.openSavedComputer(await platform.disk(), {
      requireExisting: savedComputer.mustExist, disk: savedComputer.disk,
      report: (text) => post({ type: "host_diagnostic", pid: 0, source: "Persistent rootfs", message: text }),
      onStorage: (left) => post({ type: "disk_storage", left }),
    });
  }
  await platform.filesReady?.(kernel);
  await kernel.sessionLinks.start(message.remoteNetwork);
  runtime.creators.assertOpen("kernel readiness");
  kernel.startRootfsWriteback();
}
