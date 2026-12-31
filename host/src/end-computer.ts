/** How a computer ends in its kernel Worker. Both hosts do it alike; what only
 * one has to close is `EndPlatform`. */
import { formatHostErrorDiagnostic } from "./host-diagnostic";
import { kernelRealmDestroyResult, type KernelRealmDestroyResult } from "./kernel-realm-destroy";
import type { CentralizedKernelWorker } from "./kernel-worker";
import type { LaunchedImage } from "./program-launcher";
import type { ProgramRuntime } from "./program-runtime";

export interface EndPlatform {
  /** Undefined if the computer ends before it could start. */
  kernel(): CentralizedKernelWorker | undefined;
  workers(): { dispose?(): Promise<void> } | undefined;
  /** Take no more requests, and close the network. */
  stop(): void;
  /** Have what programs that are starting wait for fail now. */
  cancel(): void | Promise<void>;
  /** The Workers are about to end. */
  beforeWorkers?(): Promise<void>;
  /** No program runs any more, and a saved computer has its changes. */
  close(): Promise<void>;
}

export async function endComputer<Image extends LaunchedImage>(
  runtime: ProgramRuntime<Image>, platform: EndPlatform,
): Promise<KernelRealmDestroyResult> {
  platform.stop();
  // WHY: messages and system calls overlap whenever one waits. From here on
  // nothing new can begin, and what began before is over before the Workers
  // end. If that takes too long, the owner ends this Worker.
  const groups = runtime.closeMemoryGroups();
  void groups.catch(() => {});
  const ended = runtime.creators.closeAndRunAfterDrain(async () => {
    await groups;
    return endPrograms(runtime, platform);
  });
  platform.kernel()?.disposeRootfsDeferredTransport();
  const cancelled = Promise.resolve(platform.cancel());
  void cancelled.catch(() => {});
  const result = await ended;
  await cancelled;
  return result;
}

async function endPrograms<Image extends LaunchedImage>(
  runtime: ProgramRuntime<Image>, platform: EndPlatform,
): Promise<KernelRealmDestroyResult> {
  const kernel = platform.kernel();
  await kernel?.stopSavedDisk();
  await platform.beforeWorkers?.();
  await platform.workers()?.dispose?.();
  // [RUNTIME-WORKAROUND: JSC-TERMINATE-ATOMICS-WAIT-LEAK] The kernel wakes
  // every blocked Worker and lets it leave before it ends any by force:
  // where the defect is present (Bun; older WebKit and Safari builds, see the
  // registry entry), `Worker.terminate()` frees neither the thread nor the
  // memory of one parked in Atomics.wait. See
  // docs/jsc-terminate-atomics-wait-workaround.md.
  let detached = await runtime.shutdown();
  kernel?.wasmModules.clear();
  kernel?.sharedLibraries.clear();
  // Before anything that waits: the owner can go away meanwhile.
  let unsaved: string | undefined;
  if (kernel?.hasSavedDisk) {
    try {
      kernel.syncRootfsPersistence();
    } catch (error) {
      unsaved = `rootfs persistence shutdown sync failed: ${formatHostErrorDiagnostic(error)}`;
      console.error(unsaved);
    }
  }
  await platform.close();
  if (detached) {
    try {
      runtime.programs.closeMemories();
    } catch (error) {
      detached = false;
      console.warn(`[kernel-worker] the memory of a program may still be in use: ${formatHostErrorDiagnostic(error)}`);
    }
  }
  if (!detached) console.warn("[kernel-worker] a program's Worker may still run; ending this Worker ends it too");
  return kernelRealmDestroyResult(detached, unsaved);
}
