// The kgpu device's state in the session (Rust GPU slice 6 ruling H9).
//
// The kernel decides whether a reset device restarts (ruling G6, Rust);
// the kernel worker relays each decision as a GpuDeviceState, the host
// reports it through `onGpuDeviceState`, and the embedder hands it to
// `KernelHost.setGpuDeviceState`. This module only says what a display
// pane shows for that state, and what its control does: the policy stays
// in Rust, and nothing here decides a restart on its own.
import type { GpuDeviceState } from "../../../host/src/kgpu/kgpu-host";

export type { GpuDeviceState };

/** The text a KMS pane shows while the kernel keeps the device down. */
export const GPU_DOWN_TEXT = "GPU stopped after repeated resets";
/** The text while the device is down because its restart did not finish
 * within the kernel's bound. */
export const GPU_RESTART_TIMED_OUT_TEXT = "GPU stopped: its restart did not finish";

export interface GpuDeviceNotice {
  /** What the pane shows over the display. */
  text: string;
  /** "Restart" only while the device is down: the embedder's restart
   * (`restartGpu()`), the one way out of the kernel's limit. */
  action: { label: "Restart"; run: () => Promise<void> } | null;
}

/** The notice for `state`, or null while the device is up (or has never
 * been reset). `restartGpu` is the host's (`KernelHost.restartGpu`). */
export function gpuDeviceNotice(
  state: GpuDeviceState | null,
  restartGpu: () => Promise<void>,
): GpuDeviceNotice | null {
  if (state === null || state.state === "up") return null;
  if (state.state === "restarting") {
    return { text: `GPU reset ${state.resets}; restarting`, action: null };
  }
  // A reset whose kernel entry failed decided no restart: say so, not the
  // restart limit (slice 6 Task 5 review m3).
  // Nor is a restart that did not serve within the kernel's bound
  // (slice 7 ruling T1).
  const text = state.resetFailed !== undefined ? `GPU stopped: its reset failed (${state.resetFailed})`
    : state.restartTimedOut === true ? GPU_RESTART_TIMED_OUT_TEXT : GPU_DOWN_TEXT;
  return { text, action: { label: "Restart", run: restartGpu } };
}
