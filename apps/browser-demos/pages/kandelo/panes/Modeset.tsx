// Modeset pane — mirrors the Framebuffer pane: never spawns the renderer,
// only attaches an OffscreenCanvas + stats SAB for the kernel-worker's
// vblank pump. Stats slot layout is set by tickVblank in kernel/driver.ts.

import * as React from "react";
import { useDemoExchange, useActiveComputer, usePresentation, useStatus } from "../kernel-host/react";
import {
  KMS_PRIMARY_CRTC,
  type KmsDisplayHandle,
} from "../../../../../web-libs/kandelo-session/src/kernel-host";
import { stopDeviceOwner } from "../../../../../web-libs/kandelo-session/src/device-owner";
import { formatKmsGeometry, kmsClientToModePixel, kmsPointerGeometry } from "../../../../../web-libs/kandelo-session/src/kms-pointer";
import { describeClipboardPasteFailure } from "../../../../../web-libs/kandelo-session/src/clipboard-paste";
import { DemoSurfaceDockControls } from "./Framebuffer";
import { useDockActions } from "./DockActions";
import { useExchangeDrop } from "../app/exchange-drop";
import { ExchangeDropOverlay, ExchangePickControl } from "../app/ExchangeToasts";
import { useFittedCanvasStyle } from "./canvasFit";
import { kmsStatusLabel } from "./kms-status";
import { type GpuDeviceState } from "../../../../../web-libs/kandelo-session/src/gpu-device-state";
import { GpuDeviceToast } from "./GpuDeviceToast";
import { DesktopCopyToast } from "./DesktopCopyToast";

// modeset.c hardcodes 1920×1080 (CANVAS_W/CANVAS_H). The kernel-side
// auto-attach resizes the OffscreenCanvas drawing buffer to match the
// FB before `getContext("webgl2")`. The placeholder HTMLCanvas in the
// main thread keeps whatever `width`/`height` we set BEFORE
// `transferControlToOffscreen()` only until the worker commits a
// differently-sized bitmap — Chrome then reflects the committed size
// back into the placeholder attributes (observed: the webgl2-scanout
// presenter's display-sized buffer shows up in `canvas.width`). The
// pointer math therefore maps through the kernel-reported scanout
// dims (stats slots 2/3, `fbDims` below). These constants only seed the
// canvas; input waits for the guest's actual scanout dimensions.
const MODESET_FB_W = 1920;
const MODESET_FB_H = 1080;

export interface ModesetProps {
  activityTerminalPath?: string;
  /** Hidden panes remain mounted to advertise their display size. */
  active?: boolean;
  dragProps?: import("./PaneHead").PaneHeadDragProps;
  onCollapse?: () => void;
  onMaximize?: () => void;
  isMax?: boolean;
  onDockControlsChange?: (controls: React.ReactNode | null) => void;
  /** CRTC to bind the canvas to. Defaults to 1 (the single CRTC the
   *  kernel currently advertises via MODE_GETRESOURCES). */
  crtcId?: number;
  onOwnerChange?: (pid: number | null) => void;
}

interface KmsStats {
  ownerPid: number | null;
  /** The frame the canvas shows. */
  width: number;
  height: number;
  /** The program's mode when the frame is not it (a kgpu display
   *  computer's display-sized frame), else 0 (stats slots 10/11). */
  modeWidth: number;
  modeHeight: number;
  commitCount: number;
  presentCount: number;
  lastFrameUs: number;
  /** Presenter id from stats slot 7: 1 = legacy 2d blit, 2 = WebGL2
   *  scanout presenter, 3 = program-owned WebGL2 (the app — e.g. a GPU
   *  compositor — renders the canvas itself; pump stood down), 4 = the
   *  kgpu GPU worker's presenter (a kgpu display computer), 0 = nothing
   *  painting this canvas. See kms-status.ts. */
  renderer: number;
}

const ZERO_STATS: KmsStats = {
  ownerPid: null,
  width: 0,
  height: 0,
  modeWidth: 0,
  modeHeight: 0,
  commitCount: 0,
  presentCount: 0,
  lastFrameUs: 0,
  renderer: 0,
};

export const Modeset: React.FC<ModesetProps> = ({ active = true, crtcId = KMS_PRIMARY_CRTC, onDockControlsChange, onOwnerChange, activityTerminalPath }) => {
  const host = useActiveComputer();
  const status = useStatus();
  // Dropping files on the display (KMS, or a Wayland desktop drawn on it)
  // offers them to the computer through Kandelo exchange.
  const exchangeDrop = useExchangeDrop(status === "running");
  const presentation = usePresentation();
  const exchangeHints = useDemoExchange();
  // A paste gesture over the computer that never reached the guest (the
  // `clipboard` runtime feature). Shown until dismissed or replaced.
  const [pasteError, setPasteError] = React.useState<string | null>(null);
  const [pointerLocked, setPointerLocked] = React.useState(false);
  const [pointerLockError, setPointerLockError] = React.useState<string | null>(null);
  const pointerLockEnabledRef = React.useRef(false);
  pointerLockEnabledRef.current = active && status === "running" && !presentation.hostPointer;
  React.useEffect(
    () => host.subscribeClipboardPasteFailures((failure) => {
      setPasteError(describeClipboardPasteFailure(failure));
    }),
    [host],
  );
  const [clipboard, setClipboard] = React.useState(() => host.getClipboardState());
  React.useEffect(() => {
    setClipboard(host.getClipboardState());
    return host.subscribeClipboardState(setClipboard);
  }, [host]);
  const copyDesktopText = React.useCallback(() => host.copyDesktopText(), [host]);
  const stageRef = React.useRef<HTMLDivElement>(null);
  const slotRef = React.useRef<HTMLDivElement>(null);
  const surfaceRef = React.useRef<HTMLDivElement>(null);
  const handleRef = React.useRef<KmsDisplayHandle | null>(null);
  // The same handle as state, for effects that must start once it exists
  // (the stats drain); input callbacks read handleRef.
  const [handle, setHandle] = React.useState<KmsDisplayHandle | null>(null);
  const [canvas, setCanvas] = React.useState<HTMLCanvasElement | null>(null);
  const releaseInputRef = React.useRef<(() => void) | null>(null);
  const [error, setError] = React.useState<string | null>(null);
  const [stats, setStats] = React.useState<KmsStats>(ZERO_STATS);
  // The kgpu device's state as the kernel decided it (ruling H9): while it
  // is down the pane offers the embedder's restart.
  const [gpuState, setGpuState] = React.useState<GpuDeviceState | null>(() => host.getGpuDeviceState());
  React.useEffect(() => {
    setGpuState(host.getGpuDeviceState());
    return host.subscribeGpuDeviceState(setGpuState);
  }, [host]);
  const restartGpu = React.useCallback(() => host.restartGpu(), [host]);
  // The flip counter tells a dock action when its replacement is drawing.
  const readPresentCount = React.useCallback(() => {
    const counters = handleRef.current?.stats;
    return counters ? Atomics.load(counters, 0) : 0;
  }, []);
  const stopDisplayProgram = React.useCallback(async () => {
    const counters = handleRef.current?.stats;
    const owner = counters && counters.length > 8 ? Atomics.load(counters, 8) : 0;
    // The display may belong to a program launched from another terminal.
    // Interrupting the primary shell cannot stop that device owner.
    if (owner) await stopDeviceOwner(host, owner, { timeoutMs: 10_000 });
    else await host.interruptShellForeground({ timeoutMs: 10_000 });
  }, [host]);
  const dockActions = useDockActions("kms", status === "running" ? stats.presentCount : null,
    stopDisplayProgram, readPresentCount, activityTerminalPath);

  // Mount the host's display canvas for this CRTC rather than rendering one:
  // a program's WebGL context is bound to that canvas for good, so a
  // remounted pane must show the same element (see
  // ActiveComputer.kmsDisplayCanvas). The slot is React-childless, so React
  // never reconciles the canvas; on unmount the canvas leaves with the old
  // slot, and the next mount's appendChild moves it here.
  //
  // The size is the wasm program's framebuffer, set before
  // `transferControlToOffscreen()`: the placeholder HTMLCanvas keeps it as
  // its `.width`/`.height` after transfer, and the OffscreenCanvas inherits
  // it too. The drawing buffer must be 1920×1080 so
  // `glViewport(0, 0, 1920, 1080)` covers the full surface. (The pointer
  // scaler does NOT read `canvas.width` — it maps through the live scanout
  // dims in stats slots 2/3, `fbDims` below.)
  React.useLayoutEffect(() => {
    if (status !== "booting" && status !== "running") return;
    const slot = slotRef.current;
    if (!slot) return;
    const display = host.kmsDisplayCanvas(crtcId, { width: MODESET_FB_W, height: MODESET_FB_H });
    display.classList.add("kmodeset-canvas");
    display.dataset.kandeloDisplay = "kms";
    display.tabIndex = 0;
    // No cursor plane here: the GPU worker composites the cursor into each
    // frame (Rust GPU slice 6 ruling H4).
    if (display.parentNode !== slot || slot.childElementCount !== 1) slot.replaceChildren(display);
    setCanvas(display);
  }, [host, status, crtcId]);

  // Attach the canvas as soon as we have one and the kernel is up. The pane
  // mounts during boot (ComputerView) — hidden, but laid out — so attaching
  // then lets the display report its size before the computer's command
  // starts a mode-picking client.
  React.useEffect(() => {
    if (status !== "booting" && status !== "running") return;
    if (!canvas) return;
    if (handleRef.current) return;

    try {
      const displayViewport = stageRef.current;
      if (!displayViewport) throw new Error("KMS display viewport is not mounted");
      // The canvas fits guest pixels; the containing viewport owns monitor
      // size. Observing the fitted canvas lets a guest's first surface resize
      // withdraw the connector mode it is about to present.
      const attached = host.attachKmsDisplay(canvas, crtcId, { displayViewport });
      if (!attached) {
        setError("This computer has no KMS display");
        return;
      }
      handleRef.current = attached;
      setHandle(attached);
      setError(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }

    return () => {
      handleRef.current?.close();
      handleRef.current = null;
      setHandle(null);
    };
  }, [host, status, crtcId, canvas]);

  // Report the pointer to the computer. Pointer events cover mouse, touch and
  // pen with one listener set; a touch acts as a left-button mouse. The pane
  // decides which pointer owns a gesture and maps page points to pixels of the
  // mode. What they mean to each mouse device, the kernel decides.
  React.useEffect(() => {
    if (status !== "running") return;
    if (!canvas) return;

    let closed = false;
    let lastPointerType = "";
    let activePointerId: number | null = null;
    // The mode the pointer math must map into (`pointerGeometry`): on a
    // kgpu display computer the shown frame's own geometry, elsewhere the
    // stats slots'. Do NOT read `canvas.width` here: after
    // `transferControlToOffscreen()` the placeholder's width/height
    // reflect whatever bitmap the worker last committed — under the
    // webgl2-scanout presenter that's the DISPLAY size, not the
    // framebuffer. On a kgpu display computer the frame is display-sized
    // with the mode letterboxed in it, at the rectangle Rust published.
    // Before the first frame there is no valid input coordinate space,
    // even if layout emits pointerenter.
    const fbDims = () => {
      const geometry = handleRef.current?.pointerGeometry() ?? null;
      return geometry ? { w: geometry.mode.width, h: geometry.mode.height } : null;
    };
    const toCanvasCoords = (clientX: number, clientY: number) => {
      const geometry = handleRef.current?.pointerGeometry() ?? null;
      if (!geometry) return null;
      // The frame keeps its aspect inside the element (CSS
      // `object-fit: contain` or the presenter's own viewport), and the
      // mode lies in the frame at its rectangle; bar-area pointers clamp
      // to the nearest mode edge.
      return kmsClientToModePixel(canvas.getBoundingClientRect(), geometry, clientX, clientY);
    };
    const send = (e: PointerEvent) => {
      const c = toCanvasCoords(e.clientX, e.clientY);
      if (!c) return;
      handleRef.current?.sendPointer(e, c.x, c.y);
      if (e.buttons === 0) activePointerId = null;
    };
    const onPointerEnter = (e: PointerEvent) => {
      if (locked()) return;
      if (activePointerId !== null && e.pointerId !== activePointerId) return;
      if (e.pointerType === "touch") return;
      send(e);
    };
    const onPointerMove = (e: PointerEvent) => {
      if (locked()) return;
      if (activePointerId !== null && e.pointerId !== activePointerId) return;
      if (e.pointerType === "touch" && e.pointerId !== activePointerId) return;
      send(e);
    };
    const onPointerDown = (e: PointerEvent) => {
      if (locked()) return;
      // One pointer owns a gesture. Another finger, pen, or hovering mouse
      // must not overwrite its position or clear its button snapshot.
      if (activePointerId !== null && e.pointerId !== activePointerId) return;
      activePointerId = e.pointerId;
      lastPointerType = e.pointerType;
      e.preventDefault();
      // Return keyboard focus from dock controls to the guest surface.
      // The image-declared evdev source scopes capture to this surface.
      canvas.focus();
      canvas.setPointerCapture(e.pointerId);
      send(e);
    };
    const onPointerUp = (e: PointerEvent) => {
      if (locked()) return;
      if (activePointerId !== null && e.pointerId !== activePointerId) return;
      if (e.pointerType === "touch") {
        if (e.pointerId !== activePointerId) return;
      }
      e.preventDefault();
      send(e);
      activePointerId = null;
    };
    const releasePointer = () => {
      activePointerId = null;
      handleRef.current?.releasePointer();
    };
    const onPointerCancel = (e: PointerEvent) => {
      if (activePointerId !== null && e.pointerId !== activePointerId) return;
      releasePointer();
    };
    const onLostPointerCapture = (e: PointerEvent) => {
      if (e.pointerId === activePointerId) releasePointer();
    };
    const doc = canvas.ownerDocument;
    const locked = () => doc.pointerLockElement === canvas;
    // Locked browsers guarantee mouse events, not pointer capture. Use only
    // that stream while locked, avoiding duplicate motion/button delivery.
    const onLockedMouse = (e: MouseEvent) => {
      if (!locked()) return;
      const dims = fbDims();
      const rect = canvas.getBoundingClientRect();
      if (!dims || rect.width <= 0 || rect.height <= 0) return;
      const scale = Math.min(rect.width / dims.w, rect.height / dims.h);
      const moved = e.type === "mousemove";
      handleRef.current?.sendPointer(e, moved ? e.movementX / scale : 0, moved ? e.movementY / scale : 0, true);
      e.preventDefault();
    };
    const onLockChange = () => {
      if (locked() && !pointerLockEnabledRef.current) { releaseLock(); return; }
      releasePointer();
      setPointerLocked(locked());
      if (locked()) {
        setPointerLockError(null);
        canvas.focus();
      }
    };
    const releaseLock = () => {
      releasePointer();
      if (locked()) doc.exitPointerLock();
    };
    const onVisibilityChange = () => {
      if (doc.hidden) releaseLock();
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape" && locked()) releaseLock();
    };
    const onLockError = (reason?: unknown) => setPointerLockError(
      "Pointer lock was denied by the browser. " +
      (reason instanceof Error ? `${reason.message} ` : "") +
      "Click the display to try again.",
    );
    const requestCapture = () => {
      if (locked() || !pointerLockEnabledRef.current || typeof canvas.requestPointerLock !== "function") return;
      setPointerLockError(null);
      canvas.focus();
      try {
        // Older browsers return void; current implementations return a Promise.
        const request = canvas.requestPointerLock() as Promise<void> | undefined;
        request?.then(() => {
          if (closed || !pointerLockEnabledRef.current) releaseLock();
        }, (reason) => { if (!closed) onLockError(reason); });
      } catch (reason) { onLockError(reason); }
    };
    const onClick = (e: MouseEvent) => {
      // Capture after the click's down/up have reached the guest. Locking on
      // pointerdown can cancel pointer capture and strand the initial press.
      // Touch has no Escape key; a tap must always remain ordinary input.
      if (e.isTrusted && lastPointerType !== "touch") {
        requestCapture();
      }
    };
    const onContextMenu = (e: Event) => e.preventDefault();
    canvas.addEventListener("pointerenter", onPointerEnter);
    canvas.addEventListener("pointermove", onPointerMove);
    canvas.addEventListener("pointerdown", onPointerDown);
    // Pointer capture routes up/cancel to the canvas even when the
    // pointer is released outside it, so button state clears without a
    // document-level mouseup listener.
    canvas.addEventListener("pointerup", onPointerUp);
    canvas.addEventListener("pointercancel", onPointerCancel);
    canvas.addEventListener("lostpointercapture", onLostPointerCapture);
    canvas.addEventListener("mousemove", onLockedMouse);
    canvas.addEventListener("mousedown", onLockedMouse);
    canvas.addEventListener("mouseup", onLockedMouse);
    doc.addEventListener("pointerlockchange", onLockChange);
    doc.addEventListener("pointerlockerror", onLockError);
    doc.addEventListener("visibilitychange", onVisibilityChange);
    doc.addEventListener("keydown", onKeyDown);
    window.addEventListener("blur", releaseLock);
    canvas.addEventListener("contextmenu", onContextMenu);
    canvas.addEventListener("click", onClick);
    releaseInputRef.current = releaseLock;
    return () => {
      closed = true;
      releaseLock();
      if (releaseInputRef.current === releaseLock) releaseInputRef.current = null;
      setPointerLocked(false);
      canvas.removeEventListener("pointerenter", onPointerEnter);
      canvas.removeEventListener("pointermove", onPointerMove);
      canvas.removeEventListener("pointerdown", onPointerDown);
      canvas.removeEventListener("pointerup", onPointerUp);
      canvas.removeEventListener("pointercancel", onPointerCancel);
      canvas.removeEventListener("lostpointercapture", onLostPointerCapture);
      canvas.removeEventListener("mousemove", onLockedMouse);
      canvas.removeEventListener("mousedown", onLockedMouse);
      canvas.removeEventListener("mouseup", onLockedMouse);
      doc.removeEventListener("pointerlockchange", onLockChange);
      doc.removeEventListener("pointerlockerror", onLockError);
      doc.removeEventListener("visibilitychange", onVisibilityChange);
      doc.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("blur", releaseLock);
      canvas.removeEventListener("contextmenu", onContextMenu);
      canvas.removeEventListener("click", onClick);
    };
  }, [status, canvas]);

  React.useEffect(() => {
    if (active && !presentation.hostPointer) return;
    releaseInputRef.current?.();
  }, [active, presentation.hostPointer, canvas]);

  // Drain the stats SAB at 4 Hz. The numbers are advisory; rAF would
  // re-render every blit, which is overkill for a status panel.
  React.useEffect(() => {
    if (!handle) return;
    const tick = () => {
      const s = handle.stats;
      setStats({
        ownerPid: s.length > 8 ? Atomics.load(s, 8) || null : null,
        width: Atomics.load(s, 2),
        height: Atomics.load(s, 3),
        modeWidth: s.length >= 16 ? Atomics.load(s, 10) : 0,
        modeHeight: s.length >= 16 ? Atomics.load(s, 11) : 0,
        commitCount: Atomics.load(s, 5),
        presentCount: Atomics.load(s, 0),
        lastFrameUs: Atomics.load(s, 6),
        renderer: s.length > 7 ? Atomics.load(s, 7) : 0,
      });
      // A pane with no shown-frame report publishes the stats' geometry,
      // which there is the frame's (no letterbox).
      if (!handle.onFrameShown) {
        surfaceRef.current?.setAttribute("data-kms-geometry", formatKmsGeometry(kmsPointerGeometry(s)));
      }
    };
    tick();
    const id = window.setInterval(tick, 250);
    return () => window.clearInterval(id);
  }, [handle]);

  // The pointer geometry Rust published (`formatKmsGeometry`), shown on
  // the surface as `data-kms-geometry` so specs can aim at mode pixels. On
  // a kgpu display it is the shown frame's own, written in the task that
  // shows the frame, so a page reading it with the canvas's pixels in one
  // task never pairs them with another frame's geometry. A geometry from
  // the stats slots on the 4 Hz timer above lagged the frame on screen by
  // up to 250 ms, and a spec sampled pixels through a stale one after a
  // resize. `data-kms-display-settled` says the frame shows the display
  // size the kernel answered for the pane's newest report.
  React.useEffect(() => {
    const surface = surfaceRef.current;
    if (!handle?.onFrameShown || !surface) return;
    const off = handle.onFrameShown(({ geometry, settled }) => {
      surface.setAttribute("data-kms-geometry", formatKmsGeometry(geometry));
      surface.setAttribute("data-kms-display-settled", settled ? "true" : "false");
    });
    return () => {
      off();
      surface.removeAttribute("data-kms-geometry");
      surface.removeAttribute("data-kms-display-settled");
    };
  }, [handle]);

  React.useEffect(() => {
    onOwnerChange?.(stats.ownerPid);
  }, [onOwnerChange, stats.ownerPid]);

  // Laid out whenever it is attached (booting too): its ResizeObserver is how
  // the display reports its size before the computer's command picks a video
  // mode. While booting the pane's slot is hidden, so nothing shows early.
  const showCanvas = (status === "booting" || status === "running") && !error;
  const hasFrame = stats.width > 0 && stats.height > 0;
  // Fit to the live scanout aspect, not the 16:9 constant: a program that
  // takes the connector's mode renders at the pane's aspect, and fitting
  // that into a fixed 16:9 box would letterbox and stretch it. The
  // constants remain the pre-first-frame fallback.
  const canvasStyle = useFittedCanvasStyle(
    stageRef,
    canvas,
    hasFrame ? stats.width / stats.height : MODESET_FB_W / MODESET_FB_H,
  );
  // React does not render the canvas, so it cannot style it either.
  React.useLayoutEffect(() => {
    if (!canvas) return;
    canvas.style.width = typeof canvasStyle.width === "string" ? canvasStyle.width : "";
    canvas.style.height = typeof canvasStyle.height === "string" ? canvasStyle.height : "";
    // The guest owns the pointer: motion is forwarded into the kernel's
    // pointer device, and a guest that draws its own cursor would stack a
    // second arrow under the browser's, the two drifting apart whenever
    // the guest's cursor and the OS pointer disagree. A guest that draws
    // no cursor declares `hostPointer` so the browser keeps drawing one.
    canvas.style.cursor = presentation.hostPointer ? "default" : "none";
  }, [canvas, canvasStyle, presentation.hostPointer]);
  const statusLabel = kmsStatusLabel(stats);


  const dockControls = React.useMemo(() => (
    <DemoSurfaceDockControls
      title={`MODESET · /DEV/DRI/CARD0 · CRTC ${crtcId}`}
      status={statusLabel}
      active={hasFrame}
    >
      {dockActions.controls}
      {exchangeHints?.label && status === "running" && (
        <ExchangePickControl label={exchangeHints.label} accept={exchangeHints.accept} testIdPrefix="kms" />
      )}
    </DemoSurfaceDockControls>
  ), [crtcId, dockActions.controls, exchangeHints, hasFrame, status, statusLabel]);

  React.useEffect(() => {
    if (!onDockControlsChange) return;
    onDockControlsChange(dockControls);
    return () => onDockControlsChange(null);
  }, [dockControls, onDockControlsChange]);

  return (
    <div className="kmodeset-surface" ref={surfaceRef} data-kms-owner-pid={stats.ownerPid ?? 0}
      data-kms-present-count={stats.presentCount}
      data-clipboard-agent={clipboard.agent ? "true" : "false"}
      data-drag-active={exchangeDrop.dragActive ? "true" : "false"}
      {...exchangeDrop.handlers}>
      <ExchangeDropOverlay active={exchangeDrop.dragActive} refused={exchangeDrop.refused} testId="kms-exchange-dropzone" />
      <div className="kmodeset-stage">
        {/* Always fit the selected guest mode, including cursor and input.
            Preferred render scale must never turn into clipped bitmap zoom. */}
        <div className="kmodeset-viewport" ref={stageRef}
          role="region" aria-label="Graphics viewport">
          <div ref={slotRef} className="kmodeset-canvas-slot"
            style={{ display: showCanvas ? "block" : "none", ...canvasStyle }} />
        </div>
        {showCanvas && !hasFrame && (
          <div className="kmodeset-waiting" role="status" aria-live="polite">
            <div className="kmodeset-waiting-line">Waiting for PAGE_FLIP on CRTC {crtcId}</div>
            <div className="kmodeset-waiting-line kmodeset-waiting-secondary">
              Run <code>modeset</code> from the shell.
            </div>
          </div>
        )}
        {(error || status !== "running") && (
          <div className="kmodeset-waiting" role="status" aria-live="polite">
            {error
              ? <>attachKmsDisplay failed: {error}</>
              : <>Waiting for the kernel to reach 'running'.</>}
          </div>
        )}
        <GpuDeviceToast state={gpuState} restart={restartGpu} />
        <DesktopCopyToast state={clipboard} pointerLocked={pointerLocked} copy={copyDesktopText} />
        {dockActions.toasts}
        {pointerLocked && (
          <div className="kdemo-toast kmodeset-pointer-hint" role="status" data-testid="kms-pointer-hint">
            Pointer captured · Press Esc to release
          </div>
        )}
        {pointerLockError && (
          <div className="kdemo-toast" data-error="true" role="alert">
            {pointerLockError}
            <button type="button" className="kdemo-toast-dismiss" aria-label="Dismiss pointer lock error"
              onClick={() => setPointerLockError(null)}>×</button>
          </div>
        )}
        {pasteError && (
          <div
            className="kdemo-toast"
            data-error="true"
            data-testid="kms-paste-error"
            role="alert"
          >
            {pasteError}
            <button
              type="button"
              className="kdemo-toast-dismiss"
              onClick={() => setPasteError(null)}
              aria-label="Dismiss error"
            >
              ×
            </button>
          </div>
        )}
      </div>
    </div>
  );
};
