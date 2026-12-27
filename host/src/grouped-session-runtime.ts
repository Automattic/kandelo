/**
 * Memory groups of a machine: what is in use, and how their programs fork and
 * start threads. Everything else about such a program is as for any other
 * (program-runtime.ts); only its memory is a place in the group's
 * (group-place.ts).
 *
 * The kernel creates groups, sizes them and decides who is a member. This
 * holds no group of its own.
 */
import { formatHostErrorDiagnostic } from './host-diagnostic';
import { ERRNO } from './generated/abi';
import * as G from './generated/program-extensions';
import type { ForkExternrefProcessOwner } from './fork-externref-process-owner';
import type { ForkHostImportOwnerRuntime } from './fork-host-import-runtime';
import { launchGroupedForkWorker } from './grouped-fork-launch';
import { launchGroupedThreadWorker } from './grouped-thread-launch';
import type { GroupedWorkerObjects } from './grouped-worker-objects';
import { retryKernelEntryResult as retry } from './kernel-entry-retry';
import type { CentralizedKernelWorker, CentralizedKernelCallbacks } from './kernel-worker';
import { memoryGroupUsageInBytes, type MemoryGroupUsage } from './memory-group-usage';
import type { ProgramDriver } from './program-driver';
import type { LaunchedImage } from './program-launcher';
import type { programWorkerEvents } from './program-worker-events';
import { classifiedFailureCauseOrFallback, hostProcessFailureExitStatus, observeWasmIndirectCallTrap } from './trap-signals';
import type { WorkerAdapter } from './worker-adapter';
import { createWorkerQuiescence } from './worker-quiescence';

type ForkRequest = Parameters<NonNullable<CentralizedKernelCallbacks['onGroupedFork']>>[0];
type CloneRequest = Parameters<NonNullable<CentralizedKernelCallbacks['onGroupedClone']>>[0];

export interface GroupedSessionHost<Image extends LaunchedImage> {
  kernel(): CentralizedKernelWorker;
  readonly images: ReadonlyMap<number, Image>;
  readonly programs: Pick<ProgramDriver<Image>, 'exited' | 'failed' | 'hasEnded'>;
  readonly externrefs: ForkExternrefProcessOwner;
  readonly forkHostImports: ForkHostImportOwnerRuntime;
  readonly events: Pick<ReturnType<typeof programWorkerEvents<Image>>, 'message' | 'error' | 'exit'>;
  readonly createWorker: WorkerAdapter['createWorker'];
  readonly terminationProvesQuiescence: boolean;
  /** Add what only this host keeps with an image. */
  complete(image: LaunchedImage): Image;
  /** `image` runs as `pid` from now on. */
  publish(pid: number, image: Image): void;
}

export class GroupedSessionRuntime<Image extends LaunchedImage = LaunchedImage> {
  readonly #host: GroupedSessionHost<Image>;
  readonly #threads = new Map<number, GroupedWorkerObjects>();
  /** Children of `fork` whose image does not run yet. */
  readonly #forks = new Map<number, GroupedWorkerObjects>();

  constructor(host: GroupedSessionHost<Image>) {
    this.#host = host;
  }

  accepts(module: WebAssembly.Module): boolean {
    return WebAssembly.Module.customSections(module, G.MEMORY_GROUP_SECTION).length > 0;
  }

  /** One copied record per live group, in the kernel's id order, with its
   * sizes in bytes. A read creates nothing: it is never admission or a
   * shared-memory reservation. */
  async usage(): Promise<MemoryGroupUsage[]> {
    const kernel = this.#host.kernel();
    const usage: MemoryGroupUsage[] = [];
    for (const group of await retry(() => kernel.listMemoryGroups())) {
      const result = await retry(() => kernel.inspectMemoryGroupUsage(group));
      if (result === -ERRNO.EAGAIN) throw Error('inspect memory-group usage: allocator busy (EAGAIN); retry later');
      // A group can end between the listing and its inspection.
      if (result === -ERRNO.ENOENT) continue;
      if (typeof result === 'number') throw Error(`inspect memory-group usage: errno ${-result}`);
      usage.push(memoryGroupUsageInBytes(result));
    }
    return usage;
  }

  /** The image of `pid`, if it runs in a memory group. */
  #member(pid: number): Image & { space: NonNullable<Image['space']> } {
    const image = this.#host.images.get(pid);
    if (!image?.space || this.#host.programs.hasEnded(image)) throw Error(`Pid ${pid} runs no program of a memory group`);
    return image as Image & { space: NonNullable<Image['space']> };
  }

  async fork(request: ForkRequest): Promise<void> {
    const { images, programs, events, externrefs, forkHostImports: imports, ...host } = this.#host;
    const kernel = host.kernel(), forks = this.#forks;
    const { parentPid, childPid: pid, childReplica, channelOffset } = request;
    const parent = this.#member(parentPid);
    const libraries = kernel.sharedLibraries.forFork(parent.programModule, parent.libraries, true);
    let child: Image | undefined;
    await launchGroupedForkWorker({
      kernel, request, externrefs, imports, libraries,
      adapter: { createWorker: host.createWorker },
      parentGeneration: parent.externrefGeneration, programBytes: parent.programBytes, programModule: parent.programModule,
      terminationProvesQuiescence: host.terminationProvesQuiescence,
      isCurrent: (owner) => forks.get(pid) === owner || images.get(pid)?.worker === owner.worker,
      retain: (owner) => { forks.set(pid, owner); },
      discard: (owner) => { if (forks.get(pid) === owner) forks.delete(pid); },
      onRunning: ({ worker, generation }, secureExec) => {
        const layout = { ...parent.layout, channelOffset };
        const place = kernel.groupPlaceOf(childReplica, layout);
        child = host.complete({
          memory: place.memory, space: place.opened!.space, memoryLease: place,
          workerQuiescence: createWorkerQuiescence(), execRetirement: createWorkerQuiescence(),
          programBytes: parent.programBytes, programModule: parent.programModule, libraries, worker,
          argv: parent.argv, channelOffset, ptrWidth: 4, secureExec, layout, externrefGeneration: generation,
        });
        host.publish(pid, child);
        forks.delete(pid);
      },
      onMessage: (message, { worker }) => events.message(worker, pid, message),
      onError: (error, { worker }) => events.error(worker, pid, error),
      onExit: (code, { worker }) => events.exit(worker, pid, code),
    });
    // It can have ended before its image was here.
    const status = await retry(() => kernel.processExitStatus(pid));
    if (status !== undefined && images.get(pid) === child) void programs.exited(pid, status, undefined, child);
  }

  async clone(attachment: CloneRequest): Promise<void> {
    const { programs, forkHostImports: imports, ...host } = this.#host;
    const kernel = host.kernel();
    const { pid } = attachment;
    const image = this.#member(pid);
    const fail = (error: Error, trap = observeWasmIndirectCallTrap(error)): void => {
      const cause = classifiedFailureCauseOrFallback(error);
      console.error(`[process-worker] pid=${pid}: a thread failed: ${formatHostErrorDiagnostic(error)}`);
      void programs.failed(pid, image, cause, hostProcessFailureExitStatus(cause), trap);
    };
    await launchGroupedThreadWorker({
      kernel, attachment, imports,
      adapter: { createWorker: host.createWorker },
      generation: image.externrefGeneration, programBytes: image.programBytes, programModule: image.programModule, libraries: image.libraries,
      terminationProvesQuiescence: host.terminationProvesQuiescence,
      isCurrent: (thread) => this.#threads.get(thread.tid) === thread,
      retain: (thread) => { this.#threads.set(thread.tid, thread); },
      discard: (thread) => { if (this.#threads.get(thread.tid) === thread) this.#threads.delete(thread.tid); },
      onMessage: (message) => {
        if (host.images.get(pid) !== image || programs.hasEnded(image)) return;
        if (message.type === 'error' && message.pid === pid) fail(Error(message.message), message.wasmIndirectCallTrap);
        else if (message.type === 'fork_resume_module' && message.pid === pid) kernel.rememberForkResumeModule(image.programModule, message);
      },
      onError: (error) => fail(error),
      onExit: (code, thread) => { if (code && !thread.quiescent) fail(Error(`its Worker exited with code ${code}`)); },
    });
  }

  /** Hand over the threads of the program that runs as `pid`, to end them. */
  takeThreads(pid: number): GroupedWorkerObjects[] {
    const threads = [...this.#threads.values()].filter((thread) => thread.pid === pid);
    for (const { tid } of threads) this.#threads.delete(tid);
    return threads;
  }

  /** Whether thread `tid`, which exited, is one of a memory group's program. If
   * so, it gives back what it had once its Worker has stopped. */
  threadExit(pid: number, tid: number): boolean {
    const thread = this.#threads.get(tid);
    if (!thread || thread.pid !== pid) return false;
    const { programs, images, ...host } = this.#host;
    const kernel = host.kernel(), image = images.get(pid);
    void (async () => {
      await kernel.waitForMemoryGroupReplicaQuiescence(thread.handle);
      // Its program ended meanwhile, and takes it along.
      if (this.#threads.get(tid) !== thread) return;
      // The Worker can no longer run: free its in-thread kernel descriptors,
      // or fail the kernel if it died holding the kernel lock.
      kernel.releaseDirectGroupedThread(pid, tid);
      const status = await retry(() => kernel.retireMemoryGroupThread(thread.handle));
      if (this.#threads.get(tid) !== thread) return;
      if (status < 0) throw Error(`a thread could not give back its memory: errno ${-status}`);
      this.#threads.delete(tid);
    })().catch((error) => {
      console.error(`[kernel-worker] pid=${pid} tid=${tid}: ${formatHostErrorDiagnostic(error)}`);
      if (image) void programs.failed(pid, image, 'workerLost', hostProcessFailureExitStatus('workerLost'));
    });
    return true;
  }

  /** Close every group and end its programs. */
  async stop(): Promise<void> {
    const kernel = this.#host.kernel();
    for (const group of await retry(() => kernel.listMemoryGroups())) {
      const status = await retry(() => kernel.stopMemoryGroup(group));
      // One that ended since then has nothing left to stop.
      if (status < 0 && status !== -ERRNO.ENOENT) throw Error(`stop memory group ${group}: errno ${-status}`);
    }
  }
}
