// The KMS pane's kgpu device notice, rendered (slice 6 Task 5 review m1).
// The session's pane_shows_down_and_restarts checks gpuDeviceNotice; this
// renders the component the Modeset pane mounts. No DOM runs here, so the
// Restart click is exercised in a browser instead, against a real kernel
// whose device went down (kgpu-reset.spec.ts,
// `restart_button_restarts_the_device`).
import assert from "node:assert/strict";
import { test } from "node:test";
import * as React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { GpuDeviceToast, restartErrorFor } from "./GpuDeviceToast";
import { GPU_DOWN_TEXT, type GpuDeviceState } from "../../../../../web-libs/kandelo-session/src/gpu-device-state";

const restart = async () => {};
const render = (state: GpuDeviceState | null) =>
  renderToStaticMarkup(React.createElement(GpuDeviceToast, { state, restart }));

test("pane_shows_down_and_restarts: a down device shows the text and a Restart button", () => {
  const down = render({ state: "down", resets: 4 });
  assert.match(down, new RegExp(GPU_DOWN_TEXT));
  assert.match(down, /data-testid="kms-gpu-restart"[^>]*>Restart</);
  assert.match(down, /data-error="true"/);
});

test("a restarting device shows its reset count and no button; an up one nothing", () => {
  const restarting = render({ state: "restarting", resets: 2, delayMs: 100 });
  assert.match(restarting, /GPU reset 2; restarting/);
  assert.doesNotMatch(restarting, /kms-gpu-restart/);
  assert.equal(render({ state: "up", resets: 2 }), "");
  assert.equal(render(null), "");
});

test("restart_error_clears_on_a_new_state: a failure shows only under the state it failed in", () => {
  const down: GpuDeviceState = { state: "down", resets: 4 };
  const failure = { state: down, message: "no kernel attached" };
  assert.equal(restartErrorFor(failure, down), "no kernel attached");
  // The kernel reports again (a new object, even for the same state).
  assert.equal(restartErrorFor(failure, { state: "down", resets: 4 }), null);
  assert.equal(restartErrorFor(failure, { state: "up", resets: 0 }), null);
  assert.equal(restartErrorFor(null, down), null);
});
