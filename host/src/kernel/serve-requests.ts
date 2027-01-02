/**
 * The kernel Worker's side of `Computer`: it serves the requests that both
 * hosts answer the same way. What differs between the hosts is `Platform`.
 */
import { formatErrorSummary } from "../shared/host-diagnostic";
import { retryKernelEntryResult } from "./entry-retry";
import type { ExportRootfsImageToFileMessage, SharedToOwner, SharedToWorker } from "../owner/messages";
import type { KernelDriver } from "./driver";
import { buffersToTransfer } from "../shared/request-record";
import { SharedPorts } from "../networking/host-tcp-service";
import type { ServiceNetwork } from "../networking/service-network";
import type { LaunchedImage } from "./program-launcher";
import type { ProgramRuntime } from "./program-runtime";
import type { StagedRootfsImageProgress, StagedRootfsImageStorage } from "../vfs/staged-rootfs-image";

export type ServedRequest = SharedToWorker;
type Question = Exclude<Extract<ServedRequest, { requestId: number }>, { type: "computer_request_end" }>;
type Notice = Exclude<ServedRequest, Question>;

/** For each type of `Message`, what to do with it. */
type Table<Message extends { type: string }, Result> = {
  [Type in Message["type"]]: (
    message: Message extends { type: infer Own } ? Type extends Own ? Message : never : never,
  ) => Result;
};

export interface ComputerRequestPlatform<Program extends LaunchedImage> {
  /** Read on every use: a host creates these after this record. */
  kernel(): KernelDriver;
  services(): ServiceNetwork;
  /** Whether the computer has started, and has not begun to end. */
  ready(): boolean;
  readonly runtime: ProgramRuntime<Program>;
  post(message: SharedToOwner, transfer?: ArrayBuffer[]): void;
  /** A place for an image while it is made. */
  readonly openTemporary: Parameters<KernelDriver["root"]["exportBytes"]>[0];
  /** Open the file that a message names, which must be new, for `write`. If that
   * fails, nothing of it stays. */
  writeFile<Result>(
    message: ExportRootfsImageToFileMessage, write: (storage: StagedRootfsImageStorage) => Promise<Result>,
  ): Promise<Result>;
  /** End the computer (`endComputer`). */
  end(): Promise<unknown>;
}

/**
 * A function that serves a message from the computer's owner, and returns false
 * if it does not know it.
 */
export function computerRequests<Program extends LaunchedImage>(
  platform: ComputerRequestPlatform<Program>,
): (message: { type: string }) => boolean {
  const { kernel, ready, runtime, post } = platform;
  const { jobs, snapshotGate } = runtime;
  const ports = new SharedPorts((message, transfer) => post(message, transfer));

  const notices: Table<Notice, void> = {
    shared_port: (message) => ports.take(message),
    kms_attach_stats: ({ crtcId, stats }) => kernel().attachKmsStats(crtcId, stats),
    computer_request_end: ({ requestId }) => kernel().requests.end(requestId),
    exchange_range({ source, offset, requested, bytes, errno, released }) {
      if (!ready()) return;
      const { exchangeSources } = kernel();
      if (released) exchangeSources.release(source);
      else if (bytes !== undefined) exchangeSources.fulfill(source, offset, requested, bytes);
      else exchangeSources.fail(source, errno);
    },
  };

  // What a function returns, or its promise resolves to, is the answer.
  const questions: Table<Exclude<Question, { type: "destroy" | "computer_request" | "run_program" | "terminate_process" }>, unknown> = {
    read_owned_job: ({ jobId, offset, limit }) => jobs.read(jobId, offset, limit),
    cancel_owned_job({ jobId, offset, limit }) {
      jobs.cancel(jobId);
      return jobs.read(jobId, offset, limit);
    },
    release_owned_job({ jobId }) {
      jobs.release(jobId);
      return true;
    },

    hear_terminal: ({ pid }) => runtime.hearTerminal(pid),

    export_rootfs_image() {
      if (!kernel().root.inKernel) throw new Error("rootfs export requires a VFS-backed kernel");
      return snapshotGate.runSnapshot(async () => {
        runtime.assertIdle();
        return kernel().root.exportBytes(platform.openTemporary);
      });
    },

    export_rootfs_image_to_file(message) {
      const { requestId, portable, reportProgress } = message;
      if (!kernel().root.inKernel) throw new Error("rootfs export requires a VFS-backed kernel");
      const onProgress = reportProgress
        ? (progress: StagedRootfsImageProgress) => post({ type: "rootfs_image_export_progress", requestId, progress })
        : undefined;
      if (portable) {
        return platform.writeFile(message, async (storage) => ({
          length: await snapshotGate.runSnapshot(() =>
            retryKernelEntryResult(() => kernel().root.exportPortable(storage, onProgress))),
        }));
      }
      return snapshotGate.runSnapshot(async () => {
        runtime.assertIdle();
        return platform.writeFile(message, async (storage) => kernel().root.exportTo(storage, onProgress));
      });
    },


    http_request: ({ port, request, timeoutMs, maxResponseBytes, hostname }) =>
      kernel().sendHttpRequest(port, request, { timeoutMs, maxResponseBytes, hostname }),
    guest_tcp_connect: ({ port, stream }) => kernel().connectToGuest(port, ports.open(stream)),
    when_listening: ({ port }) => kernel().whenListening(port),
    host_tcp_service_add: ({ address, port, servicePort }) => platform.services().add(address, port, servicePort),
    net_gateway_module: () => kernel().netGatewayModule(),
    remote_network_attach: ({ peer }) => kernel().sessionLinks.attach(peer),
    remote_network_snapshot: () => kernel().sessionLinks.snapshot(),
    remote_network_host: () => kernel().sessionLinks.host(),
    remote_network_join: ({ peer }) => kernel().sessionLinks.join(peer),
    remote_network_leave: () => kernel().sessionLinks.leave(),

    get_memory_group_usage: () => runtime.memoryGroupUsage(),
    get_wasm_module_cache_stats: () =>
      ({ ...kernel().wasmModules.stats(), libraries: kernel().sharedLibraries.stats() }),
    get_gpu_status: () => kernel().kgpuStatus(),
    restart_gpu: () => kernel().restartKgpu(),
  };

  return (message) => {
    const { type } = message;
    if (Object.hasOwn(notices, type)) {
      (notices as Record<string, (message: unknown) => void>)[type]!(message);
      return true;
    }
    if (type === "destroy") {
      const { requestId } = message as Extract<Question, { type: "destroy" }>;
      void platform.end().then((result) => post({ type: "response", requestId, result }), (error: unknown) =>
        post({ type: "response", requestId, result: null, error: formatErrorSummary(error) }));
      return true;
    }
    if (type === "run_program") {
      void runtime.spawn(message as Extract<Question, { type: "run_program" }>);
      return true;
    }
    if (type === "terminate_process") {
      void runtime.terminate(message as Extract<Question, { type: "terminate_process" }>);
      return true;
    }
    if (type === "computer_request") {
      const { requestId, record } = message as Extract<Question, { type: "computer_request" }>;
      kernel().requests.pass(requestId, record, (pieces, end) =>
        post({ type: "computer_answer", requestId, pieces, end }, buffersToTransfer(pieces)));
      return true;
    }
    if (!Object.hasOwn(questions, type)) return false;

    const { requestId, ...rest } = message as Question;
    void (async () => {
      if (!ready()) {
        if ("peer" in rest) rest.peer.port.close();
        if ("servicePort" in rest) rest.servicePort.close();
        throw new Error("the kernel is not initialized");
      }
      return (questions as Record<string, (message: unknown) => unknown>)[type]!(message);
    })().then((result) => {
      const bytes = result instanceof Uint8Array ? [result as Uint8Array<ArrayBuffer>] : [];
      post({ type: "response", requestId, result }, buffersToTransfer(bytes));
    }, (error: unknown) => {
      post({ type: "response", requestId, result: null, error: formatErrorSummary(error) });
    });
    return true;
  };
}
