/**
 * Run a package build inside a Kandelo machine (Node host only).
 *
 * A cross-compiled build that compiles and runs helper programs runs them on
 * the build machine, so whatever they generate describes the build machine
 * rather than the Kandelo target. This runner lets a recipe run its whole
 * build — configure, make, helpers, compiling and linking — inside a booted
 * Kandelo machine through the guest toolchain instead.
 *
 * Node-only by design: the browser host has no host-directory mount backend,
 * and package builds run on the Node host. See docs/package-management.md,
 * "Building inside Kandelo".
 */
import { mkdirSync } from "node:fs";
import { join } from "node:path";

import { NodeKernelHost } from "./node-kernel-host";
import { validateGuestBuildRequest, type GuestBuildRequest } from "./guest-build-request";
import { SDK_DRIVER_PROGRAMS, type SdkToolDecision } from "./sdk-tool-delegation";

export { GUEST_BUILD_WORKSPACE, validateGuestBuildRequest } from "./guest-build-request";
export type { GuestBuildInput, GuestBuildRequest, GuestBuildMount, GuestBuildPlan } from "./guest-build-request";

export interface GuestBuildRun {
  /** The kernel Wasm module bytes. */
  kernelWasm: Uint8Array;
  /** The build image (`.vfs` or `.kandelo-disk`) the machine boots as `/`. */
  image: Uint8Array;
  request: GuestBuildRequest;
  /** Receives guest stdout and stderr, in the order the host sees them. */
  log: (chunk: Uint8Array) => void;
}

export interface GuestBuildResult {
  /** The guest command's exit status; 124 when it timed out. */
  exitCode: number;
  timedOut: boolean;
  /** With SDK tool delegation on: how many SDK tool runs ran where. */
  sdkTools?: { native: number; guest: number };
}

/** Exit status reported for a command stopped by its timeout, as timeout(1) does. */
export const GUEST_BUILD_TIMEOUT_EXIT = 124;

function arrayBufferOf(bytes: Uint8Array): ArrayBuffer {
  return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer;
}

/** Boot a machine, run the request's command once, and tear the machine down. */
export async function runGuestBuild(run: GuestBuildRun): Promise<GuestBuildResult> {
  const plan = validateGuestBuildRequest(run.request);
  // The guest HOME and TMPDIR are inside the workspace; they must exist before
  // the command starts, because nothing in the guest creates them.
  mkdirSync(join(run.request.workspace, ".home"), { recursive: true });
  mkdirSync(join(run.request.workspace, ".tmp"), { recursive: true });

  const sdkTools = plan.sdkDriver === undefined ? undefined : { native: 0, guest: 0 };
  const encoder = new TextEncoder();
  // Every run that stays in the guest says why, so a build that expected to
  // be fast can be traced to the command that was not delegated.
  const decided = (decision: SdkToolDecision) => {
    if (decision.delegated) {
      sdkTools!.native++;
    } else {
      sdkTools!.guest++;
      run.log(encoder.encode(
        `guest-build: ${decision.name} ran in the guest: ${decision.reason ?? "refused"}\n`,
      ));
    }
  };
  const host = new NodeKernelHost({
    rootfsImage: run.image,
    extraMounts: plan.mounts,
    sdkToolDelegation: plan.sdkDriver === undefined ? undefined : {
      programs: SDK_DRIVER_PROGRAMS,
      driver: plan.sdkDriver,
      onDecision: decided,
    },
    onStdout: (_pid, bytes) => run.log(bytes),
    onStderr: (_pid, bytes) => run.log(bytes),
    // WHY no imageBuildDeterminism: its clock restarts at the epoch for every
    // new process, so a later compiler step can write an output older than the
    // input it was made from, and make then rebuilds or skips the wrong
    // targets. Builds stay reproducible because tools take dates from
    // SOURCE_DATE_EPOCH, and the double-build checks prove it.
  });
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    await host.init(arrayBufferOf(run.kernelWasm));
    const { exit } = await host.spawnFromVfs(plan.argv[0], plan.argv, {
      env: plan.env,
      cwd: plan.cwd,
      uid: 0,
      gid: 0,
    });
    const timedOut = new Promise<"timeout">((resolve) => {
      timer = setTimeout(() => resolve("timeout"), plan.timeoutMs);
    });
    const outcome = await Promise.race([exit, timedOut]);
    if (outcome === "timeout") {
      return { exitCode: GUEST_BUILD_TIMEOUT_EXIT, timedOut: true, ...(sdkTools && { sdkTools }) };
    }
    return { exitCode: outcome, timedOut: false, ...(sdkTools && { sdkTools }) };
  } finally {
    if (timer !== undefined) clearTimeout(timer);
    // Destroying the host ends every guest process, including a timed-out
    // command and anything it left running in the background.
    await host.destroy().catch(() => {});
  }
}
