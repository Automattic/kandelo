import type { KernelDriver } from "../../src/kernel/driver";
import { encodeOwnerProgram, type OwnerProgram } from "../../src/shared/owner-program";
import type { ProcessLayout } from "../../src/kernel/process-layout";
import { PROGRAM } from "./program-number";

/** `(module (import "env" "memory" (memory 18 1024 shared)))`: the least a
 * program can be. */
const EMPTY_PROGRAM = Uint8Array.of(
  0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
  0x02, 0x11, 0x01, 0x03, 0x65, 0x6e, 0x76, 0x06, 0x6d, 0x65, 0x6d, 0x6f, 0x72, 0x79,
  0x02, 0x03, 0x12, 0x80, 0x08,
);

/** Order a program as a computer's owner does, and leave it at that: the test
 * itself decides what becomes of the process, which has what the order says. */
export function orderTestProcess(worker: KernelDriver, order: Partial<OwnerProgram> = {}): number {
  let pid: number | undefined;
  let refusal: unknown;
  worker.requests.runProgram("", EMPTY_PROGRAM, encodeOwnerProgram({ argv: ["program"], env: [], ...order }), (made) => { pid = made; })
    .catch((error) => { refusal = error; });
  if (pid === undefined) throw new Error("The kernel made no process", { cause: refusal });
  return pid;
}

export interface TestProcess {
  readonly memory: WebAssembly.Memory;
  readonly channelOffset: number;
  readonly layout: ProcessLayout;
}

/** Give `pid` a program that the host holds, as `spawn` does with bytes. */
export function layOutProgram(
  worker: KernelDriver,
  pid: number,
  program: Uint8Array = EMPTY_PROGRAM,
): ProcessLayout {
  const attached = worker.attachProgram(pid, { bytes: program, name: "program" });
  if (attached < 0) throw new Error(`attachProgram(${pid}): errno ${-attached}`);
  const layout = worker.hostProgramLayout(pid, worker.processLimits);
  if (typeof layout === "number") throw new Error(`hostProgramLayout(${pid}): errno ${-layout}`);
  return layout;
}

/** Register `pid` with a real kernel, with memory but no Worker: the test
 * itself makes the system calls. A fork child has its parent's `layout`. */
export function registerTestProcess(
  worker: KernelDriver,
  pid: number,
  layout: ProcessLayout = layOutProgram(worker, pid),
): TestProcess {
  const memory = new WebAssembly.Memory({
    initial: layout.initialPages, maximum: layout.maximumPages, shared: true,
  });
  worker.registerProcess(PROGRAM, pid, memory, [layout.channelOffset]);
  return { memory, channelOffset: layout.channelOffset, layout };
}
