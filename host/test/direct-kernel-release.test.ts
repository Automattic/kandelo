/**
 * Letting go of a Worker's in-thread kernel when its program has ended
 * (host/src/direct/direct-kernel-instance.ts). On JavaScriptCore the Worker
 * then waits for its instances to be collected, so nothing long-lived may
 * still reach the bridge to the ended process's memory.
 */
import { expect, it } from "vitest";
import { bindGuestBridge, releaseDirectKernel } from "../src/direct/direct-kernel-instance";

it("empties the table that reaches the ended process's bridge", () => {
  const kernelMemory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
  const processMemory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
  const slots = new WebAssembly.Table({ element: "anyfunc", initial: 3 });
  const held = () => [0, 1, 2].map((slot) => slots.get(slot) !== null);

  bindGuestBridge(slots, kernelMemory, 0, 100, processMemory);
  expect(held()).toEqual([true, true, true]);
  releaseDirectKernel();
  expect(held()).toEqual([false, false, false]);

  // A Worker that never attached, or was released already, has nothing to empty.
  expect(() => releaseDirectKernel()).not.toThrow();
});
