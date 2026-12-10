// Every machine is a kgpu display machine (the Rust GPU switch; slice 6
// rulings H3-H6): what a `kms` profile needs of the deployment, the display
// sink on the KMS pane's canvas, which launches start in the machine's
// memory group, and the command that starts one there.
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
  applyMachineTerminalMemoryGroup,
  constructMachineKernel,
  KGPU_EXECUTOR_NOT_SERVED,
  launchesInMemoryGroup,
  machineMemoryGroup,
  MEMORY_GROUP_UTILITY,
  memoryGroupCommand,
} from "../src/machine-display";

/** The memory group a display machine's profile declares. */
const DISPLAY_GROUP = { name: "display", memory: "512M", gpu: true } as const;
/** How a program starts in it: the utility's arguments before the program. */
const IN_DISPLAY_GROUP = ["kandelo-memgroup", "--name", "display", "--create", "--memory", "512M", "--gpu", "--"];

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

describe("machine_kernel_construction", () => {
  const kms = { features: ["kms"] as const } as unknown as { features: ["kms"] };

  it("kms_profile_without_executor_is_refused", () => {
    const construct = vi.fn(() => ({}));
    expect(() => constructMachineKernel(kms, {}, construct)).toThrow(KGPU_EXECUTOR_NOT_SERVED);
    expect(KGPU_EXECUTOR_NOT_SERVED).toBe("this computer needs the kgpu GPU executor, which this deployment does not serve");
    expect(construct).not.toHaveBeenCalled();
  });
  // The kernel owns memory groups within the machine's budget, so a kms
  // profile asks the deployment for the executor alone. The group it needs
  // is its own declaration (demo-config), and a launch into a group the
  // machine does not have is refused when it starts (below).
  it("constructs a kms profile's kernel on a deployment that serves the executor", () => {
    const construct = vi.fn((_options: unknown) => ({}));
    const machine = constructMachineKernel(kms, { gpuExecutorUrl: "/executor.wasm" }, construct);
    expect(construct).toHaveBeenCalledTimes(1);
    (construct.mock.calls[0]![0] as { displayPort: MessagePort }).displayPort.close();
    machine.displayPort.close();
  });
  it("grants the deployment's executor and one end of a display channel", () => {
    const construct = vi.fn((_options: unknown) => ({ kernel: true }));
    const machine = constructMachineKernel(kms, { gpuExecutorUrl: "/executor.wasm" }, construct);
    const options = construct.mock.calls[0]![0] as { gpuExecutorUrl: string; displayPort: MessagePort };
    expect(options.gpuExecutorUrl).toBe("/executor.wasm");
    expect(options.displayPort).toBeInstanceOf(MessagePort);
    expect(machine.displayPort).toBeInstanceOf(MessagePort);
    expect(machine.displayPort).not.toBe(options.displayPort);
    options.displayPort.close();
    machine.displayPort.close();
  });
  // A deployment without the executor still boots a shell computer: a
  // display machine with no GPU worker, whose GL answers ENODEV.
  it("machine_without_executor_boots_without_gpu", () => {
    const construct = vi.fn((_options: unknown) => ({}));
    const machine = constructMachineKernel({ features: [] }, {}, construct);
    const options = construct.mock.calls[0]![0] as { gpuExecutorUrl?: string; displayPort: MessagePort };
    expect(options).not.toHaveProperty("gpuExecutorUrl");
    expect(options.displayPort).toBeInstanceOf(MessagePort);
    expect(machine.displayPort).toBeInstanceOf(MessagePort);
    options.displayPort.close();
    machine.displayPort.close();
  });
  it("closes both ends when construction throws", () => {
    const close = vi.spyOn(MessagePort.prototype, "close");
    try {
      let port1: MessagePort | undefined;
      expect(() => constructMachineKernel(kms, { gpuExecutorUrl: "/e.wasm" }, (options) => {
        port1 = options.displayPort;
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
    kmsAttachStats: vi.fn(),
    kmsSetDisplaySize: vi.fn(),
  });

  it("shows the display with one sink across remounts, never transferring the canvas", () => {
    withResizeObserver(() => {
      const host = new LiveKernelHost();
      const kernel = kgpuKernel();
      const channel = new MessageChannel();
      const close = vi.spyOn(channel.port2, "close");
      host.attachKernel(kernel as any, { displayPort: channel.port2 });
      expect(host.hasKmsDisplay()).toBe(true);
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
      host.attachKernel({} as any);
      expect(sink.detach).toHaveBeenCalledTimes(1);
      expect(close).toHaveBeenCalledTimes(1);
      expect(host.hasKmsDisplay()).toBe(false);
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
      host.attachKernel(kernel as any, { displayPort: channel.port2 });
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
        host.attachKernel(kernel as any, { displayPort: channel.port2 });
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
      host.attachKernel(kernel as any, { displayPort: channel.port2 });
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
      host.attachKernel(kernel as any, { displayPort: channel.port2 });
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
      host.attachKernel(kgpuKernel() as any, { displayPort: channel.port2 });
      host.attachKmsDisplay({} as HTMLCanvasElement);
      if (end === "detach") host.detachKernel();
      else await host.halt();
      expect(sink.detach).toHaveBeenCalledTimes(1);
      expect(close).toHaveBeenCalledTimes(1);
      expect(host.hasKmsDisplay()).toBe(false);
    }
  });

  it("attaches a fresh sink on the new port when one kgpu kernel replaces another without a detach", () => {
    const host = new LiveKernelHost();
    const first = new MessageChannel();
    const second = new MessageChannel();
    host.attachKernel(kgpuKernel() as any, { displayPort: first.port2 });
    const canvas = {} as HTMLCanvasElement;
    const oldHandle = host.attachKmsDisplay(canvas)!;
    const nextKernel = kgpuKernel();
    host.attachKernel(nextKernel as any, { displayPort: second.port2 });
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
    host.attachKernel(kernel as any, { displayPort: channel.port2 });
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
    host.attachKernel(kernel as any, { displayPort: channel.port2 });
    expect(() => host.attachKmsDisplay({} as HTMLCanvasElement, 1)).toThrow(/cannot attach a kgpu display's stats \(kmsAttachStats\)/);
    expect(sink.attach).not.toHaveBeenCalled();
    host.detachKernel();
    channel.port1.close();
  });

});

describe("activities_have_no_machine_kind_refusal", () => {
  const config: KandeloDemoConfig = { version: 1, profiles: {
    shell: {},
    fluid: { init: { shellCommand: "modeset" }, runtime: { memoryGroup: { ...DISPLAY_GROUP }, features: ["kms"] } },
    doom: { init: { shellCommand: "fbdoom" }, runtime: { features: ["framebuffer"] } },
  } };
  validateKandeloDemoConfig(config);

  // Every computer is a kgpu display machine, so an Activity runs on any
  // of them: its KMS launch in the memory group, its framebuffer launch
  // ordinary.
  it("offers every Activity on every computer", () => {
    for (const boot of ["shell", "fluid", "doom"]) {
      const fluid = imageActivity(config, "fluid", boot);
      expect(fluid.unavailable).toBeUndefined();
      expect(fluid.launch).toMatchObject({ surface: "display", display: "kms", memoryGroup: true });
      const doom = imageActivity(config, "doom", boot);
      expect(doom.unavailable).toBeUndefined();
      expect(doom.launch).toMatchObject({ surface: "display", display: "framebuffer", memoryGroup: false });
    }
  });

  // The group those launches ask the kernel for: the machine's own
  // declaration, or, on a machine that declares none, the one group the
  // image's profiles agree on.
  it("gives every computer of the image the group its profiles declare", () => {
    for (const boot of ["shell", "fluid", "doom"]) expect(machineMemoryGroup(config, boot)).toEqual(DISPLAY_GROUP);
    const own = { name: "build", memory: "64M" };
    const two: KandeloDemoConfig = { version: 1, profiles: {
      ...config.profiles, build: { runtime: { memoryGroup: own } },
    } };
    validateKandeloDemoConfig(two);
    expect(machineMemoryGroup(two, "build")).toEqual(own);
    expect(machineMemoryGroup(two, "fluid")).toEqual(DISPLAY_GROUP);
    // Two different groups: a machine that declares neither has none.
    expect(machineMemoryGroup(two, "shell")).toBeUndefined();
    expect(machineMemoryGroup({ version: 1, profiles: { shell: {} } }, "shell")).toBeUndefined();
  });
});

describe("display_launches_are_grouped", () => {
  const terminalPolicy = (): TerminalSessionPolicy => ({
    initial: { programPath: "/bin/sh", argv: ["sh", "-l"], env: [] },
    afterExit: { programPath: "/bin/sh", argv: ["sh", "-l"], env: [] },
    shortRunThresholdMs: 1000, initialRestartDelayMs: 0, maximumRestartDelayMs: 0,
  });

  // A fake kernel whose spawns record their arguments, for a LiveKernelHost
  // attached as a display machine that declares `memoryGroup` (null: none).
  function displayMachineHost(memoryGroup: typeof DISPLAY_GROUP | null = DISPLAY_GROUP) {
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
    } as any, { displayPort: channel.port2, ...(memoryGroup === null ? {} : { memoryGroup }) });
    /** The program and arguments of the `index`th spawn. */
    const started = (index: number) => spawnFromVfs.mock.calls[index]!.slice(0, 2);
    return { host, spawnFromVfs, started, exits, writes: () => written.join(""), close: () => { channel.port1.close(); host.detachKernel(); } };
  }
  // How the policy's shell starts: in the machine's memory group, through
  // the utility that asks the kernel for it, or as itself.
  const GROUPED_SHELL = [MEMORY_GROUP_UTILITY, [...IN_DISPLAY_GROUP, "/bin/sh", "-l"]];
  const ORDINARY_SHELL = ["/bin/sh", ["sh", "-l"]];

  // Maintainer ruling 2026-12-02 (revising H6): on a kgpu display machine
  // every terminal is ordinary, including the one a user lands in after the
  // machine's command exits, so packages with no grouped output (find, less,
  // tar, ...) run there. The command itself starts grouped in its own right.
  it("starts a desktop's command, which begins with its environment, grouped", async () => {
    // Slice 7 Task 3: Cage and Sway became display machines, whose command
    // the login shell execs; `exec A=1 prog` is "exec: A=1: not found".
    const policy = terminalPolicy();
    applyMachineTerminalMemoryGroup(policy, { memoryGroup: DISPLAY_GROUP, features: ["kms"] });
    const { host, writes, close } = displayMachineHost();
    host.setTerminalSessionPolicy(policy);
    await host.startMachineProgram("LIBSEAT_BACKEND=noop XDG_RUNTIME_DIR=/tmp /usr/bin/cage -- /usr/bin/foot",
      { memoryGroup: true });
    expect(writes()).toContain("LIBSEAT_BACKEND=noop XDG_RUNTIME_DIR=/tmp exec /usr/bin/cage -- /usr/bin/foot || exit $?\n");
    close();
  });

  it("starts the machine's command grouped and lands in an ordinary shell after it", async () => {
    const policy = terminalPolicy();
    applyMachineTerminalMemoryGroup(policy, { memoryGroup: DISPLAY_GROUP, features: ["kms"] });
    expect(policy.initial.memoryGroup).toBeUndefined();
    expect(policy.afterExit).toEqual(policy.initial);

    const { host, spawnFromVfs, started, exits, writes, close } = displayMachineHost();
    host.setTerminalSessionPolicy(policy);
    await host.startMachineProgram("/usr/bin/freeciv-play", { memoryGroup: true });
    // The terminal's first process is the login shell, started in the
    // memory group, which execs the command: no shell stays behind the
    // program. Nothing about the group is passed to the kernel's spawn.
    expect(spawnFromVfs).toHaveBeenCalledTimes(1);
    expect(started(0)).toEqual(GROUPED_SHELL);
    expect(spawnFromVfs.mock.calls[0]![2]).not.toHaveProperty("memoryGroup");
    expect(writes()).toContain("exec /usr/bin/freeciv-play || exit $?\n");
    expect(host.terminalMemoryGroup()).toBe(true);
    // The program exits: the terminal's next process is an ordinary shell.
    exits[0]!(0);
    await vi.waitFor(() => expect(spawnFromVfs).toHaveBeenCalledTimes(2));
    expect(started(1)).toEqual(ORDINARY_SHELL);
    await vi.waitFor(() => expect(host.terminalMemoryGroup()).toBe(false));
    // A terminal the user opens is ordinary.
    (await host.attachPty("/dev/pts/1")).close();
    expect(started(2)).toEqual(ORDINARY_SHELL);
    // A dock restart replaces that ordinary shell with a program started in
    // the memory group, and the shell it replaced does not come back on its
    // own.
    await host.startMachineProgram("/usr/bin/scummvm-play mystery-house", { memoryGroup: true });
    expect(spawnFromVfs).toHaveBeenCalledTimes(4);
    expect(started(3)).toEqual(GROUPED_SHELL);
    expect(host.terminalMemoryGroup()).toBe(true);
    expect(writes()).toContain("exec /usr/bin/scummvm-play mystery-house || exit $?\n");
    exits[1]!(143);
    await new Promise(resolve => setTimeout(resolve, 20));
    expect(spawnFromVfs).toHaveBeenCalledTimes(4);
    // With untilExit it resolves once the program has exited (the boot
    // log's "exited"), from the kernel's report alone (review I1).
    let exited = false;
    const boot = host.startMachineProgram("/usr/bin/sdl2", { memoryGroup: true, untilExit: true })
      .then(() => { exited = true; });
    await vi.waitFor(() => expect(writes()).toContain("exec /usr/bin/sdl2 || exit $?\n"));
    await new Promise(resolve => setTimeout(resolve, 20));
    expect(exited).toBe(false);
    exits[4]!(0);
    await boot;
    await vi.waitFor(() => expect(spawnFromVfs).toHaveBeenCalledTimes(6));
    expect(started(5)).toEqual(ORDINARY_SHELL);
    // An Activity or a --display=kms request still asks for its own
    // terminal in the memory group.
    (await host.attachPty("/dev/pts/2", undefined, undefined, { memoryGroup: true })).close();
    expect(started(6)).toEqual(GROUPED_SHELL);
    close();
  });

  // The kernel creates a group only for a machine that declares one, and
  // the utility that asks for it is a guest program: a launch that cannot
  // have either is refused before anything is spawned.
  it("refuses a launch into a memory group the machine does not declare", async () => {
    const { host, spawnFromVfs, close } = displayMachineHost(null);
    host.setTerminalSessionPolicy(terminalPolicy());
    await expect(host.attachPty("/dev/pts/1", undefined, undefined, { memoryGroup: true }))
      .rejects.toThrow("This computer declares no memory group, so /bin/sh cannot start in one");
    await expect(host.startMachineProgram("/usr/bin/modeset", { memoryGroup: true }))
      .rejects.toThrow("declares no memory group");
    expect(spawnFromVfs).not.toHaveBeenCalled();
    // Ordinary launches are unaffected, and a refused start ends nothing
    // that runs on the machine's terminal.
    (await host.attachPty()).close();
    expect(spawnFromVfs).toHaveBeenCalledTimes(1);
    await expect(host.startMachineProgram("/usr/bin/modeset", { memoryGroup: true }))
      .rejects.toThrow("declares no memory group");
    expect(host.terminalMemoryGroup()).toBe(false);
    expect(spawnFromVfs).toHaveBeenCalledTimes(1);
    close();
  });

  it("refuses a launch into the memory group on a kernel that cannot start programs from the VFS", async () => {
    const host = new LiveKernelHost();
    const spawn = vi.fn();
    host.attachKernel({ spawn } as any, { memoryGroup: DISPLAY_GROUP });
    host.setDefaultShell({ programPath: "/bin/sh", programBytes: new ArrayBuffer(8), argv: ["sh"], memoryGroup: true });
    await expect(host.attachPty()).rejects.toThrow("Owned or grouped terminals require VFS process-family support");
    expect(spawn).not.toHaveBeenCalled();
    host.detachKernel();
  });

  // Ruling C1 (slice 7): the program replaced the shell that would have
  // waited for it, so `$?` in the after-exit shell is not its status. With
  // untilExit the start resolves with the kernel's exit status of the
  // terminal process that ran the command, zero or not.
  it("resolves untilExit with the machine program's own exit status", async () => {
    const policy = terminalPolicy();
    applyMachineTerminalMemoryGroup(policy, { memoryGroup: DISPLAY_GROUP, features: ["kms"] });
    const { host, spawnFromVfs, exits, writes, close } = displayMachineHost();
    host.setTerminalSessionPolicy(policy);
    for (const [index, status] of [[0, 0], [2, 3], [4, 128 + 9]] as const) {
      const start = host.startMachineProgram("/usr/bin/cage -- /usr/bin/foot",
        { memoryGroup: true, untilExit: true });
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
    await expect(host.startMachineProgram("/usr/bin/cage", { memoryGroup: true })).resolves.toBeUndefined();
    close();
  });

  // Slice 7 Task 3 review I1: an interactive bash does not exit when exec
  // fails; it prints the error and a new prompt. The command ends the
  // shell with exec's status instead, and that status is the report.
  it("reports a failed exec's status, which ends the shell", async () => {
    const policy = terminalPolicy();
    applyMachineTerminalMemoryGroup(policy, { memoryGroup: DISPLAY_GROUP, features: ["kms"] });
    const { host, exits, writes, close } = displayMachineHost();
    host.setTerminalSessionPolicy(policy);
    const start = host.startMachineProgram("A=1 /usr/bin/missing", { memoryGroup: true, untilExit: true });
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
      applyMachineTerminalMemoryGroup(policy, { memoryGroup: DISPLAY_GROUP, features: ["kms"] });
      const { host, exits, writes, close } = displayMachineHost();
      host.setTerminalSessionPolicy(policy);
      let settled: unknown = "pending";
      const start = host.startMachineProgram("/usr/bin/sway", { memoryGroup: true, untilExit: true });
      void start.then(status => { settled = status; }, error => { settled = error; });
      await vi.waitFor(() => expect(writes()).toContain("exec /usr/bin/sway"));
      await vi.advanceTimersByTimeAsync(301_000);
      expect(settled).toBe("pending");
      exits[0]!(0);
      await expect(start).resolves.toBe(0);
      close();
    } finally { vi.useRealTimers(); }
  });

  it("starts every terminal in the memory group of a machine that declares one without kms", async () => {
    const policy = terminalPolicy();
    applyMachineTerminalMemoryGroup(policy, { memoryGroup: DISPLAY_GROUP, features: [] });
    expect(policy.initial.memoryGroup).toBe(true);
    expect(policy.afterExit?.memoryGroup).toBe(true);
    // A machine that declares no group changes nothing.
    const ordinary = terminalPolicy();
    applyMachineTerminalMemoryGroup(ordinary, { features: ["kms"] });
    expect(ordinary).toEqual(terminalPolicy());

    const { host, started, close } = displayMachineHost();
    host.setTerminalSessionPolicy(policy);
    (await host.attachPty()).close();
    (await host.attachPty("/dev/pts/1")).close();
    expect(started(0)).toEqual(GROUPED_SHELL);
    expect(started(1)).toEqual(GROUPED_SHELL);
    close();
  });

  it("starts a dock restart in the memory group on the machine's terminal, and refuses an Activity terminal outside it", async () => {
    const action = { id: "play", label: "Play", restart: "/usr/bin/play" };
    const dispatchShellCommand = vi.fn(async () => {});
    const interruptShellForeground = vi.fn(async () => {});
    const startMachineProgram = vi.fn(async (_command: string, opts: { beforeWrite?: () => void | Promise<void> }) => { await opts.beforeWrite?.(); });
    const machine = (grouped: boolean | null) => ({
      terminalMemoryGroup: vi.fn(() => grouped),
      dispatchShellCommand, interruptShellForeground, startMachineProgram,
    }) as unknown as KernelHost;

    // The machine's own terminal: whatever its shell is, the restart starts
    // in the memory group in its own right after the stop.
    const phases: string[] = [];
    const stop = vi.fn(async () => {});
    await runDemoDockAction(machine(false), action, { display: "kms", stop, onPhase: phase => { phases.push(phase); } });
    expect(stop).toHaveBeenCalledTimes(1);
    expect(startMachineProgram).toHaveBeenCalledWith("/usr/bin/play", expect.objectContaining({ memoryGroup: true }));
    expect(phases).toEqual(["stopping", "starting", "done"]);
    expect(dispatchShellCommand).not.toHaveBeenCalled();
    expect(interruptShellForeground).not.toHaveBeenCalled();

    // An Activity's terminal was started in the memory group as a whole;
    // one that was not is refused before anything stops.
    await expect(runDemoDockAction(machine(false), action, { display: "kms", terminalPath: "/dev/pts/3", stop }))
      .rejects.toThrow(/KMS display programs only in its memory group, and the terminal \/dev\/pts\/3 was not started in it/);
    await expect(runDemoDockAction(machine(null), action, { display: "kms", terminalPath: "/dev/pts/3", stop })).rejects.toThrow(/not running/);
    expect(stop).toHaveBeenCalledTimes(1);
    const grouped = machine(true);
    await runDemoDockAction(grouped, action, { display: "kms", terminalPath: "/dev/pts/3", stop });
    expect(grouped.terminalMemoryGroup).toHaveBeenCalledWith("/dev/pts/3");
    expect(dispatchShellCommand).toHaveBeenCalledWith("/usr/bin/play", expect.objectContaining({ path: "/dev/pts/3" }));
    expect(startMachineProgram).toHaveBeenCalledTimes(1);
  });

  it("groups every KMS launch", () => {
    const procedure = { surface: "display" as const, display: "kms" as const };
    expect(launchesInMemoryGroup(procedure)).toBe(true);
    expect(launchesInMemoryGroup({ ...procedure, memoryGroup: false })).toBe(true);
    // A terminal launch keeps what it asked for.
    expect(launchesInMemoryGroup({ surface: "terminal" })).toBe(false);
    expect(launchesInMemoryGroup({ surface: "terminal", memoryGroup: true })).toBe(true);
  });

  // A SCUMM game dropped on any computer: game-import asks for a terminal
  // whose display is kms (`kandelo-page-terminal --display=kms`), which
  // starts grouped wherever it is dropped, since every computer is a
  // display machine.
  it("scumm_drop_on_any_machine_starts_grouped", () => {
    const request = parseTerminalRequest(new TextEncoder().encode(JSON.stringify({
      version: 1, command: "/usr/bin/scummvm --config=/tmp/scummvm.ini monkey", title: "Imported games", display: "kms",
    })));
    expect(launchesInMemoryGroup({ surface: "display", display: request.display })).toBe(true);
  });

  // Review I2: fbdoom, DOSBox, the retro emulators and FFmpeg's fbdev
  // output have no build for memory groups, so starting one in a group
  // fails with ENOEXEC. They use no GL, so they run ordinary.
  it("keeps a framebuffer launch ordinary", () => {
    const request = parseTerminalRequest(new TextEncoder().encode(JSON.stringify({
      version: 1, command: "retro-play game.nes", title: "game.nes", display: "framebuffer",
    })));
    const procedure = { surface: "display" as const, display: request.display };
    expect(launchesInMemoryGroup(procedure)).toBe(false);
    // A framebuffer launch that asks for a group keeps that.
    expect(launchesInMemoryGroup({ ...procedure, memoryGroup: true })).toBe(true);
  });
});

describe("memory_group_command", () => {
  it("starts the program through the utility, joining the group or creating it", () => {
    expect(memoryGroupCommand(DISPLAY_GROUP, "/bin/login", ["login", "-p", "-f", "maker"])).toEqual({
      programPath: "/usr/bin/kandelo-memgroup",
      argv: ["kandelo-memgroup", "--name", "display", "--create", "--memory", "512M", "--gpu",
        "--", "/bin/login", "-p", "-f", "maker"],
    });
    expect(MEMORY_GROUP_UTILITY).toBe("/usr/bin/kandelo-memgroup");
  });

  it("asks for the GPU only for a group that declares it", () => {
    for (const group of [{ name: "build", memory: "64M" }, { name: "build", memory: "64M", gpu: false }]) {
      expect(memoryGroupCommand(group, "/usr/bin/make", ["/usr/bin/make", "-j4"]).argv)
        .toEqual(["kandelo-memgroup", "--name", "build", "--create", "--memory", "64M", "--", "/usr/bin/make", "-j4"]);
    }
  });

  // Everything after `--` is the program's, options included: the utility
  // parses none of it.
  it("passes the program's own options through untouched", () => {
    expect(memoryGroupCommand(DISPLAY_GROUP, "/bin/bash", ["bash", "-l", "-i", "--", "--gpu"]).argv.slice(IN_DISPLAY_GROUP.length))
      .toEqual(["/bin/bash", "-l", "-i", "--", "--gpu"]);
  });

  // The utility starts the program under its path, so a launch that names
  // it differently cannot be honoured and is refused, not renamed.
  it("refuses a program started under another name", () => {
    expect(() => memoryGroupCommand(DISPLAY_GROUP, "/bin/bash", ["-bash"]))
      .toThrow("/bin/bash cannot start in a memory group as '-bash'");
    expect(() => memoryGroupCommand(DISPLAY_GROUP, "/bin/bash", ["-bash"])).toThrow("login option");
    expect(() => memoryGroupCommand(DISPLAY_GROUP, "/bin/coreutils", ["ls", "-l"])).toThrow("as 'ls'");
    expect(() => memoryGroupCommand(DISPLAY_GROUP, "/bin/sh", [])).toThrow("without arguments");
    expect(() => memoryGroupCommand(DISPLAY_GROUP, "sh", ["sh"])).toThrow("absolute path");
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
