import type { CentralizedKernelWorker } from "../../src/kernel-worker";
import { listMachineDirectory, readMachineFile, writeMachineFile } from "../support/machine-requests";

export async function exerciseInspectionAdmission(worker: CentralizedKernelWorker) {
  worker.rootfsLazyResourceLimits().dispose();
  const budget = worker.rootfsTransportMetadataBudget();
  const before = budget.used;
  const ioBefore = worker.rootfsIoMemory().used;
  const held = budget.reserve(budget.limit - before);
  let failure: { code?: unknown; errno?: unknown; message: string } | undefined;
  try {
    worker.rootfsLazyResourceLimits().dispose();
  } catch (error) {
    const detail = error as { code?: unknown; errno?: unknown };
    failure = { code: detail.code, errno: detail.errno, message: String(error) };
  } finally { held.release(); }
  await Promise.resolve();
  const ioAfter = worker.rootfsIoMemory().used;
  const { data, mode } = await readMachineFile(worker, "/state");
  const entries = (await listMachineDirectory(worker, "/")).length;
  await writeMachineFile(worker, "/after-inspection-refusal", new TextEncoder().encode("usable journal"), 0o640);
  worker.syncRootfsPersistence();
  return { failure, before, remaining: budget.used, ioBefore, ioAfter,
    state: new TextDecoder().decode(data), mode: mode & 0o7777, entries };
}
