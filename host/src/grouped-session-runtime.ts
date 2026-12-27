import type { LibraryImage } from './library-image';
import { processMetadataText, type ProcessMetadataEntry } from "./process-metadata-entry";
import { GroupedWorkerObjects } from './grouped-worker-objects';
import { CentralizedKernelWorker, type CentralizedKernelCallbacks } from './kernel-worker';
import type { ProcessMemoryLayout } from './process-memory';
import type { ProcessMemoryLimits } from './process-layout';
import * as G from './generated/program-extensions';
import { ERRNO } from './generated/abi';
import { ForkExternrefProcessOwner } from './fork-externref-process-owner';
import { ForkHostImportOwnerRuntime } from './fork-host-import-runtime';
import type { GroupReplicaLaunch } from './group-memory-transport';
import type { WorkerAdapter } from './worker-adapter';
import { startGroupedExecWorker } from './grouped-exec-launch';
import type { PreparedExecLaunchRequest } from './exec-target';
import { launchGroupedForkWorker } from './grouped-fork-launch';
import { launchGroupedThreadWorker } from './grouped-thread-launch';
import { retryKernelEntryResult as retry } from './kernel-entry-retry';
import { memoryGroupUsageInBytes, type MemoryGroupUsage } from './memory-group-usage';
import type { CentralizedWorkerInitMessage, WorkerToHostMessage } from './worker-protocol';
import { observeWasmIndirectCallTrap } from './trap-signals';

interface Process {
  owner: GroupedWorkerObjects;
  bytes: SharedArrayBuffer;
  module: WebAssembly.Module;
  /** The compiled libraries its Workers received (shared-libraries.ts). */
  libraries: readonly LibraryImage[];
  layout: ProcessMemoryLayout;
  retiring?: Promise<void>;
  replacing?: boolean;
}
type ForkRequest = Parameters<NonNullable<CentralizedKernelCallbacks['onGroupedFork']>>[0];
type CloneRequest = Parameters<NonNullable<CentralizedKernelCallbacks['onGroupedClone']>>[0];

/** The kernel refused a launch into a memory group. `errno` is the kernel's
 * own answer: quota (`EAGAIN`), budget or constructor (`ENOMEM`), a sealed
 * group (`EBUSY`), or a group the image was not committed for (`EPERM`). */
export class GroupedLaunchRefusal extends Error {
  constructor(operation: string, readonly errno: number) {
    super(`${operation}: errno ${errno}`);
    this.name = 'GroupedLaunchRefusal';
  }
}

/** Lives solely in the disposable kernel Worker. Never publishes a Memory or
 * view to its embedding page. Existing grouped helpers own exact execution,
 * reference and native-wait retirement; this owner connects ordinary launch. */
export class GroupedSessionRuntime {
  private readonly processes = new Map<number, Process>();
  private readonly threads = new Map<number, GroupedWorkerObjects>();
  private readonly exitPublications = new Set<Promise<void>>();
  private readonly externrefs = new ForkExternrefProcessOwner();
  private readonly imports = new ForkHostImportOwnerRuntime(this.externrefs);
  private closed = false;
  private closing = false;
  private shutdown?: Promise<void>;
  private readonly launches = new Set<Promise<void>>();
  /** The kernel creates groups, sizes them and decides who is a member. This
   * owner holds no group of its own: every launch names the group the kernel
   * decided, and this adapter builds the Memory and Workers for it. */
  constructor(private readonly kernel: CentralizedKernelWorker, private readonly adapter: WorkerAdapter,
    private readonly joins: boolean,
    private readonly onExit: (pid: number, status: number, generation: number) => void,
    private readonly report: (pid: number, error: Error) => void) {}

  accepts(module: WebAssembly.Module): boolean {
    return WebAssembly.Module.customSections(module, G.MEMORY_GROUP_SECTION).length > 0;
  }
  /** One copied record per live group, in the kernel's id order, with its
   * sizes in bytes. A read creates nothing: it is never admission or a
   * shared-memory reservation. */
  async usage(): Promise<MemoryGroupUsage[]> {
    const groups = await retry(() => this.kernel.listMemoryGroups());
    const usage: MemoryGroupUsage[] = [];
    for (const group of groups) {
      const result = await retry(() => this.kernel.inspectMemoryGroupUsage(group));
      if (result === -ERRNO.EAGAIN) throw Error('inspect memory-group usage: allocator busy (EAGAIN); retry later');
      // A group can end between the listing and its inspection.
      if (result === -ERRNO.ENOENT) continue;
      if (typeof result === 'number') throw Error(`inspect memory-group usage: errno ${-result}`);
      usage.push(memoryGroupUsageInBytes(result));
    }
    return usage;
  }
  has(pid: number): boolean { return this.processes.has(pid); }
  private current(process: Process): boolean { return this.processes.get(process.owner.pid) === process && !process.replacing && !process.retiring; }
  private number(value: number, operation: string): number {
    if (value < 0) throw Error(`${operation}: errno ${-value}`);
    return value;
  }
  /** The kernel constructs a group's backing at its first launch, never
   * before: creating a group spends no shared Memory reservation. */
  private async ensureBacking(group: number): Promise<void> {
    const status = await retry(() => this.kernel.ensureMemoryGroupBacking(group));
    if (status < 0) throw new GroupedLaunchRefusal('memory-group backing', -status);
  }
  private fault(process: Process, error: Error, trap = observeWasmIndirectCallTrap(error)): void {
    if (!this.current(process)) return;
    const { pid, handle } = process.owner;
    this.report(pid, error);
    void retry(() => this.kernel.recordMemoryGroupCrash(handle, 'workerLost', trap)).catch(failure => this.report(pid, failure));
  }
  private message(process: Process, message: WorkerToHostMessage): void {
    if (!this.current(process)) return;
    if (message.type === 'error' && message.pid === process.owner.pid) {
      this.fault(process, Error(message.message), message.wasmIndirectCallTrap);
    } else if (message.type === 'fork_resume_module' && message.pid === process.owner.pid) {
      this.kernel.rememberForkResumeModule(process.module, message);
    }
  }

  private publishRetiredExit(pid: number, status: number, generation: number): Promise<void> {
    // A host-owned root has no guest parent to consume its zombie. Reap only
    // after exact image retirement; Rust leaves guest-owned wait status intact.
    const completion = retry(() => this.kernel.reapHostOwnedExitedProcess(pid))
      .then(() => { this.onExit(pid, status, generation); });
    // The execution image is already gone from the live map. A busy entry
    // can defer its reap, so destroy must still own this final publication.
    this.exitPublications.add(completion);
    void completion.then(
      () => { this.exitPublications.delete(completion); },
      () => { this.exitPublications.delete(completion); },
    );
    return completion;
  }

  /** Start `pid` as a root of `group`, the group the kernel decided its
   * image runs in. The kernel admits only that group.
   *
   * `replacesExecImage` is set when `pid` is a running ordinary process whose
   * exec committed into the group: its ordinary image has retired, its host
   * registration is the empty one exec leaves behind, and its process state
   * (descriptors, signals, credentials) is kept. */
  launch(pid: number, group: number, bytes: SharedArrayBuffer, module: WebAssembly.Module, argv: ProcessMetadataEntry[], env: ProcessMetadataEntry[],
    limits: ProcessMemoryLimits, secureExec: boolean, committedExecutable = false,
    replacesExecImage = false): Promise<void> {
    const pending = this.launchRoot(pid, group, bytes, module, argv, env, limits, secureExec,
      committedExecutable, replacesExecImage);
    this.launches.add(pending);
    void pending.then(() => this.launches.delete(pending), () => this.launches.delete(pending));
    return pending;
  }

  private async launchRoot(pid: number, group: number, bytes: SharedArrayBuffer, module: WebAssembly.Module, argv: ProcessMetadataEntry[], env: ProcessMetadataEntry[],
    limits: ProcessMemoryLimits, secureExec: boolean, committedExecutable: boolean,
    replacesExecImage: boolean): Promise<void> {
    if (this.closed || this.closing || this.processes.has(pid) || !this.accepts(module)
        || (replacesExecImage && !committedExecutable)) throw Error('Invalid grouped root launch');
    this.number(this.kernel.validateExecMetadata(argv, env, 4), 'grouped launch metadata');
    // Keep ordinary refusals before publication. Path/spawn commit already
    // owns the retained executable and its credentials.
    if (!committedExecutable) {
      this.number(await retry(() => this.kernel.attachProgram(pid, { bytes: new Uint8Array(bytes), name: processMetadataText(argv[0] ?? '') || 'program' })), 'attach grouped executable');
    }
    if (this.closing || this.closed) throw Error('Grouped root admission closed');
    await this.ensureBacking(group);
    const prepared = await this.kernel.prepareMemoryGroupRoot(group, pid, limits.maximumPages, limits.threads);
    if (typeof prepared === 'number') throw new GroupedLaunchRefusal('grouped root preparation', -prepared);
    const { receipt, handle, layout } = prepared;
    const generation = this.externrefs.startGeneration(pid);
    let launch!: GroupReplicaLaunch;
    let init!: Omit<CentralizedWorkerInitMessage, 'memory'>;
    let observed = false;
    const owner = new GroupedWorkerObjects(handle, receipt, generation, {
      adapter: this.adapter,
      launch: () => {
        if (this.closed || !this.current(process)) throw Error('Grouped root admission closed');
        return launch;
      },
      readinessTimeoutMs: 10000,
    }, () => this.externrefs.releaseGeneration(generation));
    const { worker } = owner;
    const libraries = this.kernel.sharedLibraries.forProgram(module, true);
    const process: Process = { owner, bytes, module, libraries, layout };
    this.kernel.sharedLibraries.listen(worker);
    const bindWorker = () => {
      if (observed) return;
      this.kernel.observeMemoryGroupReplicaWorker(handle, worker, { terminationProvesQuiescence: this.joins,
        retireHostReferences: () => owner.disposeReferences() });
      observed = true;
      this.processes.set(pid, process);
    };
    await this.kernel.runMemoryGroupRootLaunch(handle, {
      publishTransport: result => { launch = result; },
      bindWorker,
      registerProcess: () => this.kernel.registerMemoryGroupProcess(handle, [layout.channelOffset], {
        ...layout, ptrWidth: 4,
        // A committed program already has its arguments.
        ...(committedExecutable ? {} : { argv, env }),
        ...(replacesExecImage ? { preserveProcessState: true } : {}) }),
      connectImports: () => {
        const endpoint = this.imports.createWorker({ pid, generationId: generation.id,
          authorizeSender: () => { if (!this.current(process)) throw Error('Stale grouped root sender'); },
          onDiagnostic: error => this.fault(process, error instanceof Error ? error : Error(String(error))) });
        const message = (value: any) => {
          try {
            if (value.type === 'fork_host_import') { if (!endpoint.dispatch(value.wake)) throw Error('Stale grouped root wake'); }
            else if (value.type === 'fork_resume_connect') this.kernel.connectForkResume(value);
            else {
              if (value.type === 'memory_quiescent') owner.acceptQuiescence(value);
              this.message(process, value);
            }
          } catch (error) { this.fault(process, error instanceof Error ? error : Error(String(error))); }
        };
        const error = (error: Error) => this.fault(process, error);
        const exit = (code: number) => { if (code && this.current(process)) this.fault(process, Error(`Grouped Worker exit ${code}`)); };
        worker.on('message', message); worker.on('error', error); worker.on('exit', exit);
        owner.attach(endpoint, () => { worker.off('message', message); worker.off('error', error); worker.off('exit', exit); });
        init = { type: 'centralized_init', pid, programBytes: bytes, programModule: module,
          channelOffset: layout.channelOffset, secureExec, argv, env, ptrWidth: 4,
          externrefGenerationId: generation.id, forkHostImports: endpoint.init,
          kernelAbiVersion: this.kernel.getKernelAbiVersion(), kernelAbiContractDigest: this.kernel.getKernelAbiContractDigest() ?? undefined,
        syscallSubmit: this.kernel.syscallSubmitModules(),
        forkResumeStatus: this.kernel.forkResumeStatus(), forkResumeModules: this.kernel.forkResumeModules(module), libraries };
      },
      startWorker: () => {
        if (this.closed || !worker.start()) throw Error('Grouped root start cancelled');
      },
      waitReady: () => owner.waitReady(),
      deliverLaunch: () => {
        if (!this.current(process)) throw Error('Grouped root replaced before launch delivery');
        owner.deliverLaunch({ ...init, direct: this.kernel.directAttachmentForGroupedTask(owner.receipt.pid, owner.receipt.tid) },
          this.kernel.wasmModules);
      },
      sealAbsence: () => {
        bindWorker();
        return this.kernel.sealMemoryGroupReplicaWorkerAbsence(handle, worker);
      },
      retireImage: async () => {
        this.number(await retry(() => this.kernel.retireMemoryGroupImage(handle)), 'retire grouped root');
      },
      discardTransport: () => { if (this.processes.get(pid) === process) this.processes.delete(pid); },
      containFailure: cause => this.kernel.containMemoryGroupLaunchFailure(cause),
    });
  }

  async fork(request: ForkRequest): Promise<void> {
    const parent = this.processes.get(request.parentPid);
    if (this.closed || !parent || parent.replacing) throw Error('Grouped fork lost its parent');
    let child!: Process;
    const libraries = this.kernel.sharedLibraries.forFork(parent.module, parent.libraries, true);
    await launchGroupedForkWorker({ kernel: this.kernel, request, adapter: this.adapter, externrefs: this.externrefs,
      imports: this.imports, parentGeneration: parent.owner.generation, programBytes: parent.bytes, programModule: parent.module, libraries,
      maximumVirtualPages: parent.layout.maximumPages,
      terminationProvesQuiescence: this.joins,
      isCurrent: owner => this.processes.get(owner.pid)?.owner === owner,
      retain: owner => { child = { ...parent, owner, libraries,
        layout: { ...parent.layout, channelOffset: request.channelOffset }, retiring: undefined, replacing: false }; this.processes.set(owner.pid, child); },
      discard: owner => { if (this.processes.get(owner.pid)?.owner === owner) this.processes.delete(owner.pid); },
      onMessage: message => this.message(child, message), onError: error => this.fault(child, error),
      onExit: code => { if (code) this.fault(child, Error(`Grouped child Worker exit ${code}`)); },
    });
  }
  async clone(attachment: CloneRequest): Promise<void> {
    const process = this.processes.get(attachment.pid);
    if (this.closed || !process || process.replacing) throw Error('Grouped clone lost its image');
    await launchGroupedThreadWorker({ kernel: this.kernel, attachment,
      adapter: this.adapter, imports: this.imports, generation: process.owner.generation, programBytes: process.bytes, programModule: process.module, libraries: process.libraries,
      terminationProvesQuiescence: this.joins, isCurrent: thread => this.threads.get(thread.tid) === thread,
      retain: thread => this.threads.set(thread.tid, thread), discard: thread => this.threads.delete(thread.tid),
      onMessage: message => this.message(process, message),
      onError: error => this.fault(process, error), onExit: (code, thread) => { if (code && !thread.quiescent) this.fault(process, Error(`Grouped pthread Worker exit ${code}`)); },
    });
  }
  threadExit(pid: number, tid: number): boolean {
    const thread = this.threads.get(tid), process = this.processes.get(pid);
    if (!thread || thread.pid !== pid) return false;
    if (!process || thread.referencesDisposed) return true;
    // The kernel calls this once after logical SYS_EXIT. The later Worker
    // thread_exit message repeats it. Only the exact terminal fence proves stop.
    void (async () => {
      await this.kernel.waitForMemoryGroupReplicaQuiescence(thread.handle);
      // The Worker can no longer run: free its in-thread kernel descriptors,
      // or fail the kernel if it died holding the kernel lock.
      this.kernel.releaseDirectGroupedThread(pid, tid);
      this.number(await retry(() => this.kernel.retireMemoryGroupThread(thread.handle)), 'retire grouped pthread');
      this.threads.delete(tid);
    })().catch(error => this.fault(process, error));
    return true;
  }
  /** Replace the image of a member with a grouped one that is committed. */
  async exec(request: PreparedExecLaunchRequest): Promise<void> {
    const { pid } = request;
    const previous = this.processes.get(pid);
    if (!previous || this.closed || !request.groupedExec) throw Error('Grouped exec lost its image during commit');
    const libraries = this.kernel.sharedLibraries.forProgram(request.targetModule, true);
    await startGroupedExecWorker({ libraries, kernel: this.kernel, request, previousImage: previous.owner.handle,
      previousGeneration: previous.owner.generation, externrefs: this.externrefs, imports: this.imports, adapter: this.adapter,
      terminationProvesQuiescence: this.joins,
      isCurrent: owner => this.processes.get(owner.pid)?.owner === owner,
      onCommitted: () => { previous.replacing = true; },
      retirePreviousReferences: () => {
        for (const thread of this.threads.values()) {
          if (thread.generation === previous.owner.generation) this.threads.delete(thread.tid);
        }
      },
      retain: owner => {
        this.kernel.sharedLibraries.released(previous.libraries);
        const layout = request.groupedExec!.layout;
        this.processes.set(owner.pid, { owner, bytes: request.targetBytes,
          module: request.targetModule, libraries, layout });
      },
      onTerminated: (_signal, status) => {
        this.processes.delete(pid);
        void this.publishRetiredExit(pid, status, previous.owner.generation.id)
          .catch(error => this.report(pid, error instanceof Error ? error : Error(String(error))));
      },
      onMessage: (message, owner) => { const current = this.processes.get(owner.pid); if (current?.owner === owner) this.message(current, message); },
      onError: (error, owner) => { const current = this.processes.get(owner.pid); if (current?.owner === owner) this.fault(current, error); },
      onExit: (code, owner) => { const current = this.processes.get(owner.pid); if (code && current?.owner === owner) this.fault(current, Error(`Grouped exec Worker exit ${code}`)); },
    });
  }
  /**
   * A member's exec committed to a program with no grouped build: the
   * kernel made the new image ordinary, and this session's image for `pid`
   * is superseded. Mark it on the commit stack so nothing treats it as the
   * current image. `retire` releases it once its Workers are stopped and the
   * ordinary image is registered; `restore` gives it back to the ordinary
   * exit path if the process dies before that.
   */
  supersede(pid: number): { readonly retire: () => Promise<void>; readonly restore: () => void } | undefined {
    const previous = this.processes.get(pid);
    if (!previous || this.closed || previous.replacing || previous.retiring) return undefined;
    previous.replacing = true;
    return {
      retire: async () => {
        const members = [...this.threads.values()].filter(thread => thread.pid === pid);
        const retired = await retry(() => this.kernel.retireMemoryGroupImage(previous.owner.handle));
        if (retired !== 0) throw Error(`Superseded grouped image retirement pid=${pid}: errno ${-retired}`);
        for (const thread of members) this.threads.delete(thread.tid);
        if (this.processes.get(pid) === previous) this.processes.delete(pid);
        this.kernel.sharedLibraries.released(previous.libraries);
      },
      restore: () => { previous.replacing = false; },
    };
  }
  exit(pid: number, status: number): boolean {
    const process = this.processes.get(pid);
    if (!process) return false;
    if (process.replacing || process.retiring) return true;
    process.retiring = (async () => {
      const members = [...this.threads.values()].filter(thread => thread.pid === pid);
      const retired = await retry(() => this.kernel.retireMemoryGroupImage(process.owner.handle));
      if (retired !== 0) throw Error(`Grouped image retirement pid=${pid}: errno ${-retired}`);
      for (const thread of members) this.threads.delete(thread.tid);
      if (this.processes.get(pid) === process) this.processes.delete(pid);
      this.kernel.sharedLibraries.released(process.libraries);
      await this.publishRetiredExit(pid, status, process.owner.generation.id);
    })();
    void process.retiring.catch(error => this.report(pid, error));
    return true;
  }
  /** Begin before platform creator draining: Rust closes real admission and
   * selects every current member, including pending/stopped native launches. */
  requestShutdown(): Promise<void> {
    this.closing = true;
    return this.shutdown ??= (async () => {
      // The kernel lists every group it owns; each is sealed and its members
      // signalled by the kernel's own selection.
      for (const id of await retry(() => this.kernel.listMemoryGroups())) {
        const status = await retry(() => this.kernel.stopMemoryGroup(id));
        // A group that ended since the listing has nothing left to stop.
        if (status !== -ERRNO.ENOENT) this.number(status, 'stop memory group');
      }
    })();
  }
  async destroy(): Promise<void> {
    await this.requestShutdown();
    await Promise.allSettled(this.launches);
    this.closed = true;
    const live = [...this.processes.values()];
    for (const process of live) {
      // The kernel publishes exit only after its exact all-replica stop fence.
      while (!process.retiring && this.processes.get(process.owner.pid) === process) {
        await new Promise<void>(resolve => setTimeout(resolve, 0));
      }
      await process.retiring;
    }
    await Promise.all(this.exitPublications);
  }
}
