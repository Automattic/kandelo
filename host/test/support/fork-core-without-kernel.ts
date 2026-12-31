import { ForkCore } from "../../src/program/fork-core";

/** The fork state of a thread whose program changes no table: it never asks for a kernel. */
export function forkCoreWithoutKernel(memory: WebAssembly.Memory): ForkCore {
  return new ForkCore(memory, 4, 0, () => { throw new Error("this test has no kernel"); }, "test");
}
