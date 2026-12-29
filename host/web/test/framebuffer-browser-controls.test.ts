import { afterEach, describe, expect, it, vi } from "vitest";
import { attachPointerLockMouse } from "../src/framebuffer/browser-controls.js";
import { HOST_INPUT_WIRE } from "../../src/generated/abi.js";

class Target {
  readonly listeners = new Map<string, (event: object) => void>();
  addEventListener(name: string, listener: (event: object) => void) { this.listeners.set(name, listener); }
  removeEventListener(name: string) { this.listeners.delete(name); }
  fire(type: string, event: object = {}) {
    this.listeners.get(type)?.({ type, preventDefault() {}, ...event });
  }
}

describe("a mouse locked to the framebuffer", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("reports how far it moved in the canvas's own units, only while locked", () => {
    const doc = Object.assign(new Target(), { pointerLockElement: null as unknown, defaultView: new Target() });
    const canvas = Object.assign(new Target(), {
      ownerDocument: doc,
      getBoundingClientRect: () => ({ width: 320, height: 200 }),
    });
    const { kinds, pointerFlags } = HOST_INPUT_WIRE;
    const reported: number[][] = [];
    const mouse = attachPointerLockMouse(canvas as unknown as HTMLCanvasElement, (record) => {
      const view = new DataView(record.buffer);
      reported.push([view.getUint32(0, true), view.getUint32(4, true),
        ...[8, 12, 16, 20].map((at) => view.getFloat32(at, true))]);
    });
    canvas.fire("mousemove", { buttons: 0, movementX: 5, movementY: 5 });
    expect(reported).toEqual([]);
    doc.pointerLockElement = canvas;
    const { relative, left, anyButton, down } = pointerFlags;
    canvas.fire("mousedown", { buttons: 1, movementX: 9, movementY: 9 });
    canvas.fire("mousemove", { buttons: 1, movementX: 10, movementY: -5 });
    doc.fire("mouseup", { buttons: 0, movementX: 0, movementY: 0 });
    expect(reported).toEqual([
      [kinds.pointer, relative | left | anyButton | down, 0, 0, 320, 200],
      [kinds.pointer, relative | left | anyButton, 10, -5, 320, 200],
      [kinds.pointer, relative, 0, 0, 320, 200],
    ]);
    reported.length = 0;
    doc.pointerLockElement = null;
    doc.fire("pointerlockchange");
    expect(reported.map(([kind]) => kind)).toEqual([kinds.pointerLost]);
    mouse.close();
  });
});
