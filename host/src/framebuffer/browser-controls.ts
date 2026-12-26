/**
 * Browser-side input helpers for framebuffer demos.
 *
 * Rendering stays in `canvas-renderer.ts`, and keys go through
 * `BrowserInputSource`. This module locks the mouse to the canvas and passes
 * its motion on. Touch devices have no Pointer Lock; capture requests from
 * touch input are ignored so a tap never strands the user in locked mode.
 */

import { hostPointerLost, hostPointerRecord } from "../input/host-input.js";

export interface PointerLockMouseOptions {
  /** Automatically request pointer lock from a canvas click. */
  requestPointerLockOnClick?: boolean;
  /** Return false to suppress capture/motion while no fb client is bound. */
  getEnabled?: () => boolean;
  onCaptureChange?: (captured: boolean) => void;
}

export interface PointerLockMouseHandle {
  requestCapture(): void;
  releaseCapture(): void;
  releaseButtons(): void;
  isCaptured(): boolean;
  close(): void;
}

export function attachPointerLockMouse(
  canvas: HTMLCanvasElement,
  report: (record: Uint8Array) => void,
  opts: PointerLockMouseOptions = {},
): PointerLockMouseHandle {
  const doc = canvas.ownerDocument;
  const win = doc.defaultView;
  const requestPointerLockOnClick = opts.requestPointerLockOnClick ?? true;
  const getEnabled = opts.getEnabled ?? (() => true);
  let closed = false;
  const captured = () => doc.pointerLockElement === canvas;

  const notifyCapture = () => {
    opts.onCaptureChange?.(captured());
  };

  const requestCapture = () => {
    if (closed || !getEnabled()) return;
    canvas.focus();
    // A tap must never lock the pointer: touch devices have no Esc key,
    // so locked mode would have no way back out.
    if (lastPointerType === "touch") return;
    if (!captured()) {
      // Touch-only platforms reject the request; swallow the rejection.
      const request = canvas.requestPointerLock() as unknown;
      if (request instanceof Promise) request.catch(() => {});
    }
  };

  const releaseButtons = () => report(hostPointerLost());

  const releaseCapture = () => {
    releaseButtons();
    if (captured()) {
      doc.exitPointerLock();
    }
  };

  const onClick = () => {
    if (requestPointerLockOnClick) requestCapture();
  };

  const onMouse = (e: MouseEvent) => {
    if (!captured() || !getEnabled()) return;
    const moved = e.type === "mousemove";
    if (!moved) e.preventDefault();
    const { width, height } = canvas.getBoundingClientRect();
    report(hostPointerRecord(e, {
      x: moved ? e.movementX : 0,
      y: moved ? e.movementY : 0,
      width,
      height,
      relative: true,
    }));
  };

  const onContextMenu = (e: MouseEvent) => {
    e.preventDefault();
  };

  let lastPointerType = "";

  const onPointerDown = (e: PointerEvent) => {
    lastPointerType = e.pointerType;
  };

  const onPointerLockChange = () => {
    if (!captured()) releaseButtons();
    notifyCapture();
  };

  const onWindowBlur = () => {
    releaseCapture();
  };

  canvas.addEventListener("click", onClick);
  canvas.addEventListener("mousemove", onMouse);
  canvas.addEventListener("mousedown", onMouse);
  canvas.addEventListener("contextmenu", onContextMenu);
  canvas.addEventListener("pointerdown", onPointerDown);
  doc.addEventListener("mouseup", onMouse);
  doc.addEventListener("pointerlockchange", onPointerLockChange);
  win?.addEventListener("blur", onWindowBlur);
  notifyCapture();

  return {
    requestCapture,
    releaseCapture,
    releaseButtons,
    isCaptured: captured,
    close: () => {
      if (closed) return;
      closed = true;
      releaseCapture();
      canvas.removeEventListener("click", onClick);
      canvas.removeEventListener("mousemove", onMouse);
      canvas.removeEventListener("mousedown", onMouse);
      canvas.removeEventListener("contextmenu", onContextMenu);
      canvas.removeEventListener("pointerdown", onPointerDown);
      doc.removeEventListener("mouseup", onMouse);
      doc.removeEventListener("pointerlockchange", onPointerLockChange);
      win?.removeEventListener("blur", onWindowBlur);
      opts.onCaptureChange?.(false);
    },
  };
}
