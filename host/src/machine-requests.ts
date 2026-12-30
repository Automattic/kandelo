/**
 * The kernel Worker's side of `MachineHost`: it serves the requests that both
 * hosts answer the same way. What differs between the hosts is `Platform`.
 */
import { formatErrorSummary } from "./host-diagnostic";
import type { SharedToOwner, SharedToWorker } from "./kernel-protocol-shared";
import type { CentralizedKernelWorker } from "./kernel-worker";
import { buffersToTransfer } from "./machine-request";
import type { MachineCheckpoint } from "./migration/checkpoint";
import { SharedPorts } from "./networking/host-tcp-service";
import type { ServiceNetwork } from "./networking/service-network";
import type { LaunchedImage } from "./program-launcher";
import type { ProgramRuntime } from "./program-runtime";

/** The requests served here. How a machine ends is each host's own. */
export type ServedRequest = Exclude<SharedToWorker, { type: "destroy" }>;
type Question = Exclude<Extract<ServedRequest, { requestId: number }>, { type: "machine_request_end" }>;
type Notice = Exclude<ServedRequest, Question>;

/** For each type of `Message`, what to do with it. */
type Table<Message extends { type: string }, Result> = {
  [Type in Message["type"]]: (
    message: Message extends { type: infer Own } ? Type extends Own ? Message : never : never,
  ) => Result;
};

export interface MachineRequestPlatform<Program extends LaunchedImage> {
  /** Read on every use: a host creates these after this record. */
  kernel(): CentralizedKernelWorker;
  services(): ServiceNetwork;
  /** Whether the machine has started, and has not begun to end. */
  ready(): boolean;
  readonly runtime: ProgramRuntime<Program>;
  post(message: SharedToOwner, transfer?: ArrayBuffer[]): void;
  /** A place for an image while it is made. */
  readonly openTemporary: Parameters<CentralizedKernelWorker["exportRootfsImageBytes"]>[0];
}

/**
 * A function that serves a message from the machine's owner, and returns false
 * if it does not know it.
 */
export function machineRequests<Program extends LaunchedImage>(
  platform: MachineRequestPlatform<Program>,
): (message: { type: string }) => boolean {
  const { kernel, ready, runtime, post } = platform;
  const { jobs, snapshotGate } = runtime;
  const ports = new SharedPorts((message, transfer) => post(message, transfer));

  const notices: Table<Notice, void> = {
    shared_port: (message) => ports.take(message),
    kms_attach_stats: ({ crtcId, stats }) => kernel().attachKmsStats(crtcId, stats),
    machine_request_end: ({ requestId }) => kernel().endMachineRequest(requestId),
    exchange_range({ source, offset, requested, bytes, errno, released }) {
      if (!ready()) return;
      if (released) kernel().exchangeForgetSource(source);
      else if (bytes !== undefined) kernel().exchangeFulfillRange(source, offset, requested, bytes);
      else kernel().exchangeFailRange(source, errno);
    },
  };

  // What a function returns, or its promise resolves to, is the answer.
  const questions: Table<Exclude<Question, { type: "machine_request" | "terminate_process" | "checkpoint" }>, unknown> = {
    read_owned_job: ({ jobId, offset, limit }) => jobs.read(jobId, offset, limit),
    cancel_owned_job({ jobId, offset, limit }) {
      jobs.cancel(jobId);
      return jobs.read(jobId, offset, limit);
    },
    release_owned_job({ jobId }) {
      jobs.release(jobId);
      return true;
    },

    export_rootfs_image() {
      if (!kernel().hasRootfs()) throw new Error("rootfs export requires a VFS-backed kernel");
      return snapshotGate.runSnapshot(async () => {
        runtime.assertIdle();
        return kernel().exportRootfsImageBytes(platform.openTemporary);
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
    get_storage_metadata_memory_usage: () => kernel().rootfsTransportMetadataBudget().snapshot(),
    get_wasm_module_cache_stats: () =>
      ({ ...kernel().wasmModules.stats(), libraries: kernel().sharedLibraries.stats() }),
    get_gpu_status: () => kernel().kgpuStatus(),
    restart_gpu: () => kernel().restartKgpu(),
    freeze: ({ timeoutMs }) => kernel().freeze(timeoutMs),
    thaw: () => kernel().thaw(),
    drain_replication_log: () => kernel().drainReplicationLog(),
    replication_divergence: () => kernel().replicationDivergence(),
    abandon_replication_order: () => kernel().abandonReplicationOrder(),
    stream_replication_log: ({ on }) => kernel().streamReplicationLog(on
      ? (log) => post({ type: "replication_log", log }, [log.buffer])
      : undefined, (error) => post({ type: "replication_log", error: error.message })),
    feed_replication_log: ({ log }) => kernel().feedReplicationLog(log),
    seal_replication_log: () => kernel().sealReplicationLog(),
    take_over_replication: ({ timeoutMs, record }) => kernel().takeOverReplication(timeoutMs, record),
  };

  return (message) => {
    const { type } = message;
    if (Object.hasOwn(notices, type)) {
      (notices as Record<string, (message: unknown) => void>)[type]!(message);
      return true;
    }
    if (type === "terminate_process") {
      void runtime.terminate(message as Extract<Question, { type: "terminate_process" }>);
      return true;
    }
    if (type === "machine_request") {
      const { requestId, record } = message as Extract<Question, { type: "machine_request" }>;
      kernel().machineRequest(requestId, record, (pieces, end) =>
        post({ type: "machine_answer", requestId, pieces, end }, buffersToTransfer(pieces)));
      return true;
    }
    if (type === "checkpoint") {
      const { requestId } = message as Extract<Question, { type: "checkpoint" }>;
      void kernel().checkpointKernelMemory().then((kernelMemory) => {
        const checkpoint: MachineCheckpoint = {
          kernelMemory, hostInput: kernel().checkpointHostInput(), processes: runtime.checkpoint(),
          groupMemories: kernel().checkpointGroupMemories(),
        };
        post({ type: "response", requestId, result: checkpoint },
          [kernelMemory, ...[...checkpoint.processes, ...checkpoint.groupMemories].flatMap(({ memory }) => memory ?? [])]
            .map((bytes) => bytes.buffer as ArrayBuffer));
      }).catch((error: unknown) => {
        post({ type: "response", requestId, result: null, error: formatErrorSummary(error) });
      });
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
