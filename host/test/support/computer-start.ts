import { encodeComputerStart, type ComputerStart } from "../../src/computer-start";
import type { KernelScratchRegion } from "../../src/kernel-scratch";

/** Start a kernel that no `CentralizedKernelWorker` has started, without files. */
export function startKernel(scratch: KernelScratchRegion, config: ComputerStart["config"]) {
  const record = encodeComputerStart({ config, contract: null, nosuid: false, savedComputer: false });
  const status = scratch.withLease((lease) => {
    lease.copyFrom(record);
    return lease.invokeKernelExport("kernel_start",
      [record.byteLength, lease.exportPointer(0, scratch.capacity), scratch.capacity]);
  });
  if (status !== 0) throw new Error(`the kernel does not start (errno ${-status})`);
}
