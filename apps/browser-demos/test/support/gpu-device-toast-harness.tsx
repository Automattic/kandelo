// Mounts the Modeset pane's kgpu device notice (GpuDeviceToast) on its own,
// so a browser test can click its Restart button against a real kernel
// (kgpu-reset.spec.ts, `restart_button_restarts_the_device`). The app's unit
// tests render the component without a DOM, so they cannot click it.
import * as React from "react";
import { flushSync } from "react-dom";
import { createRoot } from "react-dom/client";
import { GpuDeviceToast } from "../../pages/kandelo/panes/GpuDeviceToast";
import type { GpuDeviceState } from "../../../../web-libs/kandelo-session/src/gpu-device-state";

export function mountGpuDeviceToast(container: HTMLElement, restart: () => Promise<void>) {
  const root = createRoot(container);
  return {
    show(state: GpuDeviceState | null): void {
      flushSync(() => root.render(<GpuDeviceToast state={state} restart={restart} />));
    },
    unmount(): void {
      root.unmount();
    },
  };
}
