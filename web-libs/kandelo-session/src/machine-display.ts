// The machine's KMS display in the session (the Rust GPU switch): every
// machine is a kgpu display machine. Its KMS display is drawn by the GPU
// worker's presenter and shown by a display sink, and its KMS and GL
// programs link the kgpu driver, which serves only the members of the
// memory group the GPU serves.
//
// What lives here is embedder policy over image-declared requests, never
// guest semantics: what the deployment must serve for a `kms` profile, the
// display channel every kernel gets, which launches start in the machine's
// memory group, and the command that starts one there. The kernel owns the
// group itself, and the device's behavior (restarts, retirement, every GL
// answer) stays in Rust.

import { resolveDemoRuntime, type DemoMemoryGroupConfig, type DemoRuntimeConfig, type KandeloDemoConfig } from "./demo-config";
import type { TerminalSessionPolicy } from "./kernel-host";

/** H3: the boot fails with this when a `kms` profile runs on a deployment
 * that does not serve the executor. */
export const KGPU_EXECUTOR_NOT_SERVED =
  "this computer needs the kgpu GPU executor, which this deployment does not serve";

/** What the deployment gives a machine. */
export interface MachineDeployment {
  /** Where the deployment serves `kandelo_gpu_executor32.wasm`, or
   * undefined when it does not serve it. Never from an image or a URL. */
  gpuExecutorUrl?: string;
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
 * A `kms` profile's programs need the GPU executor. On a deployment that
 * does not serve it the boot fails here, before any kernel exists, with a
 * message that names what is missing: a kgpu program on a machine that
 * cannot serve it would otherwise fail later and piecemeal. Any other
 * profile boots on any deployment; without the executor its machine has no
 * GPU. The memory group those programs run in is not the deployment's to
 * grant: the profile declares it and the kernel creates it within the
 * machine's budget when the first grouped program starts.
 */
export function constructMachineKernel<K>(
  runtime: Pick<DemoRuntimeConfig, "features">,
  deployment: MachineDeployment,
  construct: (options: MachineKernelOptions) => K,
): MachineKernel<K> {
  const executor = deployment.gpuExecutorUrl === undefined || deployment.gpuExecutorUrl === ""
    ? undefined
    : deployment.gpuExecutorUrl;
  if (runtime.features.includes("kms") && executor === undefined) throw new Error(KGPU_EXECUTOR_NOT_SERVED);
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
 * Whether a launch starts in the machine's memory group (H6).
 *
 * Every KMS launch does: the programs that draw on the KMS display link the
 * kgpu driver, which serves only members of the group the GPU serves, and a
 * dumb buffer belongs to a member of that group. A framebuffer (`/dev/fb0`)
 * launch uses no GL, so it keeps what it asked for: the programs that draw
 * there (fbdoom, DOSBox, the retro emulators, FFmpeg's fbdev output) have no
 * build for memory groups, and starting one in a group fails with ENOEXEC.
 */
export function launchesInMemoryGroup(
  launch: { surface?: string; display?: string; memoryGroup?: boolean },
): boolean {
  if (launch.surface === "display" && launch.display === "kms") return true;
  return launch.memoryGroup ?? false;
}

/**
 * The memory group a machine's grouped launches ask the kernel for.
 *
 * It is the one the machine's own profile declares. A machine whose profile
 * declares none still runs the image's KMS Activities, package sessions and
 * `--display=kms` terminal requests, since every computer is a kgpu display
 * machine; those start in the group the image's other profiles declare,
 * when they all declare the same one. An image whose profiles declare
 * different groups, or none, gives such a machine no group, and a launch
 * that asks for one is refused (`KernelHost.attachPty`).
 *
 * This does not change where the machine's own terminals start: that
 * follows its own profile alone (`applyMachineTerminalMemoryGroup`).
 */
export function machineMemoryGroup(
  config: KandeloDemoConfig,
  profileId: string,
): DemoMemoryGroupConfig | undefined {
  const own = resolveDemoRuntime(config, profileId).memoryGroup;
  if (own !== undefined) return own;
  const declared = new Map<string, DemoMemoryGroupConfig>();
  for (const id of Object.keys(config.profiles ?? {})) {
    const group = resolveDemoRuntime(config, id).memoryGroup;
    if (group !== undefined) declared.set(JSON.stringify([group.name, group.memory, group.gpu === true]), group);
  }
  return declared.size === 1 ? [...declared.values()][0] : undefined;
}

/** The guest utility that starts a program in a memory group. */
export const MEMORY_GROUP_UTILITY = "/usr/bin/kandelo-memgroup";

/**
 * The program and arguments that start `programPath` in the machine's memory
 * group: `kandelo-memgroup` joins the live group `group.name`, or creates it
 * with these attributes when it does not exist (one kernel decision), then
 * execs the program in the same process. The pid, the terminal, the job and
 * the exit status are therefore the program's own.
 *
 * The utility starts the program under the word after `--`, so that word is
 * `programPath` and the program's `argv[0]` becomes its path. A launch whose
 * `argv[0]` names the program differently is refused, since the program
 * would run under another name than the one asked for: a login shell
 * started as `-sh`, or a multi-call binary started under an applet name.
 * Start a login shell with its own login option (`bash -l`) instead.
 */
export function memoryGroupCommand(
  group: DemoMemoryGroupConfig,
  programPath: string,
  argv: readonly string[],
): { programPath: string; argv: string[] } {
  if (!programPath.startsWith("/")) {
    throw new Error(`A program started in a memory group needs an absolute path, not '${programPath}'`);
  }
  const name = (path: string) => path.slice(path.lastIndexOf("/") + 1);
  const argv0 = argv[0];
  if (argv0 === undefined) throw new Error(`${programPath} cannot start in a memory group without arguments`);
  if (argv0 !== programPath && name(argv0) !== name(programPath)) {
    throw new Error(
      `${programPath} cannot start in a memory group as '${argv0}': ${name(MEMORY_GROUP_UTILITY)} starts a program `
        + `under its own path. Start a login shell with its login option (for example -l) instead.`,
    );
  }
  return {
    programPath: MEMORY_GROUP_UTILITY,
    argv: [
      name(MEMORY_GROUP_UTILITY), "--name", group.name, "--create", "--memory", group.memory,
      ...(group.gpu ? ["--gpu"] : []),
      "--", programPath, ...argv.slice(1),
    ],
  };
}

/**
 * Start the machine's terminals where its runtime asks. Mutates `policy`.
 *
 * On a machine that declares a memory group without the `kms` feature every
 * terminal starts in the group: the boot one, the one after it exits, and
 * each new one.
 *
 * On a `kms` machine every terminal is ordinary, so every package works
 * there (Rust GPU slice 6, maintainer ruling 2026-12-02, revising H6, which
 * grouped them: a terminal started in a group can start there only programs
 * that have a build for memory groups, and most shell packages have none).
 * The machine's command and its dock actions start in the group in their
 * own right instead (`KernelHost.startMachineProgram`), and when one exits
 * the terminal's after-exit program is the same automatic login as a new
 * terminal's, so the user lands in an ordinary shell. A GL program typed
 * there fails with the driver's one diagnostic, which names the dock and
 * `kandelo-page-terminal --display=kms`; Activities and those requests get
 * their own terminals, started in the group (`launchesInMemoryGroup`).
 */
export function applyMachineTerminalMemoryGroup(
  policy: TerminalSessionPolicy,
  runtime: Pick<DemoRuntimeConfig, "memoryGroup" | "features">,
): void {
  if (runtime.memoryGroup === undefined) return;
  if (runtime.features.includes("kms")) {
    policy.afterExit = {
      ...policy.initial,
      argv: policy.initial.argv.slice(),
      ...(policy.initial.env ? { env: policy.initial.env.slice() } : {}),
    };
    return;
  }
  policy.initial.memoryGroup = true;
  if (policy.afterExit) policy.afterExit.memoryGroup = true;
}
