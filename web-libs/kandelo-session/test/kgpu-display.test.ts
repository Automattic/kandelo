// kgpu display machines in the session (Rust GPU slice 6 Task 3, rulings
// H3-H6): the image's request and the embedder's grant, the display sink on
// the KMS pane's canvas, and launches and Activities by machine kind.
import { afterEach, describe, expect, it, vi } from "vitest";

const sink = vi.hoisted(() => ({
  attach: vi.fn(),
  detach: vi.fn(),
}));
vi.mock("../../../host/src/kgpu/display-sink", () => ({
  attachKgpuDisplaySink: (...args: unknown[]) => {
    sink.attach(...args);
    return sink.detach;
  },
}));

import { KMS_REPORT_HOLD_MAX_MS, LiveKernelHost, execShellCommand, type KernelHost, type TerminalSessionPolicy } from "../src/kernel-host";
import { GPU_DOWN_TEXT, gpuDeviceNotice } from "../src/gpu-device-state";
import { validateKandeloDemoConfig, type KandeloDemoConfig } from "../src/demo-config";
import { imageActivity } from "../src/image-activities";
import { runDemoDockAction } from "../src/demo-dock-action";
import { parseTerminalRequest } from "../src/terminal-request";
import {
  activityUnavailableOnMachine,
  applyMachineTerminalBackend,
  constructMachineKernel,
  KGPU_ACTIVITY_NEEDS_DISPLAY_MACHINE,
  KGPU_EXECUTOR_NOT_SERVED,
  KGPU_MEMORY_GROUP_NOT_ENABLED,
  launchBackendOnMachine,
  OLD_STACK_ACTIVITY_ON_DISPLAY_MACHINE,
} from "../src/kgpu-display";

afterEach(() => {
  sink.attach.mockReset();
  sink.detach.mockReset();
});

const withRuntime = (runtime: unknown): KandeloDemoConfig =>
  ({ version: 1, profiles: { m: { runtime } } }) as unknown as KandeloDemoConfig;

describe("machine_program_exec_command", () => {
  it("puts a command's leading assignments before exec", () => {
    expect(execShellCommand("/usr/bin/freeciv-play")).toBe("exec /usr/bin/freeciv-play || exit $?");
    expect(execShellCommand("A=1 B=/tmp/x /usr/bin/sway -c /etc/sway/config"))
      .toBe("A=1 B=/tmp/x exec /usr/bin/sway -c /etc/sway/config || exit $?");
    expect(() => execShellCommand("A='x y' /usr/bin/sway")).toThrow("plain NAME=value");
    expect(() => execShellCommand("A=1")).toThrow();
  });
});

describe("kgpu_display_feature_validation", () => {
  it("accepts kgpu-display with kms and the memory-group backend", () => {
    expect(() => validateKandeloDemoConfig(withRuntime({
      executionBackend: "memory-group", features: ["kms", "kgpu-display", "evdev-input"],
    }))).not.toThrow();
  });
  it("refuses it without kms", () => {
    expect(() => validateKandeloDemoConfig(withRuntime({
      executionBackend: "memory-group", features: ["kgpu-display"],
    }))).toThrow(/"kgpu-display" requires "kms"/);
  });
  it("refuses it without the memory-group backend", () => {
    for (const executionBackend of [undefined, "ordinary"]) {
      expect(() => validateKandeloDemoConfig(withRuntime({
        ...(executionBackend === undefined ? {} : { executionBackend }), features: ["kms", "kgpu-display"],
      }))).toThrow(/"kgpu-display" requires executionBackend "memory-group"/);
    }
  });
  it("refuses it with kms-gl-scanout, whose presenter a display machine does not have", () => {
    expect(() => validateKandeloDemoConfig(withRuntime({
      executionBackend: "memory-group", features: ["kms", "kms-gl-scanout", "kgpu-display"],
    }))).toThrow(/"kgpu-display" excludes "kms-gl-scanout"/);
  });
});

describe("display_request_without_executor_fails_boot", () => {
  const runtime = { features: ["kms", "kgpu-display"] as const } as unknown as { features: ["kms", "kgpu-display"] };

  it("fails with H3's message and constructs no kernel when the executor is not served", () => {
    const construct = vi.fn(() => ({}));
    expect(() => constructMachineKernel(runtime, { memoryGroup: true }, construct)).toThrow(KGPU_EXECUTOR_NOT_SERVED);
    expect(KGPU_EXECUTOR_NOT_SERVED).toBe("this computer needs the kgpu GPU executor, which this deployment does not serve");
    expect(construct).not.toHaveBeenCalled();
  });
  it("fails and constructs no kernel when no memory group is enabled", () => {
    const construct = vi.fn(() => ({}));
    expect(() => constructMachineKernel(runtime, { gpuExecutorUrl: "/executor.wasm", memoryGroup: false }, construct))
      .toThrow(KGPU_MEMORY_GROUP_NOT_ENABLED);
    expect(construct).not.toHaveBeenCalled();
  });
  it("grants a display machine with the deployment's executor and one end of a display channel", () => {
    const construct = vi.fn((_kgpu: unknown) => ({ kernel: true }));
    const machine = constructMachineKernel(runtime, { gpuExecutorUrl: "/executor.wasm", memoryGroup: true }, construct);
    const options = construct.mock.calls[0]![0] as { gpuExecutorUrl: string; gpuDisplay: { port: MessagePort } };
    expect(options.gpuExecutorUrl).toBe("/executor.wasm");
    expect(options.gpuDisplay.port).toBeInstanceOf(MessagePort);
    expect(machine.kgpuDisplay?.port).toBeInstanceOf(MessagePort);
    expect(machine.kgpuDisplay?.port).not.toBe(options.gpuDisplay.port);
    options.gpuDisplay.port.close();
    machine.kgpuDisplay!.port.close();
  });
  it("constructs an ordinary machine when the profile does not ask, executor or not", () => {
    const construct = vi.fn((_kgpu: unknown) => ({}));
    expect(constructMachineKernel({ features: ["kms"] }, { memoryGroup: false }, construct).kgpuDisplay).toBeNull();
    expect(construct).toHaveBeenCalledWith(null);
  });
  it("closes both ends when construction throws", () => {
    const close = vi.spyOn(MessagePort.prototype, "close");
    try {
      let port1: MessagePort | undefined;
      expect(() => constructMachineKernel(runtime, { gpuExecutorUrl: "/e.wasm", memoryGroup: true }, (kgpu) => {
        port1 = kgpu!.gpuDisplay.port;
        throw new Error("constructor refused");
      })).toThrow("constructor refused");
      // Two closes, on two distinct ports: the kernel's end and the session's.
      expect(close).toHaveBeenCalledTimes(2);
      // Identity checks only: Node's MessagePort is circular, so a deep
      // matcher's diff would recurse without end.
      const closed = close.mock.contexts as MessagePort[];
      expect(closed.every((port) => port instanceof MessagePort)).toBe(true);
      expect(closed[0] !== closed[1]).toBe(true);
      expect(closed.includes(port1!)).toBe(true);
    } finally {
      close.mockRestore();
    }
  });
});

describe("sink_attached_once_per_canvas", () => {
  class FakeResizeObserver {
    static instances: FakeResizeObserver[] = [];
    target: unknown;
    constructor(readonly cb: (entries: any[]) => void) { FakeResizeObserver.instances.push(this); }
    observe(target: unknown): void { this.target = target; }
    disconnect(): void {}
    fire(width: number, height: number): void {
      this.cb([{ target: this.target, devicePixelContentBoxSize: [{ inlineSize: width, blockSize: height }],
        contentRect: { width, height } }]);
    }
  }
  const withResizeObserver = (fn: () => void) => {
    const real = (globalThis as { ResizeObserver?: unknown }).ResizeObserver;
    (globalThis as { ResizeObserver?: unknown }).ResizeObserver = FakeResizeObserver;
    FakeResizeObserver.instances = [];
    try { fn(); } finally { (globalThis as { ResizeObserver?: unknown }).ResizeObserver = real; }
  };
  const kgpuKernel = () => ({
    kmsAttachCanvas: vi.fn(),
    kmsAttachStats: vi.fn(),
    kmsSetDisplaySize: vi.fn(),
  });

  it("shows the display with one sink across remounts, never transferring the canvas", () => {
    withResizeObserver(() => {
      const host = new LiveKernelHost();
      const kernel = kgpuKernel();
      const channel = new MessageChannel();
      const close = vi.spyOn(channel.port2, "close");
      host.attachKernel(kernel as any, { kgpuDisplay: { port: channel.port2 } });
      expect(host.kmsDisplayKind()).toBe("kgpu");
      expect(host.getSurfaceAvailability().kms).toBe(true);
      const transferControlToOffscreen = vi.fn();
      const canvas = { transferControlToOffscreen } as unknown as HTMLCanvasElement;
      const viewport = {} as HTMLElement;

      // StrictMode: mount, cleanup, mount.
      const first = host.attachKmsDisplay(canvas, 1, { displayViewport: viewport })!;
      first.close();
      const second = host.attachKmsDisplay(canvas, 1, { displayViewport: viewport })!;
      expect(second).toBe(first);
      expect(sink.attach).toHaveBeenCalledTimes(1);
      expect(sink.attach).toHaveBeenCalledWith(canvas, channel.port2, expect.any(Object));
      expect(kernel.kmsAttachCanvas).not.toHaveBeenCalled();
      expect(transferControlToOffscreen).not.toHaveBeenCalled();
      // The pane's stats SAB is registered for KgpuHost's and the kernel's slots.
      expect(kernel.kmsAttachStats).toHaveBeenCalledTimes(1);
      expect(kernel.kmsAttachStats.mock.calls[0]![0]).toBe(1);
      expect(kernel.kmsAttachStats.mock.calls[0]![1]).toBeInstanceOf(SharedArrayBuffer);

      // The ResizeObserver path forwards the size, so the GPU worker draws at it.
      FakeResizeObserver.instances.at(-1)!.fire(1280, 720);
      expect(kernel.kmsSetDisplaySize).toHaveBeenCalledWith(1, 1280, 720, expect.any(Object));

      // close() keeps the sink for a remount; a fresh kernel retires it.
      second.close();
      expect(sink.detach).not.toHaveBeenCalled();
      expect(close).not.toHaveBeenCalled();
      host.attachKernel({ kmsAttachCanvas: vi.fn() } as any);
      expect(sink.detach).toHaveBeenCalledTimes(1);
      expect(close).toHaveBeenCalledTimes(1);
      expect(host.kmsDisplayKind()).toBe("kms");
    });
  });

  // Slice 7 round 3: Chromium Freeciv alignment at 800x700 sampled pixels
  // through a geometry the pane had published up to 250 ms before the
  // frame on screen changed (a 4 Hz poll of the stats slots), after the
  // dock's width transition had sent six display reports in 170 ms. The
  // pane now publishes each shown frame's own geometry, and whether it is
  // the size the kernel answered for the newest report.
  it("reports each shown frame's own geometry and settles on the newest report's answer", async () => {
    const answers: Array<(result: unknown) => void> = [];
    const kernel = { ...kgpuKernel(), kmsSetDisplaySize: vi.fn(() => new Promise(resolve => answers.push(resolve))) };
    const channel = new MessageChannel();
    const host = new LiveKernelHost();
    host.setPresentation({ ...host.getPresentation(), displayScale: 1.5 });
    const seen: Array<{ frame: string; settled: boolean }> = [];
    let ro: FakeResizeObserver | undefined;
    let handle: ReturnType<LiveKernelHost["attachKmsDisplay"]>;
    withResizeObserver(() => {
      host.attachKernel(kernel as any, { kgpuDisplay: { port: channel.port2 } });
      handle = host.attachKmsDisplay({} as HTMLCanvasElement, 1, { displayViewport: {} as HTMLElement })!;
      ro = FakeResizeObserver.instances.at(-1)!;
    });
    const onFrame = (sink.attach.mock.calls[0]![2] as { onFrame: (frame: unknown) => void }).onFrame;
    const show = (width: number, height: number, shown = true) => onFrame({
      sequence: 0, width, height, mode: [960, 540], viewport: [0, 0, width, Math.round(width * 9 / 16)],
      shown, drawUs: 0, relayMs: 0,
    });
    const off = handle!.onFrameShown!(({ geometry, settled }) => {
      seen.push({ frame: `${geometry.frame.width}x${geometry.frame.height}`, settled });
    });
    show(960, 594);
    expect(seen.at(-1)).toEqual({ frame: "960x594", settled: true });
    // A frame without a bitmap shows nothing new.
    show(10, 10, false);
    expect(seen).toHaveLength(1);
    // Two reports in flight: neither the old frame nor the older answer settles.
    ro!.fire(1020, 720);
    ro!.fire(1014, 720);
    expect(seen.at(-1)).toEqual({ frame: "960x594", settled: false });
    answers[0]!({ mode: { width: 680, height: 480 }, display: { width: 680, height: 480 } });
    await Promise.resolve(); await Promise.resolve();
    show(680, 480);
    expect(seen.at(-1)).toEqual({ frame: "680x480", settled: false });
    answers[1]!({ mode: { width: 676, height: 480 }, display: { width: 676, height: 480 } });
    await Promise.resolve(); await Promise.resolve();
    expect(seen.at(-1)).toEqual({ frame: "680x480", settled: false });
    show(676, 480);
    expect(seen.at(-1)).toEqual({ frame: "676x480", settled: true });
    // A report whose answer is the shown size settles without a new frame.
    ro!.fire(1014.4, 720);
    expect(seen.at(-1)!.settled).toBe(false);
    answers[2]!({ mode: { width: 676, height: 480 }, display: { width: 676, height: 480 } });
    await Promise.resolve(); await Promise.resolve();
    expect(seen.at(-1)).toEqual({ frame: "676x480", settled: true });
    off();
    show(640, 480);
    expect(seen.at(-1)!.frame).toBe("676x480");
    host.detachKernel();
    channel.port1.close();
  });

  // Slice 7 round 4: the dock's width transition re-sized the pane in about
  // six steps per viewport change, and each step was a display report: a
  // compositor that follows the mode (Sway) would modeset at each. Reports
  // are held while a layout transition runs and the settled size is sent
  // once; with no transition a report is immediate.
  it("reports one display size per resize while the dock's layout transition runs", async () => {
    vi.useFakeTimers();
    try {
      let running = false;
      let started = 0;
      let property = "width";
      const listeners = new Map<string, Set<() => void>>();
      // The pane, the sidebar beside its column (whose width transition
      // re-sizes it), and a dock section elsewhere (9c review M5).
      const viewport: Record<string, unknown> = {};
      const column = { contains: (node: unknown) => node === viewport };
      const sidebar = { parentElement: column };
      const dockSection = { parentElement: { contains: () => false } };
      const unrelated = [{
        // A colour transition re-sizes nothing and holds nothing.
        transitionProperty: "background-color", playState: "running",
        currentTime: 0, effect: { target: sidebar, getComputedTiming: () => ({ endTime: 60_000 }) },
      }, {
        // A layout transition that cannot move the pane holds nothing.
        transitionProperty: "max-height", playState: "running",
        currentTime: 0, effect: { target: dockSection, getComputedTiming: () => ({ endTime: 60_000 }) },
      }, {
        transitionProperty: "gap", playState: "running",
        currentTime: 0, effect: { target: dockSection, getComputedTiming: () => ({ endTime: 60_000 }) },
      }];
      const doc = {
        getAnimations: () => running ? [{
          transitionProperty: property, playState: "running",
          currentTime: Date.now() - started, effect: { target: sidebar, getComputedTiming: () => ({ endTime: 180 }) },
        }, ...unrelated] : unrelated,
        addEventListener: (type: string, fn: () => void) => {
          if (!listeners.has(type)) listeners.set(type, new Set());
          listeners.get(type)!.add(fn);
        },
        removeEventListener: (type: string, fn: () => void) => { listeners.get(type)?.delete(fn); },
        defaultView: { requestAnimationFrame: (fn: () => void) => setTimeout(fn, 16) },
      };
      const startTransition = () => { running = true; started = Date.now(); };
      const endTransition = () => {
        running = false;
        for (const fn of [...(listeners.get("transitionend") ?? [])]) fn();
      };
      const kernel = { ...kgpuKernel(), kmsSetDisplaySize: vi.fn(() => Promise.resolve({ mode: { width: 640, height: 480 } })) };
      const channel = new MessageChannel();
      const host = new LiveKernelHost();
      host.setPresentation({ ...host.getPresentation(), displayScale: 1.5 });
      let ro: FakeResizeObserver | undefined;
      let handle: ReturnType<LiveKernelHost["attachKmsDisplay"]>;
      withResizeObserver(() => {
        host.attachKernel(kernel as any, { kgpuDisplay: { port: channel.port2 } });
        handle = host.attachKmsDisplay({} as HTMLCanvasElement, 1,
          { displayViewport: Object.assign(viewport, { ownerDocument: doc }) as unknown as HTMLElement })!;
        ro = FakeResizeObserver.instances.at(-1)!;
      });
      const reports = () => kernel.kmsSetDisplaySize.mock.calls.map(call => `${call[1]}x${call[2]}`);
      const onFrame = (sink.attach.mock.calls.at(-1)![2] as { onFrame: (frame: unknown) => void }).onFrame;
      onFrame({ sequence: 0, width: 640, height: 480, mode: [640, 480], viewport: [0, 0, 640, 480], shown: true, drawUs: 0, relayMs: 0 });
      const settled: boolean[] = [];
      handle!.onFrameShown!(({ settled: now }) => settled.push(now));

      // An ordinary resize with no layout transition: reported at once.
      ro!.fire(960, 720);
      expect(reports()).toEqual(["640x480"]);
      await vi.advanceTimersByTimeAsync(0);

      // A viewport change: six steps while the dock's width transitions,
      // and the final size delivered after the transition has ended.
      startTransition();
      for (const width of [972, 1023, 1020, 1020, 1017]) {
        ro!.fire(width, 720);
        await vi.advanceTimersByTimeAsync(30);
      }
      expect(reports()).toHaveLength(1);
      expect(settled.at(-1)).toBe(false);
      endTransition();
      ro!.fire(1014, 720);
      await vi.advanceTimersByTimeAsync(500);
      expect(reports()).toHaveLength(2);
      expect(kernel.kmsSetDisplaySize.mock.calls.at(-1)!.slice(1, 3)).toEqual([1014 / 1.5, 480]);

      // The last step delivered while the transition still ran: the held
      // size goes out one frame after it ends. A gap transition moves the
      // pane as a width one does.
      property = "column-gap";
      startTransition();
      for (const width of [1000, 990, 984]) {
        ro!.fire(width, 720);
        await vi.advanceTimersByTimeAsync(30);
      }
      endTransition();
      expect(reports()).toHaveLength(2);
      await vi.advanceTimersByTimeAsync(40);
      expect(reports()).toHaveLength(3);
      expect(kernel.kmsSetDisplaySize.mock.calls.at(-1)![1]).toBe(984 / 1.5);
      await vi.advanceTimersByTimeAsync(500);
      expect(reports()).toHaveLength(3);

      // No transitionend arrives: the computed end flushes it.
      startTransition();
      ro!.fire(900, 720);
      await vi.advanceTimersByTimeAsync(100);
      running = false;
      await vi.advanceTimersByTimeAsync(150);
      expect(reports()).toHaveLength(4);

      // Transitions that keep restarting (a window being dragged) hold a
      // report no longer than the bound.
      startTransition();
      for (let elapsed = 0; elapsed < KMS_REPORT_HOLD_MAX_MS - 100; elapsed += 100) {
        started = Date.now();
        ro!.fire(800 + elapsed / 100, 720);
        await vi.advanceTimersByTimeAsync(100);
      }
      expect(reports()).toHaveLength(4);
      started = Date.now();
      await vi.advanceTimersByTimeAsync(200);
      expect(reports()).toHaveLength(5);
      running = false;
      host.detachKernel();
      channel.port1.close();
    } finally {
      vi.useRealTimers();
    }
  });

  // Slice 7 round 4: a pointer is aimed at what the user sees, so it maps
  // through the shown frame's geometry, not the stats slots, which the GPU
  // worker writes for the next frame before the sink shows it.
  it("maps the pointer through the shown frame's mode, not the newer stats", () => {
    const batches: Array<Array<{ code: number; value: number; ev_type: number }>> = [];
    const kernel = { ...kgpuKernel(), injectInputEventBatch: vi.fn((records: any[]) => { batches.push(records); }) };
    const channel = new MessageChannel();
    const host = new LiveKernelHost();
    let handle: ReturnType<LiveKernelHost["attachKmsDisplay"]>;
    withResizeObserver(() => {
      host.attachKernel(kernel as any, { kgpuDisplay: { port: channel.port2 } });
      handle = host.attachKmsDisplay({} as HTMLCanvasElement, 1, { displayViewport: {} as HTMLElement })!;
    });
    // Before any frame is shown there is no coordinate space.
    expect(handle!.pointerGeometry()).toBeNull();
    handle!.sendPointerAbs(10, 10, 0);
    expect(batches).toHaveLength(0);
    const onFrame = (sink.attach.mock.calls.at(-1)![2] as { onFrame: (frame: unknown) => void }).onFrame;
    // Shown: a 960x540 mode letterboxed in a 960x600 frame.
    onFrame({ sequence: 0, width: 960, height: 600, mode: [960, 540], viewport: [0, 30, 960, 540],
      shown: true, drawUs: 0, relayMs: 0 });
    // The worker has already relayed the next frame: a 1280x720 mode.
    const stats = handle!.stats;
    for (const [slot, value] of [[2, 1280], [3, 800], [10, 1280], [11, 720], [12, 0], [13, 40], [14, 1280], [15, 720]]) {
      Atomics.store(stats, slot!, value!);
    }
    expect(handle!.pointerGeometry()).toEqual({
      frame: { width: 960, height: 600 }, mode: { width: 960, height: 540 }, viewport: { x: 0, y: 30, width: 960, height: 540 },
    });
    // The shown mode's last pixel is the device's maximum, not three quarters of it.
    handle!.sendPointerAbs(959, 539, 0);
    const abs = batches.at(-1)!.filter(record => record.ev_type === 0x03).map(record => record.value);
    expect(abs).toEqual([65535, 65535]);
    host.detachKernel();
    channel.port1.close();
  });

  // Review 9b M1: a scale change invalidates the pane's size, but an answer
  // still in flight from the previous scale carried the newest sequence
  // number, so it settled the waiter a launch registers right after, with
  // the old scale's mode.
  it("lets no answer for the previous scale settle a size after a scale change", async () => {
    const answers: Array<(result: unknown) => void> = [];
    const kernel = { ...kgpuKernel(), kmsSetDisplaySize: vi.fn(() => new Promise(resolve => answers.push(resolve))) };
    const channel = new MessageChannel();
    const host = new LiveKernelHost();
    host.setPresentation({ ...host.getPresentation(), displayScale: 1 });
    let ro: FakeResizeObserver | undefined;
    withResizeObserver(() => {
      host.attachKernel(kernel as any, { kgpuDisplay: { port: channel.port2 } });
      host.attachKmsDisplay({} as HTMLCanvasElement, 1, { displayViewport: {} as HTMLElement });
      ro = FakeResizeObserver.instances.at(-1)!;
    });
    ro!.fire(1280, 720);
    host.setKmsDisplayScale(2);
    const sized = host.whenKmsDisplaySized(1, 5_000);
    let landed: unknown = "pending";
    void sized.then(size => { landed = size; });
    // The previous scale's answer arrives after the scale change.
    answers[0]!({ mode: { width: 1280, height: 720 } });
    for (let i = 0; i < 4; i++) await Promise.resolve();
    expect(landed).toBe("pending");
    expect(host.getKmsDisplaySize(1)).toBeUndefined();
    // The new scale's measurement lands.
    ro!.fire(1280, 720);
    expect(kernel.kmsSetDisplaySize).toHaveBeenLastCalledWith(1, 640, 360, undefined, {});
    answers[1]!({ mode: { width: 640, height: 480 } });
    await expect(sized).resolves.toEqual({ width: 640, height: 480 });
    // A detach makes an answer in flight stale too.
    ro!.fire(1300, 720);
    host.detachKernel();
    answers[2]!({ mode: { width: 650, height: 480 } });
    for (let i = 0; i < 4; i++) await Promise.resolve();
    expect(host.getKmsDisplaySize(1)).toBeUndefined();
    channel.port1.close();
  });

  it("detaches the sink and closes the port when the kernel is detached or halted", async () => {
    for (const end of ["detach", "halt"] as const) {
      sink.detach.mockReset();
      const host = new LiveKernelHost();
      const channel = new MessageChannel();
      const close = vi.spyOn(channel.port2, "close");
      host.attachKernel(kgpuKernel() as any, { kgpuDisplay: { port: channel.port2 } });
      host.attachKmsDisplay({} as HTMLCanvasElement);
      if (end === "detach") host.detachKernel();
      else await host.halt();
      expect(sink.detach).toHaveBeenCalledTimes(1);
      expect(close).toHaveBeenCalledTimes(1);
      expect(host.kmsDisplayKind()).toBeNull();
    }
  });

  it("attaches a fresh sink on the new port when one kgpu kernel replaces another without a detach", () => {
    const host = new LiveKernelHost();
    const first = new MessageChannel();
    const second = new MessageChannel();
    host.attachKernel(kgpuKernel() as any, { kgpuDisplay: { port: first.port2 } });
    const canvas = {} as HTMLCanvasElement;
    const oldHandle = host.attachKmsDisplay(canvas)!;
    const nextKernel = kgpuKernel();
    host.attachKernel(nextKernel as any, { kgpuDisplay: { port: second.port2 } });
    expect(sink.detach).toHaveBeenCalledTimes(1);
    const newHandle = host.attachKmsDisplay(canvas)!;
    expect(newHandle).not.toBe(oldHandle);
    expect(sink.attach).toHaveBeenCalledTimes(2);
    expect(sink.attach.mock.calls[1]![1]).toBe(second.port2);
    expect(nextKernel.kmsAttachStats).toHaveBeenCalledTimes(1);
    host.detachKernel();
    first.port1.close();
    second.port1.close();
  });

  it("refuses a second CRTC, so the one display port never gets a second sink", () => {
    const host = new LiveKernelHost();
    const kernel = kgpuKernel();
    const channel = new MessageChannel();
    host.attachKernel(kernel as any, { kgpuDisplay: { port: channel.port2 } });
    host.attachKmsDisplay({} as HTMLCanvasElement, 1);
    expect(() => host.attachKmsDisplay({} as HTMLCanvasElement, 2)).toThrow(/one display, on CRTC 1; CRTC 2 has none/);
    expect(sink.attach).toHaveBeenCalledTimes(1);
    expect(kernel.kmsAttachStats).toHaveBeenCalledTimes(1);
    host.detachKernel();
    channel.port1.close();
  });

  // Review M6: without the stats, every pointer event would be dropped
  // and the pane would read as ownerless, silently.
  it("refuses a kgpu pane when the kernel cannot attach its stats", () => {
    const host = new LiveKernelHost();
    const { kmsAttachStats: _, ...kernel } = kgpuKernel();
    const channel = new MessageChannel();
    host.attachKernel(kernel as any, { kgpuDisplay: { port: channel.port2 } });
    expect(() => host.attachKmsDisplay({} as HTMLCanvasElement, 1)).toThrow(/cannot attach a kgpu display's stats \(kmsAttachStats\)/);
    expect(sink.attach).not.toHaveBeenCalled();
    host.detachKernel();
    channel.port1.close();
  });

  it("keeps the kernel-worker presenter on a machine that is not a display machine", () => {
    const host = new LiveKernelHost();
    const kernel = kgpuKernel();
    host.attachKernel(kernel as any);
    expect(host.kmsDisplayKind()).toBe("kms");
    host.attachKmsDisplay({ transferControlToOffscreen: () => ({}) } as unknown as HTMLCanvasElement);
    expect(kernel.kmsAttachCanvas).toHaveBeenCalledTimes(1);
    expect(sink.attach).not.toHaveBeenCalled();
  });
});

describe("activities_respect_machine_kind", () => {
  const config: KandeloDemoConfig = { version: 1, profiles: {
    shell: {},
    fluid: { init: { shellCommand: "modeset" }, runtime: { executionBackend: "memory-group", features: ["kms", "kgpu-display"] } },
    oldgl: { init: { shellCommand: "old-gl-demo" }, runtime: { features: ["kms", "kms-gl-scanout"] } },
    doom: { init: { shellCommand: "fbdoom" }, runtime: { features: ["framebuffer"] } },
  } };
  validateKandeloDemoConfig(config);

  it("refuses a kgpu-display Activity on a machine that is not a display machine", () => {
    const activity = imageActivity(config, "fluid", "shell", { kgpuDisplay: false });
    expect(activity.unavailable).toBe(KGPU_ACTIVITY_NEEDS_DISPLAY_MACHINE);
    expect(activity.unavailable).toMatch(/kgpu display computer.*slice 8/);
  });
  it("refuses an old-stack KMS Activity on a display machine", () => {
    const activity = imageActivity(config, "oldgl", "fluid", { kgpuDisplay: true });
    expect(activity.unavailable).toBe(OLD_STACK_ACTIVITY_ON_DISPLAY_MACHINE);
    expect(activity.unavailable).toMatch(/old GL stack.*refuses.*slice 8/);
  });
  it("offers each kind on its own machine, and framebuffer Activities on both", () => {
    expect(imageActivity(config, "fluid", "fluid", { kgpuDisplay: true }).unavailable).toBeUndefined();
    expect(imageActivity(config, "oldgl", "shell", { kgpuDisplay: false }).unavailable).toBeUndefined();
    expect(imageActivity(config, "oldgl", "shell").unavailable).toBeUndefined();
    for (const kgpuDisplay of [false, true]) {
      expect(imageActivity(config, "doom", "shell", { kgpuDisplay }).unavailable).toBeUndefined();
    }
    expect(activityUnavailableOnMachine({ features: [] }, true)).toBeUndefined();
  });
});

describe("display_launches_are_grouped", () => {
  const terminalPolicy = (): TerminalSessionPolicy => ({
    initial: { programPath: "/bin/sh", argv: ["sh", "-l"], env: [] },
    afterExit: { programPath: "/bin/sh", argv: ["sh", "-l"], env: [] },
    shortRunThresholdMs: 1000, initialRestartDelayMs: 0, maximumRestartDelayMs: 0,
  });

  // A fake kernel whose spawns record their options, for a LiveKernelHost
  // attached as a display machine.
  function displayMachineHost() {
    const host = new LiveKernelHost();
    const exits: Array<(code: number) => void> = [];
    const spawnFromVfs = vi.fn(async (..._args: unknown[]) => ({ pid: 40 + exits.length, exit: new Promise<number>((resolve) => { exits.push(resolve); }) }));
    const written: string[] = [];
    const decoder = new TextDecoder();
    const channel = new MessageChannel();
    host.attachKernel({
      spawnFromVfs, ptyResize: () => {},
      // Each terminal process prints a shell prompt once it starts.
      onPtyOutput: (_pid: number, emit: (data: Uint8Array) => void) => {
        setTimeout(() => emit(new TextEncoder().encode("maker@localhost:~$ ")), 0);
      },
      ptyWrite: (_pid: number, bytes: Uint8Array) => { written.push(decoder.decode(bytes)); },
      isAlive: async () => true,
      // A terminated terminal process exits, as the kernel's would.
      terminateProcess: async (pid: number) => { exits[pid - 40]?.(143); },
    } as any, { kgpuDisplay: { port: channel.port2 } });
    return { host, spawnFromVfs, exits, writes: () => written.join(""), close: () => { channel.port1.close(); host.detachKernel(); } };
  }

  // Maintainer ruling 2026-12-02 (revising H6): on a kgpu display machine
  // every terminal is ordinary, including the one a user lands in after the
  // machine's command exits, so packages with no grouped output (find, less,
  // tar, ...) run there. The command itself starts grouped in its own right.
  it("starts a desktop's command, which begins with its environment, grouped", async () => {
    // Slice 7 Task 3: Cage and Sway became display machines, whose command
    // the login shell execs; `exec A=1 prog` is "exec: A=1: not found".
    const policy = terminalPolicy();
    applyMachineTerminalBackend(policy, { executionBackend: "memory-group", features: ["kms", "kgpu-display"] }, true);
    const { host, writes, close } = displayMachineHost();
    host.setTerminalSessionPolicy(policy);
    await host.startMachineProgram("LIBSEAT_BACKEND=noop XDG_RUNTIME_DIR=/tmp /usr/bin/cage -- /usr/bin/foot",
      { executionBackend: "memory-group" });
    expect(writes()).toContain("LIBSEAT_BACKEND=noop XDG_RUNTIME_DIR=/tmp exec /usr/bin/cage -- /usr/bin/foot || exit $?\n");
    close();
  });

  it("starts the machine's command grouped and lands in an ordinary shell after it", async () => {
    const policy = terminalPolicy();
    applyMachineTerminalBackend(policy, { executionBackend: "memory-group", features: ["kms", "kgpu-display"] }, true);
    expect(policy.initial.executionBackend).toBeUndefined();
    expect(policy.afterExit).toEqual(policy.initial);
    expect(() => applyMachineTerminalBackend(terminalPolicy(), { executionBackend: "memory-group", features: ["kms", "kgpu-display"] }, false))
      .toThrow("does not allow the requested memory-group backend");

    const { host, spawnFromVfs, exits, writes, close } = displayMachineHost();
    host.setTerminalSessionPolicy(policy);
    await host.startMachineProgram("/usr/bin/freeciv-play", { executionBackend: "memory-group" });
    // The terminal's first process is the login shell, spawned grouped,
    // which execs the command: no shell stays behind the program.
    expect(spawnFromVfs).toHaveBeenCalledTimes(1);
    expect(spawnFromVfs.mock.calls[0]![2]).toMatchObject({ executionBackend: "memory-group" });
    expect(writes()).toContain("exec /usr/bin/freeciv-play || exit $?\n");
    expect(host.terminalExecutionBackend()).toBe("memory-group");
    // The program exits: the terminal's next process is an ordinary shell.
    exits[0]!(0);
    await vi.waitFor(() => expect(spawnFromVfs).toHaveBeenCalledTimes(2));
    expect(spawnFromVfs.mock.calls[1]![0]).toBe("/bin/sh");
    expect(spawnFromVfs.mock.calls[1]![2]).not.toMatchObject({ executionBackend: "memory-group" });
    await vi.waitFor(() => expect(host.terminalExecutionBackend()).toBe("ordinary"));
    // A terminal the user opens is ordinary.
    (await host.attachPty("/dev/pts/1")).close();
    expect(spawnFromVfs.mock.calls[2]![2]).not.toMatchObject({ executionBackend: "memory-group" });
    // A dock restart replaces that ordinary shell with a grouped program,
    // and the shell it replaced does not come back on its own.
    await host.startMachineProgram("/usr/bin/scummvm-play mystery-house", { executionBackend: "memory-group" });
    expect(spawnFromVfs).toHaveBeenCalledTimes(4);
    expect(spawnFromVfs.mock.calls[3]![2]).toMatchObject({ executionBackend: "memory-group" });
    expect(host.terminalExecutionBackend()).toBe("memory-group");
    expect(writes()).toContain("exec /usr/bin/scummvm-play mystery-house || exit $?\n");
    exits[1]!(143);
    await new Promise(resolve => setTimeout(resolve, 20));
    expect(spawnFromVfs).toHaveBeenCalledTimes(4);
    // With untilExit it resolves once the program has exited (the boot
    // log's "exited"), from the kernel's report alone (review I1).
    let exited = false;
    const boot = host.startMachineProgram("/usr/bin/sdl2", { executionBackend: "memory-group", untilExit: true })
      .then(() => { exited = true; });
    await vi.waitFor(() => expect(writes()).toContain("exec /usr/bin/sdl2 || exit $?\n"));
    await new Promise(resolve => setTimeout(resolve, 20));
    expect(exited).toBe(false);
    exits[4]!(0);
    await boot;
    await vi.waitFor(() => expect(spawnFromVfs).toHaveBeenCalledTimes(6));
    expect(spawnFromVfs.mock.calls[5]![2]).not.toMatchObject({ executionBackend: "memory-group" });
    // An Activity or a --display=kms request still asks for its own
    // grouped terminal.
    (await host.attachPty("/dev/pts/2", undefined, undefined, { executionBackend: "memory-group" })).close();
    expect(spawnFromVfs.mock.calls[6]![2]).toMatchObject({ executionBackend: "memory-group" });
    close();
  });

  // Ruling C1 (slice 7): the program replaced the shell that would have
  // waited for it, so `$?` in the after-exit shell is not its status. With
  // untilExit the start resolves with the kernel's exit status of the
  // terminal process that ran the command, zero or not.
  it("resolves untilExit with the machine program's own exit status", async () => {
    const policy = terminalPolicy();
    applyMachineTerminalBackend(policy, { executionBackend: "memory-group", features: ["kms", "kgpu-display"] }, true);
    const { host, spawnFromVfs, exits, writes, close } = displayMachineHost();
    host.setTerminalSessionPolicy(policy);
    for (const [index, status] of [[0, 0], [2, 3], [4, 128 + 9]] as const) {
      const start = host.startMachineProgram("/usr/bin/cage -- /usr/bin/foot",
        { executionBackend: "memory-group", untilExit: true });
      await vi.waitFor(() => expect(spawnFromVfs).toHaveBeenCalledTimes(index + 1));
      await vi.waitFor(() => expect(writes().split("exec /usr/bin/cage -- /usr/bin/foot || exit $?\n").length - 1).toBe(index / 2 + 1));
      // The next start ends the after-exit shell (143); that status belongs
      // to the shell and is never this start's.
      exits[index]!(status);
      await expect(start).resolves.toBe(status);
      // The after-exit shell follows the report; the next start ends it.
      await vi.waitFor(() => expect(spawnFromVfs).toHaveBeenCalledTimes(index + 2));
    }
    // Without untilExit nothing is waited for or reported.
    await expect(host.startMachineProgram("/usr/bin/cage", { executionBackend: "memory-group" })).resolves.toBeUndefined();
    close();
  });

  // Slice 7 Task 3 review I1: an interactive bash does not exit when exec
  // fails; it prints the error and a new prompt. The command ends the
  // shell with exec's status instead, and that status is the report.
  it("reports a failed exec's status, which ends the shell", async () => {
    const policy = terminalPolicy();
    applyMachineTerminalBackend(policy, { executionBackend: "memory-group", features: ["kms", "kgpu-display"] }, true);
    const { host, exits, writes, close } = displayMachineHost();
    host.setTerminalSessionPolicy(policy);
    const start = host.startMachineProgram("A=1 /usr/bin/missing", { executionBackend: "memory-group", untilExit: true });
    await vi.waitFor(() => expect(writes()).toContain("A=1 exec /usr/bin/missing || exit $?\n"));
    // bash: "exec: /usr/bin/missing: not found", then `exit 127`.
    exits[0]!(127);
    await expect(start).resolves.toBe(127);
    close();
  });

  // Review I1: the prompt wait times out after 300 s; a desktop session
  // lasts longer, and its exit status is still reported when it ends.
  it("reports the status of a program that runs past the prompt timeout", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      const policy = terminalPolicy();
      applyMachineTerminalBackend(policy, { executionBackend: "memory-group", features: ["kms", "kgpu-display"] }, true);
      const { host, exits, writes, close } = displayMachineHost();
      host.setTerminalSessionPolicy(policy);
      let settled: unknown = "pending";
      const start = host.startMachineProgram("/usr/bin/sway", { executionBackend: "memory-group", untilExit: true });
      void start.then(status => { settled = status; }, error => { settled = error; });
      await vi.waitFor(() => expect(writes()).toContain("exec /usr/bin/sway"));
      await vi.advanceTimersByTimeAsync(301_000);
      expect(settled).toBe("pending");
      exits[0]!(0);
      await expect(start).resolves.toBe(0);
      close();
    } finally { vi.useRealTimers(); }
  });

  it("starts every terminal grouped on a memory-group desktop", async () => {
    const policy = terminalPolicy();
    applyMachineTerminalBackend(policy, { executionBackend: "memory-group", features: ["kms", "kms-gl-scanout"] }, true);
    expect(policy.initial.executionBackend).toBe("memory-group");
    expect(policy.afterExit?.executionBackend).toBe("memory-group");
    // An ordinary machine changes nothing.
    const ordinary = terminalPolicy();
    applyMachineTerminalBackend(ordinary, { features: ["kms"] }, true);
    expect(ordinary).toEqual(terminalPolicy());

    const { host, spawnFromVfs, close } = displayMachineHost();
    host.setTerminalSessionPolicy(policy);
    (await host.attachPty()).close();
    (await host.attachPty("/dev/pts/1")).close();
    expect(spawnFromVfs.mock.calls[0]![2]).toMatchObject({ executionBackend: "memory-group" });
    expect(spawnFromVfs.mock.calls[1]![2]).toMatchObject({ executionBackend: "memory-group" });
    close();
  });

  it("starts a dock restart grouped on the machine's terminal, and refuses an ungrouped Activity terminal", async () => {
    const action = { id: "play", label: "Play", restart: "/usr/bin/play" };
    const dispatchShellCommand = vi.fn(async () => {});
    const interruptShellForeground = vi.fn(async () => {});
    const startMachineProgram = vi.fn(async (_command: string, opts: { beforeWrite?: () => void | Promise<void> }) => { await opts.beforeWrite?.(); });
    const machine = (backend: "ordinary" | "memory-group" | null) => ({
      kmsDisplayKind: () => "kgpu",
      terminalExecutionBackend: vi.fn(() => backend),
      dispatchShellCommand, interruptShellForeground, startMachineProgram,
    }) as unknown as KernelHost;

    // The machine's own terminal: whatever its shell is, the restart starts
    // grouped in its own right after the stop.
    const phases: string[] = [];
    const stop = vi.fn(async () => {});
    await runDemoDockAction(machine("ordinary"), action, { stop, onPhase: phase => { phases.push(phase); } });
    expect(stop).toHaveBeenCalledTimes(1);
    expect(startMachineProgram).toHaveBeenCalledWith("/usr/bin/play", expect.objectContaining({ executionBackend: "memory-group" }));
    expect(phases).toEqual(["stopping", "starting", "done"]);
    expect(dispatchShellCommand).not.toHaveBeenCalled();
    expect(interruptShellForeground).not.toHaveBeenCalled();

    // An Activity's terminal was started grouped as a whole; one that is
    // not is refused before anything stops.
    await expect(runDemoDockAction(machine("ordinary"), action, { terminalPath: "/dev/pts/3", stop })).rejects.toThrow(/kgpu display machine.*memory group/);
    await expect(runDemoDockAction(machine(null), action, { terminalPath: "/dev/pts/3", stop })).rejects.toThrow(/not running/);
    expect(stop).toHaveBeenCalledTimes(1);
    const grouped = machine("memory-group");
    await runDemoDockAction(grouped, action, { terminalPath: "/dev/pts/3", stop });
    expect(grouped.terminalExecutionBackend).toHaveBeenCalledWith("/dev/pts/3");
    expect(dispatchShellCommand).toHaveBeenCalledWith("/usr/bin/play", expect.objectContaining({ path: "/dev/pts/3" }));
    expect(startMachineProgram).toHaveBeenCalledTimes(1);
  });

  it("groups a KMS launch on a display machine, and only there", () => {
    const procedure = { surface: "display" as const, display: "kms" as const };
    expect(launchBackendOnMachine("kgpu", procedure)).toBe("memory-group");
    expect(launchBackendOnMachine("kms", procedure)).toBe("ordinary");
    expect(launchBackendOnMachine(null, procedure)).toBe("ordinary");
    // A terminal launch keeps what it asked for, on any machine.
    expect(launchBackendOnMachine("kgpu", { surface: "terminal" })).toBe("ordinary");
    expect(launchBackendOnMachine("kms", { surface: "display", executionBackend: "memory-group" })).toBe("memory-group");

    const config: KandeloDemoConfig = { version: 1, profiles: {
      fluid: { init: { shellCommand: "modeset" }, runtime: { features: ["kms", "kgpu-display"], executionBackend: "memory-group" } },
    } };
    expect(imageActivity(config, "fluid", "fluid", { kgpuDisplay: true }).launch).toMatchObject({ executionBackend: "memory-group", display: "kms" });
  });

  // Review I2: fbdoom, DOSBox, the retro emulators and FFmpeg's fbdev
  // output have no grouped output, so a grouped launch of them fails with
  // ENOEXEC. They use no GL, so on a display machine they run ordinary.
  it("keeps a framebuffer launch ordinary on a display machine", () => {
    const request = parseTerminalRequest(new TextEncoder().encode(JSON.stringify({
      version: 1, command: "retro-play game.nes", title: "game.nes", display: "framebuffer",
    })));
    const procedure = { surface: "display" as const, display: request.display };
    for (const kind of ["kgpu", "kms", null] as const) expect(launchBackendOnMachine(kind, procedure)).toBe("ordinary");
    // A framebuffer launch that asks for a group keeps that.
    expect(launchBackendOnMachine("kgpu", { ...procedure, executionBackend: "memory-group" })).toBe("memory-group");

    const config: KandeloDemoConfig = { version: 1, profiles: {
      doom: { init: { shellCommand: "fbdoom" }, runtime: { features: ["framebuffer"] } },
    } };
    const onDisplayMachine = imageActivity(config, "doom", "shell", { kgpuDisplay: true });
    expect(onDisplayMachine.launch).toMatchObject({ surface: "display", display: "framebuffer", executionBackend: "ordinary" });
    expect(onDisplayMachine.unavailable).toBeUndefined();
    expect(imageActivity(config, "doom", "doom", { kgpuDisplay: false }).launch).not.toHaveProperty("executionBackend");
  });
});

describe("pane_shows_down_and_restarts (slice 6 Task 5, H9)", () => {
  it("shows the down text with a Restart control that calls restartGpu()", async () => {
    const restartGpu = vi.fn(async () => {});
    // A mocked KernelHost: the pane reads only these two members.
    const host = { getGpuDeviceState: () => ({ state: "down", resets: 4 }), restartGpu } as unknown as KernelHost;
    const notice = gpuDeviceNotice(host.getGpuDeviceState(), () => host.restartGpu());
    expect(notice?.text).toBe("GPU stopped after repeated resets");
    expect(notice?.text).toBe(GPU_DOWN_TEXT);
    expect(notice?.action?.label).toBe("Restart");
    await notice!.action!.run();
    expect(restartGpu).toHaveBeenCalledTimes(1);
  });

  it("names a failed reset entry, not the restart limit (Task 5 review m3)", () => {
    const notice = gpuDeviceNotice({ state: "down", resets: 0, resetFailed: "Error: kernel trapped" }, async () => {});
    expect(notice?.text).toBe("GPU stopped: its reset failed (Error: kernel trapped)");
    expect(notice?.action?.label).toBe("Restart");
  });

  it("shows no control while restarting, and nothing while up", () => {
    const restart = vi.fn(async () => {});
    expect(gpuDeviceNotice({ state: "restarting", resets: 2, delayMs: 100 }, restart))
      .toEqual({ text: "GPU reset 2; restarting", action: null });
    expect(gpuDeviceNotice({ state: "up", resets: 2 }, restart)).toBeNull();
    // A restart that did not serve within the kernel's bound (ruling T1).
    expect(gpuDeviceNotice({ state: "down", resets: 1, restartTimedOut: true }, restart))
      .toEqual({ text: "GPU stopped: its restart did not finish", action: { label: "Restart", run: restart } });
    expect(gpuDeviceNotice(null, restart)).toBeNull();
    expect(restart).not.toHaveBeenCalled();
  });

  it("relays the embedder's state, restarts through the attached kernel, and forgets the state with it", async () => {
    const host = new LiveKernelHost();
    const seen: unknown[] = [];
    host.subscribeGpuDeviceState(state => seen.push(state));
    await expect(host.restartGpu()).rejects.toThrow("no attached kernel can restart its GPU");
    const restartGpu = vi.fn(async () => {});
    host.attachKernel({ restartGpu });
    host.setGpuDeviceState({ state: "down", resets: 4 });
    expect(host.getGpuDeviceState()).toEqual({ state: "down", resets: 4 });
    await host.restartGpu();
    expect(restartGpu).toHaveBeenCalledTimes(1);
    host.detachKernel();
    expect(host.getGpuDeviceState()).toBeNull();
    expect(seen).toEqual([null, { state: "down", resets: 4 }, null]);
  });
});
