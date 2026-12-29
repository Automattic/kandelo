/**
 * [RUNTIME-WORKAROUND: V8-SHARED-MEMORY-GROW-MISSED-ON-RECEIPT] A Worker asks
 * for the size of the kernel's memory when it receives it, before any instance
 * uses it. The defect itself is a race that the entry's reproduction shows.
 */
import { expect, it } from "vitest";
import { prepareDirectKernel } from "../src/direct/direct-kernel-instance";
import type { DirectKernelPreparation } from "../src/direct/direct-workers";

it("asks for the size of a received kernel memory before it makes an instance on it", () => {
  const memory = new WebAssembly.Memory({ initial: 1, maximum: 2, shared: true });
  const order: string[] = [];
  const grow = memory.grow.bind(memory);
  memory.grow = (pages) => { order.push(`grow ${pages}`); return grow(pages); };
  prepareDirectKernel({
    kernelId: 1,
    memory,
    growGate: 0,
    get module(): WebAssembly.Module { order.push("instance"); throw new Error("not a kernel"); },
    imports: [],
  } as unknown as DirectKernelPreparation);
  expect(order).toEqual(["grow 0", "instance"]);
});
