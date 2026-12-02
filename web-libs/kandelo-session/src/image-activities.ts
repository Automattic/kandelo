import {
  genericDemoPresentation, resolveDemoAssets, resolveDemoDockActions, resolveDemoExchange,
  resolveDemoGuide, resolveDemoIdentity, resolveDemoInit, resolveDemoPresentation,
  resolveDemoRuntime, resolveDemoWeb, resolveDemoActivity, type KandeloDemoConfig, type ActivityCategory,
} from "./demo-config";
import type { SessionLaunch } from "./package-sessions";
import { activityUnavailableOnMachine, launchBackendOnMachine } from "./kgpu-display";

export interface ImageActivity {
  id: string;
  title: string;
  summary: string;
  command: string;
  launch: SessionLaunch;
  unavailable?: string;
  category?: ActivityCategory;
  share?: string;
  hidden?: boolean;
}

export interface ImageActivityController {
  list(): Promise<ImageActivity[]>;
  prepare(id: string, progress: (message: string) => void, assertCurrent: () => void): Promise<ImageActivity>;
}

/**
 * `machine.kgpuDisplay` says whether the computer the Activity would run in
 * is a kgpu display machine (Rust GPU slice 6 ruling H6): Activities do not
 * cross machine kinds, and every KMS launch on a display machine is grouped
 * (a framebuffer launch stays ordinary; see `launchBackendOnMachine`).
 */
export function imageActivity(config: KandeloDemoConfig, id: string, bootProfileId: string,
  machine: { kgpuDisplay: boolean } = { kgpuDisplay: false }): ImageActivity {
  if (!Object.hasOwn(config.profiles ?? {}, id)) throw new Error(`Unknown image activity: ${id}`);
  const identity = resolveDemoIdentity(config, id);
  const init = resolveDemoInit(config, id);
  const runtime = resolveDemoRuntime(config, id);
  const web = resolveDemoWeb(config, id);
  const declaredActivity = resolveDemoActivity(config, id);
  const display = runtime.features.includes("kms") ? "kms" : runtime.features.includes("framebuffer") ? "framebuffer" : undefined;
  const presentation = resolveDemoPresentation(config, id);
  const activity: ImageActivity = {
    id, title: identity?.title ?? id, summary: identity?.summary ?? "",
    category: declaredActivity?.category ?? (web?.requiredPorts.length ? "services" : "apps"),
    ...(declaredActivity?.share ? { share: declaredActivity.share } : {}),
    ...(declaredActivity?.visible === false ? { hidden: true } : {}),
    command: declaredActivity?.shellCommand ?? (init !== null && "shellCommand" in init ? init.shellCommand : ":"),
    launch: { ...(runtime.executionBackend === undefined ? {} : { executionBackend: runtime.executionBackend }), executable: "/bin/sh", args: [], cwd: "/", requires: [], surface: display ? "display" : "terminal",
      ...(display ? { display } : {}), ...(presentation?.displayScale === undefined ? {} : { displayScale: presentation.displayScale }) },
  };
  if (machine.kgpuDisplay && activity.launch.surface === "display") {
    activity.launch = { ...activity.launch, executionBackend: launchBackendOnMachine("kgpu", activity.launch) };
  }
  if (declaredActivity?.shellCommand !== undefined && web?.requiredPorts.length) {
    activity.launch = { surface: "web", host: "localhost", port: web.requiredPorts[0], path: "/" };
  } else if (declaredActivity?.shellCommand === undefined && init !== null && !("shellCommand" in init)) {
    if (id === bootProfileId && web?.requiredPorts.length) {
      activity.launch = { surface: "web", host: "localhost", port: web.requiredPorts[0], path: "/" };
    } else {
      activity.unavailable = "This declaration starts machine init, not an application. It needs a supervised runtime service definition; launching it will not reboot the computer.";
    }
  }
  // Last, so the machine-kind boundary is the reason shown: it holds
  // whatever the profile declares.
  const crossesMachineKind = activityUnavailableOnMachine(runtime, machine.kgpuDisplay);
  if (crossesMachineKind !== undefined) activity.unavailable = crossesMachineKind;
  return activity;
}

export function imageActivityPresentation(config: KandeloDemoConfig, id: string) {
  return {
    presentation: resolveDemoPresentation(config, id) ?? genericDemoPresentation(),
    guide: resolveDemoGuide(config, id), exchange: resolveDemoExchange(config, id),
    dockActions: resolveDemoDockActions(config, id), assets: resolveDemoAssets(config, id),
  };
}
