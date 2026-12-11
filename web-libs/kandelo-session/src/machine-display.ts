// The machine's KMS display in the session (the Rust GPU switch): every
// machine is a kgpu display machine. Its KMS display is drawn by the GPU
// worker's presenter and shown by a display sink, and its KMS and GL
// programs link the kgpu driver, which serves only memory-group processes.
//
// What lives here is embedder policy over image-declared requests, never
// guest semantics: what the deployment must serve for a `kms` profile, the
// display channel every kernel gets, and which launches run grouped. The
// device's behavior (restarts, retirement, every GL answer) stays in Rust.

import type { DemoRuntimeConfig } from "./demo-config";
import type { TerminalSessionPolicy } from "./kernel-host";

export type ExecutionBackend = "ordinary" | "memory-group";

/** H3: the boot fails with this when a `kms` profile runs on a deployment
 * that does not serve the executor. */
export const KGPU_EXECUTOR_NOT_SERVED =
  "this computer needs the kgpu GPU executor, which this deployment does not serve";
/** The same request when the embedder enables no memory group: the kgpu
 * driver only serves memory-group processes. */
export const KGPU_MEMORY_GROUP_NOT_ENABLED =
  "this computer needs a memory group for its kgpu programs, which this deployment does not enable";

/** What the deployment gives a machine. */
export interface MachineDeployment {
  /** Where the deployment serves `kandelo_gpu_executor32.wasm`, or
   * undefined when it does not serve it. Never from an image or a URL. */
  gpuExecutorUrl?: string;
  /** Whether the embedder enables a memory group for this machine. */
  memoryGroup: boolean;
}

/** The `BrowserKernel` options every machine's kernel gets. */
export interface MachineKernelOptions {
  /** Absent when the deployment does not serve the executor: the machine
   * then has no GPU worker. Its device goes down at the first kick, KMS
   * flips still complete on the kernel worker's timer vblanks, and GL
   * answers ENODEV. */
  gpuExecutorUrl?: string;
  displayPort: MessagePort;
}

export interface MachineKernel<K> {
  kernel: K;
  /** The session's end of the display channel: `KernelHost.attachKernel`
   * takes it, and `attachKmsDisplay` hands it to the display sink. */
  displayPort: MessagePort;
}

/**
 * Construct the machine's kernel with its display channel.
 *
 * A `kms` profile's programs need the GPU executor and a memory group. A
 * request the deployment cannot grant fails here, before any kernel exists,
 * with a message that names what is missing: a kgpu program on a machine
 * that cannot serve it would otherwise fail later and piecemeal. Any other
 * profile boots on any deployment; without the executor its machine has no
 * GPU.
 */
export function constructMachineKernel<K>(
  runtime: Pick<DemoRuntimeConfig, "features">,
  deployment: MachineDeployment,
  construct: (options: MachineKernelOptions) => K,
): MachineKernel<K> {
  const executor = deployment.gpuExecutorUrl === undefined || deployment.gpuExecutorUrl === ""
    ? undefined
    : deployment.gpuExecutorUrl;
  if (runtime.features.includes("kms")) {
    if (executor === undefined) throw new Error(KGPU_EXECUTOR_NOT_SERVED);
    if (!deployment.memoryGroup) throw new Error(KGPU_MEMORY_GROUP_NOT_ENABLED);
  }
  // port1 goes to the kernel (BrowserKernel transfers it to the kernel
  // worker, whose KgpuHost relays frames on it); port2 stays here for the
  // display sink on the main thread. Only ImageBitmaps and acknowledgements
  // cross it, never guest memory.
  const channel = new MessageChannel();
  try {
    const kernel = construct({ ...(executor === undefined ? {} : { gpuExecutorUrl: executor }), displayPort: channel.port1 });
    return { kernel, displayPort: channel.port2 };
  } catch (error) {
    channel.port1.close();
    channel.port2.close();
    throw error;
  }
}

/**
 * The backend a launch runs with (H6).
 *
 * Every KMS launch is grouped: the programs that draw on the KMS display
 * link the kgpu driver, which serves only memory-group processes, and a
 * dumb buffer belongs to a memory-group process. A framebuffer (`/dev/fb0`)
 * launch uses no GL, so it keeps what it asked for: the programs that draw
 * there (fbdoom, DOSBox, the retro emulators, FFmpeg's fbdev output) have no
 * grouped output, and a grouped exec of them fails with ENOEXEC.
 */
export function launchBackend(
  launch: { surface?: string; display?: string; executionBackend?: ExecutionBackend },
): ExecutionBackend {
  if (launch.surface === "display" && launch.display === "kms") return "memory-group";
  return launch.executionBackend ?? "ordinary";
}

/**
 * Give the machine's terminals the backend its runtime asks for. Mutates
 * `policy`.
 *
 * On a memory-group machine without the `kms` feature every terminal starts
 * grouped: the boot one, the one after it exits, and each new one.
 *
 * On a `kms` machine every terminal is ordinary, so every package works
 * there (Rust GPU slice 6, maintainer ruling 2026-12-02, revising H6, which
 * grouped them: a grouped terminal can exec only programs with a grouped
 * output, and most shell packages have none). The machine's command and its
 * dock actions start grouped in their own right instead
 * (`KernelHost.startMachineProgram`), and when one exits the terminal's
 * after-exit program is the same automatic login as a new terminal's, so the
 * user lands in an ordinary shell. A GL program typed there fails with the
 * driver's one diagnostic, which names the dock and `kandelo-page-terminal
 * --display=kms`; Activities and those requests get their own grouped
 * terminals (`launchBackend`).
 */
export function applyMachineTerminalBackend(
  policy: TerminalSessionPolicy,
  runtime: Pick<DemoRuntimeConfig, "executionBackend" | "features">,
  memoryGroup: boolean,
): void {
  if (runtime.executionBackend !== "memory-group") return;
  if (!memoryGroup) throw new Error("This host does not allow the requested memory-group backend");
  if (runtime.features.includes("kms")) {
    policy.afterExit = {
      ...policy.initial,
      argv: policy.initial.argv.slice(),
      ...(policy.initial.env ? { env: policy.initial.env.slice() } : {}),
    };
    return;
  }
  policy.initial.executionBackend = "memory-group";
  if (policy.afterExit) policy.afterExit.executionBackend = "memory-group";
}
