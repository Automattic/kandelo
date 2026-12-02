// kgpu display machines in the session (Rust GPU slice 6, rulings H3 and H6).
//
// A profile ASKS for a kgpu display machine with the `kgpu-display` runtime
// feature; the embedder GRANTS it, as it grants `executionBackend`. A display
// machine's GPU buffers are kgpu buffers the GPU worker stores, its KMS
// display is drawn by the GPU worker's presenter and shown by a display sink,
// and old-stack GL is refused there (slice 5 ruling G1). Every other machine
// keeps the old GPU tier until slice 8, which makes every machine a display
// machine and deletes this file's choices.
//
// What lives here is embedder policy over image-declared requests, never
// guest semantics: which kernel to construct, which launches run grouped, and
// which Activities a machine of one kind cannot run. The device's behavior
// (restarts, retirement, every GL answer) stays in Rust.

import type { DemoRuntimeConfig } from "./demo-config";
import type { TerminalSessionPolicy } from "./kernel-host";

/** The KMS display a machine has: drawn by the GPU worker's presenter
 * ("kgpu"), by the kernel worker ("kms"), or none (null). */
export type KmsDisplayKind = "kgpu" | "kms" | null;

export type ExecutionBackend = "ordinary" | "memory-group";

/** H3: the boot fails with this when a profile asks for a display machine
 * and the deployment does not serve the executor. */
export const KGPU_EXECUTOR_NOT_SERVED =
  "this computer needs the kgpu GPU executor, which this deployment does not serve";
/** The same request when the embedder enables no memory group: the kgpu
 * driver only serves memory-group processes. */
export const KGPU_MEMORY_GROUP_NOT_ENABLED =
  "this computer needs a memory group for its kgpu programs, which this deployment does not enable";

/** H6: a kgpu-display profile's Activity on a machine that is not one. */
export const KGPU_ACTIVITY_NEEDS_DISPLAY_MACHINE =
  "This activity draws with the kgpu GPU driver, which only a kgpu display computer serves, "
  + "and this computer is not one. Start it as its own computer. "
  + "(This boundary goes away in Rust GPU slice 8, when every computer becomes a kgpu display machine.)";
/** H6: an old-stack KMS profile's Activity on a kgpu display machine. */
export const OLD_STACK_ACTIVITY_ON_DISPLAY_MACHINE =
  "This activity draws with the old GL stack, which a kgpu display computer refuses. "
  + "Start it as its own computer. "
  + "(This boundary goes away in Rust GPU slice 8, when every program moves to the kgpu driver.)";

/** What the deployment can give a display machine. */
export interface KgpuDisplayDeployment {
  /** Where the deployment serves `kandelo_gpu_executor32.wasm`, or
   * undefined when it does not serve it. Never from an image or a URL. */
  gpuExecutorUrl?: string;
  /** Whether the embedder enables a memory group for this machine. */
  memoryGroup: boolean;
}

/** The `BrowserKernel` options that make a display machine. */
export interface KgpuDisplayKernelOptions {
  gpuExecutorUrl: string;
  gpuDisplay: { port: MessagePort };
}

export interface MachineKernel<K> {
  kernel: K;
  /** The session's end of the display channel: `KernelHost.attachKernel`
   * takes it, and `attachKmsDisplay` hands it to the display sink. Null on
   * a machine that is not a display machine. */
  kgpuDisplay: { port: MessagePort } | null;
}

/** Whether the profile asks for a kgpu display machine. */
export function wantsKgpuDisplay(runtime: Pick<DemoRuntimeConfig, "features">): boolean {
  return runtime.features.includes("kgpu-display");
}

/**
 * Construct the machine's kernel, as a display machine when the profile asks
 * for one and the deployment grants it.
 *
 * A request the deployment cannot grant fails here, before any kernel
 * exists, with a message that names what is missing: a kgpu program on a
 * machine that cannot serve it would otherwise fail later and piecemeal.
 */
export function constructMachineKernel<K>(
  runtime: Pick<DemoRuntimeConfig, "features">,
  deployment: KgpuDisplayDeployment,
  construct: (kgpu: KgpuDisplayKernelOptions | null) => K,
): MachineKernel<K> {
  if (!wantsKgpuDisplay(runtime)) return { kernel: construct(null), kgpuDisplay: null };
  if (deployment.gpuExecutorUrl === undefined || deployment.gpuExecutorUrl === "") {
    throw new Error(KGPU_EXECUTOR_NOT_SERVED);
  }
  if (!deployment.memoryGroup) throw new Error(KGPU_MEMORY_GROUP_NOT_ENABLED);
  // port1 goes to the kernel (BrowserKernel transfers it to the kernel
  // worker, whose KgpuHost relays frames on it); port2 stays here for the
  // display sink on the main thread. Only ImageBitmaps and acknowledgements
  // cross it, never guest memory.
  const channel = new MessageChannel();
  try {
    const kernel = construct({ gpuExecutorUrl: deployment.gpuExecutorUrl, gpuDisplay: { port: channel.port1 } });
    return { kernel, kgpuDisplay: { port: channel.port2 } };
  } catch (error) {
    channel.port1.close();
    channel.port2.close();
    throw error;
  }
}

/**
 * The backend a launch runs with on a machine with display `kind` (H6).
 *
 * On a kgpu display machine every KMS launch is grouped: the programs that
 * draw on the KMS display there link the kgpu driver, which serves only
 * memory-group processes. A framebuffer (`/dev/fb0`) launch uses no GL, so
 * it keeps what it asked for, as it does on any machine: the programs that
 * draw there (fbdoom, DOSBox, the retro emulators, FFmpeg's fbdev output)
 * have no grouped output, and a grouped exec of them fails with ENOEXEC.
 * Elsewhere every launch keeps what it asked for.
 */
export function launchBackendOnMachine(
  kind: KmsDisplayKind,
  launch: { surface?: string; display?: string; executionBackend?: ExecutionBackend },
): ExecutionBackend {
  if (kind === "kgpu" && launch.surface === "display" && launch.display === "kms") return "memory-group";
  return launch.executionBackend ?? "ordinary";
}

/**
 * Give the machine's terminals the backend its runtime asks for. Mutates
 * `policy`.
 *
 * On a memory-group machine that is not a kgpu display machine (the Sway,
 * Cage and SFWBar desktops) every terminal starts grouped: the boot one,
 * the one after it exits, and each new one.
 *
 * On a kgpu display machine every terminal is ordinary, so every package
 * works there (Rust GPU slice 6, maintainer ruling 2026-12-02, revising H6,
 * which grouped them: a grouped terminal can exec only programs with a
 * grouped output, and most shell packages have none). The machine's command
 * and its dock actions start grouped in their own right instead
 * (`KernelHost.startMachineProgram`), and when one exits the terminal's
 * after-exit program is the same automatic login as a new terminal's, so the
 * user lands in an ordinary shell. A GL program typed there fails with the
 * driver's one diagnostic, which names the dock and `kandelo-page-terminal
 * --display=kms`; Activities and those requests get their own grouped
 * terminals (`launchBackendOnMachine`).
 */
export function applyMachineTerminalBackend(
  policy: TerminalSessionPolicy,
  runtime: Pick<DemoRuntimeConfig, "executionBackend" | "features">,
  memoryGroup: boolean,
): void {
  if (runtime.executionBackend !== "memory-group") return;
  if (!memoryGroup) throw new Error("This host does not allow the requested memory-group backend");
  if (wantsKgpuDisplay(runtime)) {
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

/**
 * Why a profile's Activity cannot run on this machine (H6), or undefined.
 *
 * Activities do not cross machine kinds: a kgpu program needs a display
 * machine, and a display machine refuses old-stack GL. Framebuffer
 * (`/dev/fb0`) Activities use no GL, so they stay available everywhere.
 */
export function activityUnavailableOnMachine(
  runtime: Pick<DemoRuntimeConfig, "features">,
  kgpuDisplayMachine: boolean,
): string | undefined {
  const kgpu = wantsKgpuDisplay(runtime);
  if (kgpu && !kgpuDisplayMachine) return KGPU_ACTIVITY_NEEDS_DISPLAY_MACHINE;
  if (!kgpu && kgpuDisplayMachine && runtime.features.includes("kms")) return OLD_STACK_ACTIVITY_ON_DISPLAY_MACHINE;
  return undefined;
}
