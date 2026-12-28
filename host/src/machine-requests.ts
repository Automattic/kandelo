/**
 * The kernel Worker's side of `MachineHost`: it serves the requests that both
 * hosts answer the same way. What differs between the hosts is `Platform`.
 */
import { FILE_MODES } from "./generated/abi";
import { formatErrorSummary } from "./host-diagnostic";
import type { SharedToOwner, SharedToWorker } from "./kernel-protocol-shared";
import type { CentralizedKernelWorker } from "./kernel-worker";
import { buffersToTransfer } from "./machine-request";
import { SharedPorts } from "./networking/host-tcp-service";
import type { ServiceNetwork } from "./networking/service-network";
import type { LaunchedImage } from "./program-launcher";
import type { ProgramRuntime } from "./program-runtime";

/** The requests served here. How a machine ends is each host's own. */
export type ServedRequest = Exclude<SharedToWorker, { type: "destroy" }>;
type Question = Extract<ServedRequest, { requestId: number }>;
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
  const { terminals, jobs, snapshotGate } = runtime;
  const ports = new SharedPorts((message, transfer) => post(message, transfer));
  const watched = new Map<string, () => void>();

  /** Change the machine's files, but not while they are copied. */
  function change<Result>(what: string, act: () => Result): Result {
    if (!kernel().servesRoot) throw new Error("VFS is not initialized");
    const done = snapshotGate.beginMutation(what);
    try {
      return act();
    } finally {
      done();
    }
  }

  const notices: Table<Notice, void> = {
    shared_port: (message) => ports.take(message),
    append_stdin_data: ({ pid, data }) => kernel().appendStdinData(pid, data),
    set_stdin_data: ({ pid, data }) => kernel().setStdinData(pid, data),
    pty_write({ pid, data }) {
      const terminal = terminals.get(pid);
      if (terminal !== undefined) kernel().ptyMasterWrite(terminal, data);
    },
    pty_resize({ pid, rows, cols }) {
      const terminal = terminals.get(pid);
      if (terminal !== undefined) kernel().ptySetWinsize(terminal, rows, cols);
    },
    input_report: ({ records }) => kernel().reportInput(records),
    kms_attach_stats: ({ crtcId, stats }) => kernel().attachKmsStats(crtcId, stats),
    set_syscall_trace: ({ enabled }) => enabled ? kernel().enableSyscallTrace() : kernel().disableSyscallTrace(),
    watch_vfs_changes({ prefix, enabled }) {
      if (!enabled) {
        watched.get(prefix)?.();
        watched.delete(prefix);
      } else if (!watched.has(prefix)) {
        watched.set(prefix, kernel().subscribeVfsChanges(prefix, (event) => post({ type: "vfs_change", event })));
      }
    },
    exchange_range({ source, offset, requested, bytes, errno }) {
      if (!ready()) return;
      if (bytes !== undefined) kernel().exchangeFulfillRange(source, offset, requested, bytes);
      else kernel().exchangeFailRange(source, errno);
    },
  };

  // What a function returns, or its promise resolves to, is the answer.
  const questions: Table<Exclude<Question, { type: "machine_request" | "terminate_process" }>, unknown> = {
    signal_process: ({ pid, signum }) => kernel().signalProcess(pid, signum),
    read_owned_job: ({ jobId, offset, limit }) => jobs.read(jobId, offset, limit),
    cancel_owned_job({ jobId, offset, limit }) {
      jobs.cancel(jobId);
      return jobs.read(jobId, offset, limit);
    },
    release_owned_job({ jobId }) {
      jobs.release(jobId);
      return true;
    },

    write_vfs_file: ({ path, data, mode }) => change("write a rootfs file", () => {
      // Written through the kernel, so running programs see it.
      kernel().rootfsWriteFile(path, data, mode & FILE_MODES.S_MODE_BITS);
      kernel().syncRootfsPersistence();
      return true;
    }),
    prepare_vfs_directory: ({ path, mode, uid, gid }) => change("prepare a rootfs directory", () => {
      kernel().rootfsPrepareDirectory(path, mode, uid, gid);
      kernel().syncRootfsPersistence();
      return true;
    }),
    unlink_vfs_file: ({ path }) => change("unlink a rootfs file", () => kernel().rootfsUnlinkFile(path)),
    export_rootfs_image() {
      if (!kernel().hasRootfs()) throw new Error("rootfs export requires a VFS-backed kernel");
      return snapshotGate.runSnapshot(async () => {
        runtime.assertIdle();
        return kernel().exportRootfsImageBytes(platform.openTemporary);
      });
    },

    clipboard_offer: ({ text, timeoutMs }) => kernel().offerClipboardText(text, { timeoutMs }),
    clipboard_guest_wait: ({ timeoutMs }) => kernel().waitForGuestClipboardText({ timeoutMs }),
    exchange_request: ({ request }) => kernel().exchangeRequest(request),
    kms_set_display_size: ({ crtcId, width, height, physicalMm, grid }) =>
      kernel().setKmsDisplaySize(crtcId, width, height, physicalMm, grid),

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

    enum_procs: () => kernel().enumProcs(),
    read_proc_maps: ({ pid }) => kernel().readProcMaps(pid),
    drain_syscall_trace: () => kernel().drainSyscallTrace(),
    get_fork_count: ({ pid }) => kernel().getForkCount(pid),
    get_kernel_memory_pages: () => kernel().getKernelMemoryPages(),
    get_memory_group_usage: () => runtime.memoryGroupUsage(),
    get_storage_metadata_memory_usage: () => kernel().rootfsTransportMetadataBudget().snapshot(),
    get_wasm_module_cache_stats: () =>
      ({ ...kernel().wasmModules.stats(), libraries: kernel().sharedLibraries.stats() }),
    get_direct_syscall_counts: () => kernel().directSyscallCounts() ?? null,
    get_gpu_status: () => kernel().kgpuStatus(),
    restart_gpu: () => kernel().restartKgpu(),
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
      kernel().machineRequest(record, (pieces, end) =>
        post({ type: "machine_answer", requestId, pieces, end }, buffersToTransfer(pieces)));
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
