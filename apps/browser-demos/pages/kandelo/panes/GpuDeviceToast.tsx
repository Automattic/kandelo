// The KMS pane's kgpu device notice (Rust GPU slice 6 ruling H9): what the
// kernel decided about the device, and, while it is down, the embedder's
// Restart. The pane renders this; it decides nothing about restarts.
import * as React from "react";
import { gpuDeviceNotice, type GpuDeviceState } from "../../../../../web-libs/kandelo-session/src/gpu-device-state";

/** A failed restart, and the device state it was shown under. */
export interface RestartFailure {
  state: GpuDeviceState | null;
  message: string;
}

/** The restart failure to show under `state`: one belongs to the state it
 * failed under, so the next state the kernel reports clears it (each
 * report is a new object; slice 6 Task 5 review m1). */
export function restartErrorFor(failure: RestartFailure | null, state: GpuDeviceState | null): string | null {
  return failure && failure.state === state ? failure.message : null;
}

export function GpuDeviceToast({ state, restart }: {
  state: GpuDeviceState | null;
  restart: () => Promise<void>;
}): React.ReactElement | null {
  const [failure, setFailure] = React.useState<RestartFailure | null>(null);
  const notice = gpuDeviceNotice(state, restart);
  if (!notice) return null;
  const error = restartErrorFor(failure, state);
  return (
    <div className="kdemo-toast" data-error={notice.action ? "true" : undefined}
      data-testid="kms-gpu-state" role="status" aria-live="polite">
      {notice.text}
      {notice.action && (
        <button type="button" data-testid="kms-gpu-restart" onClick={() => {
          setFailure(null);
          notice.action!.run().catch((err: unknown) =>
            setFailure({ state, message: err instanceof Error ? err.message : String(err) }));
        }}>{notice.action.label}</button>
      )}
      {error && <> · restart failed: {error}</>}
    </div>
  );
}
