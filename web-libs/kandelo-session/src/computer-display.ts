// The computer's KMS display in the session (the Rust GPU switch): every
// computer has a kgpu display. Its KMS display is drawn by the GPU
// worker's presenter and shown by a display sink, and its KMS and GL
// programs link the kgpu driver, which serves only the members of the
// memory group the GPU serves.
//
// What lives here is embedder policy over image-declared requests, never
// guest semantics: what the deployment must serve for a `kms` profile, the
// display channel every kernel gets, which launches start in the computer's
// memory group, and the shell text that starts one there. The kernel owns
// the group itself, and the device's behavior (restarts, retirement, every
// GL answer) stays in Rust.
//
// Terminals are ordinary on every computer. A grouped launch is a command
// the logged-in user's shell runs through `kandelo-memgroup`, so that user
// creates the group, owns it, and can join it by name from any of their
// terminals.

import { resolveDemoRuntime, type DemoMemoryGroupConfig, type DemoRuntimeConfig, type KandeloDemoConfig } from "./demo-config";
import type { TerminalSessionPolicy } from "./kernel-host";

/** H3: the boot fails with this when a `kms` profile runs on a deployment
 * that does not serve the executor. */
export const KGPU_EXECUTOR_NOT_SERVED =
  "this computer needs the kgpu GPU executor, which this deployment does not serve";

/** What the deployment gives a computer. */
export interface ComputerDeployment {
  /** Where the deployment serves `kandelo_gpu_executor32.wasm`, or
   * undefined when it does not serve it. Never from an image or a URL. */
  gpuExecutorUrl?: string;
}

/** The `BrowserComputer` options every computer's kernel gets. */
export interface ComputerKernelOptions {
  /** Absent when the deployment does not serve the executor: the computer
   * then has no GPU worker. Its device goes down at the first kick, KMS
   * flips still complete on the kernel worker's timer vblanks, and GL
   * answers ENODEV. */
  gpuExecutorUrl?: string;
  displayPort: MessagePort;
}

export interface ComputerKernel<K> {
  kernel: K;
  /** The session's end of the display channel: `ActiveComputer.attachKernel`
   * takes it, and `attachKmsDisplay` hands it to the display sink. */
  displayPort: MessagePort;
}

/**
 * Fail the boot when a profile's programs need the GPU executor and this
 * deployment does not serve it. A saved computer's profile is on its disk, so
 * its boot asks once the kernel has mounted that.
 */
export function assertComputerServed(runtime: Pick<DemoRuntimeConfig, "features">, deployment: ComputerDeployment): void {
  if (runtime.features.includes("kms") && !deployment.gpuExecutorUrl) throw new Error(KGPU_EXECUTOR_NOT_SERVED);
}

/**
 * Construct the computer's kernel with its display channel.
 *
 * A `kms` profile's programs need the GPU executor. On a deployment that
 * does not serve it the boot fails here, before any kernel exists, with a
 * message that names what is missing: a kgpu program on a computer that
 * cannot serve it would otherwise fail later and piecemeal. Any other
 * profile boots on any deployment; without the executor its computer has no
 * GPU. The memory group those programs run in is not the deployment's to
 * grant: the profile declares it and the kernel creates it within the
 * computer's budget when the first grouped program starts.
 */
export function constructComputerKernel<K>(
  runtime: Pick<DemoRuntimeConfig, "features">,
  deployment: ComputerDeployment,
  construct: (options: ComputerKernelOptions) => K,
): ComputerKernel<K> {
  const executor = deployment.gpuExecutorUrl === undefined || deployment.gpuExecutorUrl === ""
    ? undefined
    : deployment.gpuExecutorUrl;
  assertComputerServed(runtime, deployment);
  // port1 goes to the kernel (BrowserComputer transfers it to the kernel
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
 * Whether a launch starts in the computer's memory group (H6).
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
 * The memory group a computer's grouped launches ask the kernel for.
 *
 * It is the one the computer's own profile declares. A computer whose profile
 * declares none still runs the image's KMS Activities, package sessions and
 * `--display=kms` terminal requests, since every computer has a kgpu display; those start in the group the image's other profiles declare,
 * when they all declare the same one. An image whose profiles declare
 * different groups, or none, gives such a computer no group, and a launch
 * that asks for one is refused (`ActiveComputer.dispatchShellCommand`,
 * `runShellCommand`, `startComputerProgram`).
 */
export function computerMemoryGroup(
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

const MEMORY_UNITS = { K: 1024, M: 1024 ** 2, G: 1024 ** 3 } as const;

/**
 * `group` with a budget of at most `maximumBytes`, the most this host's
 * memory profile gives one group.
 *
 * WHY here: the image states the size its programs want, for every host it
 * runs on, and the kernel never reduces a budget to fit; it refuses the
 * group. Safari on iPhone and iPad has room for less, and there a smaller
 * group runs the image's desktops where a refused one runs nothing.
 */
export function limitMemoryGroup(group: DemoMemoryGroupConfig, maximumBytes: number): DemoMemoryGroupConfig {
  const unit = MEMORY_UNITS[group.memory.slice(-1) as keyof typeof MEMORY_UNITS];
  const bytes = unit === undefined ? Number(group.memory) : Number(group.memory.slice(0, -1)) * unit;
  return bytes <= maximumBytes ? group : { ...group, memory: String(maximumBytes) };
}

/** The guest utility that starts a program in a memory group. The image
 * installs it here; a grouped launch names it as a user would, by its
 * basename, and the shell finds it on `PATH`. */
export const MEMORY_GROUP_UTILITY = "/usr/bin/kandelo-memgroup";

/** The characters a shell word may hold with no quoting. */
const SHELL_PLAIN_WORD = /^[A-Za-z0-9._-]+$/;

/**
 * The words that start a program in `group`, as shell text ending in `--`:
 * `kandelo-memgroup --name display --create --memory 1G --gpu --`. The
 * program and its arguments follow. `kandelo-memgroup` joins the live group
 * `group.name`, or creates it with these attributes when it does not exist
 * (one kernel decision), then execs the program in the same process, so the
 * pid, the terminal, the job and the exit status are the program's own. The
 * user whose shell runs these words creates the group and owns it.
 *
 * The shell finds the utility on its `PATH`, as it would for a user who
 * types the same line.
 *
 * WHY no quoting: the name and the memory size come from a validated
 * profile (`normalizeMemoryGroup`, demo-config.ts), whose alphabets
 * (`A-Z a-z 0-9 . _ -`, and digits with one of K, M, G) hold nothing a
 * shell reads specially. The assertion refuses a group that did not come
 * through that validation, so nothing unquoted can become shell syntax.
 */
export function memoryGroupShellPrefix(group: DemoMemoryGroupConfig): string {
  for (const [field, value] of [["name", group.name], ["memory", group.memory]] as const) {
    if (!SHELL_PLAIN_WORD.test(value)) {
      throw new Error(`A memory group's ${field} must be a plain word (A-Z a-z 0-9 . _ -), not '${value}'`);
    }
  }
  const utility = MEMORY_GROUP_UTILITY.slice(MEMORY_GROUP_UTILITY.lastIndexOf("/") + 1);
  return `${utility} --name ${group.name} --create --memory ${group.memory}${group.gpu ? " --gpu" : ""} --`;
}

/**
 * `text` as one POSIX shell word: inside single quotes every character is
 * literal, so only the single quote itself needs care. It ends the quoted
 * run, is written escaped, and the run starts again (`'` becomes `'\''`).
 */
export function shellSingleQuote(text: string): string {
  return `'${text.replaceAll("'", "'\\''")}'`;
}

/**
 * The line that runs `command` (shell text: a pipeline, a list, anything a
 * user could type) in `group`:
 * `kandelo-memgroup ... -- /bin/sh -c '<command>'`. `/bin/sh` reads the
 * command as the user's shell would have, so a compound command keeps its
 * meaning, and every program it starts is a member of the group. The line
 * is what the user sees in the terminal and finds in the shell's history,
 * and typing it again does the same thing.
 */
export function memoryGroupShellCommand(group: DemoMemoryGroupConfig, command: string): string {
  return `${memoryGroupShellPrefix(group)} /bin/sh -c ${shellSingleQuote(command)}`;
}

/**
 * Make the terminal a computer's own command leaves behind an ordinary shell.
 * Mutates `policy`.
 *
 * A `kms` computer's command is its terminal's program
 * (`ActiveComputer.startComputerProgram`): the login shell execs it, so no shell
 * waits behind it. When it exits, the terminal's after-exit program becomes
 * the same automatic login as a new terminal's, and the user lands in a
 * shell. On any other computer the command runs from the terminal's shell,
 * which is still there when the command exits, so the policy is unchanged.
 *
 * Every terminal is ordinary on every computer, so every package works
 * there. A GL program typed in one fails with the driver's one diagnostic,
 * which names the dock and `kandelo-page-terminal --display=kms`, unless
 * the user starts it through `kandelo-memgroup` themselves.
 */
export function applyComputerProgramAfterExit(
  policy: TerminalSessionPolicy,
  runtime: Pick<DemoRuntimeConfig, "memoryGroup" | "features">,
): void {
  if (runtime.memoryGroup === undefined || !runtime.features.includes("kms")) return;
  policy.afterExit = {
    ...policy.initial,
    argv: policy.initial.argv.slice(),
    ...(policy.initial.env ? { env: policy.initial.env.slice() } : {}),
  };
}
