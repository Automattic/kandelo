import { GroupedWorkerObjects } from './grouped-worker-objects';
import type { LibraryImage } from './library-image';
import type { CentralizedKernelWorker, GroupedThreadChannelAttachment, GroupedThreadLaunch } from './kernel-worker';
import type { ForkExternrefGeneration } from './fork-reference-broker';
import type { ForkHostImportOwnerRuntime } from './fork-host-import-runtime';
import type { CentralizedThreadInitMessage } from './worker-protocol';
import type { WorkerAdapter } from './worker-adapter';
import { patchWasmForThread } from './worker-main';

export interface GroupedThreadWorkerOptions {
  /** The compiled libraries its Worker receives (shared-libraries.ts). */
  readonly libraries: readonly LibraryImage[];
  readonly kernel: CentralizedKernelWorker;
  readonly attachment: GroupedThreadChannelAttachment;
  readonly adapter: WorkerAdapter;
  readonly imports: ForkHostImportOwnerRuntime;
  readonly generation: ForkExternrefGeneration;
  readonly programBytes: SharedArrayBuffer;
  /** The module compiled from `programBytes`. */
  readonly programModule: WebAssembly.Module;
  readonly terminationProvesQuiescence: boolean;
  readonly isCurrent: (thread: GroupedWorkerObjects) => boolean;
  readonly retain: (thread: GroupedWorkerObjects) => void;
  readonly discard: (thread: GroupedWorkerObjects) => void;
  readonly onMessage: (message: any, thread: GroupedWorkerObjects) => void;
  readonly onError: (error: Error, thread: GroupedWorkerObjects) => void;
  readonly onExit: (code: number, thread: GroupedWorkerObjects) => void;
}


/** Native objects for the actual kernel clone owner. This adapter neither
 * selects startup order nor authorizes rollback, delivery or reclamation. */
export async function launchGroupedThreadWorker(options: GroupedThreadWorkerOptions): Promise<GroupedWorkerObjects> {
  const { kernel, attachment } = options;
  let ownership!: GroupedWorkerObjects, plan!: GroupedThreadLaunch;
  let init!: Omit<CentralizedThreadInitMessage, 'memory'>;
  let threadModule: WebAssembly.Module | undefined;
  let forward = false;
  const messages: any[] = [], errors: Error[] = [], exits: number[] = [];
  await kernel.runMemoryGroupThreadLaunch(attachment, {
    createObjects: (receipt, selected) => {
      plan = selected;
      ownership = new GroupedWorkerObjects(plan.handle, receipt, options.generation,
        { adapter: options.adapter, launch: () => plan.launch });
    },
    bindWorker: () => {
      kernel.observeMemoryGroupReplicaWorker(plan.handle, ownership.worker,
        { terminationProvesQuiescence: options.terminationProvesQuiescence, retireHostReferences: () => ownership.disposeReferences() });
      options.retain(ownership);
    },
    connectImports: secureExec => {
      const exact = ownership;
      const endpoint = options.imports.createWorker({ pid: exact.pid, generationId: options.generation.id,
        authorizeSender: () => { if (!options.isCurrent(exact)) throw Error('Stale grouped thread host-import sender'); } });
      ownership.attachEndpoint(endpoint);
      const onMessage = (message: any): void => {
        try {
          if (message.type === 'fork_host_import') {
            if (!endpoint.dispatch(message.wake)) throw Error('Stale grouped thread host-import wake');
          } else if (message.type === 'fork_resume_connect') {
            kernel.connectForkResume(message);
          } else {
            if (message.type === 'memory_quiescent') exact.acceptQuiescence(message);
            if (forward) options.onMessage(message, exact); else messages.push(message);
          }
        } catch (cause) {
          const error = cause instanceof Error ? cause : Error(String(cause));
          if (forward) options.onError(error, exact); else errors.push(error);
        }
      };
      const onError = (error: Error): void => { if (forward) options.onError(error, exact); else errors.push(error); };
      const onExit = (code: number): void => { if (forward) options.onExit(code, exact); else exits.push(code); };
      ownership.worker.on('message', onMessage); ownership.worker.on('error', onError); ownership.worker.on('exit', onExit);
      ownership.attachObserverCleanup(() => {
        ownership.worker.off('message', onMessage); ownership.worker.off('error', onError); ownership.worker.off('exit', onExit);
        messages.length = errors.length = exits.length = 0;
        threadModule = undefined;
      });
      init = { type: 'centralized_thread_init', pid: exact.pid, tid: exact.tid, programBytes: options.programBytes,
        // Only the imports: the grouped Worker decides which program it admits.
        programFunctionImports: kernel.programArtifactPolicy(options.programModule, options.programBytes)?.functionImports,
        processChannelOffset: plan.processChannelOffset, channelOffset: plan.allocation.channelOffset,
        secureExec, externrefGenerationId: options.generation.id, forkHostImports: endpoint.init,
        fnPtr: plan.entry.fnPtr, argPtr: plan.entry.argPtr, stackPtr: plan.entry.stackPtr, tlsPtr: plan.entry.tlsPtr,
        ctidPtr: plan.entry.ctidPtr, tls: plan.allocation.tls,
        ptrWidth: 4, kernelAbiVersion: kernel.getKernelAbiVersion(),
        kernelAbiContractDigest: kernel.getKernelAbiContractDigest() ?? undefined,
        syscallSubmit: kernel.syscallSubmitModules(), forkResumeStatus: kernel.forkResumeStatus(), libraries: options.libraries };
      kernel.sharedLibraries.listen(ownership.worker);
    },
    startWorker: () => { if (!ownership.worker.start()) throw Error('Native pthread constructor was cancelled'); },
    constructorUncertain: () => ownership.constructorUncertain,
    waitReady: async () => {
      await ownership.waitReady();
      // Keep the kernel-owned module reachable while this Worker holds its
      // instance, including when every caller uses the same large program.
      threadModule = await kernel.wasmModules.threadModule(options.programBytes, patchWasmForThread);
    },
    installRuntimeListeners: () => {
      forward = true;
      for (const message of messages.splice(0)) options.onMessage(message, ownership);
      for (const error of errors.splice(0)) options.onError(error, ownership);
      for (const code of exits.splice(0)) options.onExit(code, ownership);
    },
    deliverLaunch: () => {
      if (!options.isCurrent(ownership) || !threadModule) throw Error('Native pthread delivery lost its Worker or module');
      ownership.deliverLaunch({ ...init,
        direct: kernel.directAttachmentForGroupedTask(ownership.receipt.pid, ownership.receipt.tid) }, kernel.wasmModules);
    },
    cancelNativeObservers: () => {
      forward = false;
      ownership?.cancelReadiness(Error('Kernel cancelled pthread readiness'));
      messages.length = errors.length = exits.length = 0;
    },
    contain: async () => { await ownership?.contain(); },
    disposeObjects: () => {
      if (ownership) { ownership.disposeReferences(); options.discard(ownership); }
      messages.length = errors.length = exits.length = 0;
    },
  });
  return ownership;
}
