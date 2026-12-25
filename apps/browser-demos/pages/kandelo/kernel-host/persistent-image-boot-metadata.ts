import type { BrowserKernel } from "@host/browser-kernel-host";
import {
  KANDELO_DEMO_CONFIG_PATH,
  MAX_KANDELO_DEMO_CONFIG_BYTES,
  parseKandeloDemoConfig,
  resolveDemoInit,
  validateKandeloDemoConfig,
  type KandeloDemoConfig,
} from "../../../../../web-libs/kandelo-session/src/demo-config";
import { MAX_DINIT_SERVICE_CLOSURE, MAX_DINIT_SERVICE_FILE_BYTES, parseDinitBootTargets } from "../../../../../web-libs/kandelo-session/src/dinit-boot-targets";
import {
  EXPERIMENTAL_TERMINAL_SESSION_PATH,
  MAX_EXPERIMENTAL_TERMINAL_SESSION_BYTES,
  parseExperimentalTerminalSession,
  type ExperimentalTerminalSession,
} from "../../../../../web-libs/kandelo-session/src/experimental-terminal-session";
import type { StoredComposition } from "./fixed-persistence-image";
import {
  assertTerminalProgram,
  noMachineMessage,
  resolveImageProfileId,
  shellCommandWithoutTerminalMessage,
} from "./image-composer";

type DiskFiles = Pick<BrowserKernel, "readFileRangeFromVfs">;

/** What the mounted disk says about its own machine. Null: it does not describe one. */
export async function readDiskDemoConfig(kernel: DiskFiles): Promise<KandeloDemoConfig | null> {
  const bytes = await kernel.readFileRangeFromVfs(KANDELO_DEMO_CONFIG_PATH, 0, MAX_KANDELO_DEMO_CONFIG_BYTES + 1);
  if (bytes === null) return null;
  if (bytes.byteLength > MAX_KANDELO_DEMO_CONFIG_BYTES) {
    throw new Error(`${KANDELO_DEMO_CONFIG_PATH} exceeds ${MAX_KANDELO_DEMO_CONFIG_BYTES} bytes`);
  }
  const config = parseKandeloDemoConfig(new TextDecoder("utf-8", { fatal: true }).decode(bytes));
  if (config === null) throw new Error(`${KANDELO_DEMO_CONFIG_PATH} is unsupported`);
  validateKandeloDemoConfig(config);
  return config;
}

async function readDiskTerminalSession(kernel: DiskFiles): Promise<ExperimentalTerminalSession | null> {
  const bytes = await kernel.readFileRangeFromVfs(
    EXPERIMENTAL_TERMINAL_SESSION_PATH, 0, MAX_EXPERIMENTAL_TERMINAL_SESSION_BYTES + 1);
  if (bytes === null) return null;
  if (bytes.byteLength > MAX_EXPERIMENTAL_TERMINAL_SESSION_BYTES) {
    throw new Error(`${EXPERIMENTAL_TERMINAL_SESSION_PATH} exceeds ${MAX_EXPERIMENTAL_TERMINAL_SESSION_BYTES} bytes`);
  }
  return parseExperimentalTerminalSession(new TextDecoder("utf-8", { fatal: true }).decode(bytes));
}

/**
 * Read a saved computer's machine from its mounted disk. The disk is the only
 * description of it: a change that somebody made there counts from the next
 * boot on, as it does for the programs that read the same files.
 */
export async function readDiskMachine(
  kernel: DiskFiles & Pick<BrowserKernel, "statVfsPath">,
  requested: { profileId: string | null; source: string | null },
  /** Check the terminal's programs. After its first start, a computer's own files are its user's to change. */
  firstStart: boolean,
): Promise<StoredComposition> {
  const imageConfig = await readDiskDemoConfig(kernel);
  if (imageConfig === null) throw new Error(noMachineMessage("The computer's disk"));
  const terminalSession = await readDiskTerminalSession(kernel);
  const profileId = resolveImageProfileId(imageConfig, requested.profileId, requested.source);
  const init = resolveDemoInit(imageConfig, profileId);
  if (terminalSession === null && init !== null && "shellCommand" in init) {
    throw new Error(shellCommandWithoutTerminalMessage("The computer's disk"));
  }
  if (firstStart && terminalSession !== null) {
    for (const program of [terminalSession.initial, terminalSession.afterExit]) {
      if (program === undefined) continue;
      assertTerminalProgram(program.path, await kernel.statVfsPath(program.path));
    }
  }
  return { imageConfig, profileId, terminalSession, requiredServices: await persistentImageServices(kernel, imageConfig, profileId) };
}

/** Whether an older computer's disk still agrees with the page's record of its image. */
export async function assertPersistentImageBootMetadata(
  kernel: DiskFiles,
  composition: StoredComposition,
): Promise<void> {
  const config = await readDiskDemoConfig(kernel);
  if (config === null || JSON.stringify(config) !== JSON.stringify(composition.imageConfig)) {
    throw new Error("persistent image boot configuration changed after composition");
  }
  const session = await readDiskTerminalSession(kernel);
  if (JSON.stringify(session) !== JSON.stringify(composition.terminalSession)) {
    throw new Error("persistent image terminal session changed after composition");
  }
  const services = await persistentImageServices(kernel, config, composition.profileId);
  if (JSON.stringify(services) !== JSON.stringify(composition.requiredServices)) {
    throw new Error("persistent image dinit service closure changed after composition");
  }
}

export async function persistentImageServices(
  kernel: Pick<BrowserKernel, "readFileRangeFromVfs">,
  config: KandeloDemoConfig,
  profileId: string,
): Promise<string[]> {
  const init = resolveDemoInit(config, profileId);
  const pending = init !== null && "target" in init ? [init.target] : [];
  const seen = new Set<string>();
  const services: string[] = [];
  while (pending.length > 0) {
    const name = pending.pop()!;
    if (seen.has(name)) continue;
    seen.add(name);
    services.push(name);
    if (seen.size > MAX_DINIT_SERVICE_CLOSURE) {
      throw new Error(`persistent image dinit tree exceeds ${MAX_DINIT_SERVICE_CLOSURE} services`);
    }
    const bytes = await kernel.readFileRangeFromVfs(`/etc/dinit.d/${name}`, 0, MAX_DINIT_SERVICE_FILE_BYTES + 1);
    if (bytes === null) throw new Error(`persistent image dinit service is missing: ${name}`);
    for (const dependency of parseDinitBootTargets(bytes, name)) pending.push(dependency);
  }
  return services;
}
