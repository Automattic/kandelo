/**
 * The kernel Worker: it has a computer's kernel, runs its programs and does
 * what its owner asks. Both hosts use this. What only one of them can do is
 * `WorkerPlatform`.
 */
import { endComputer, type EndPlatform } from "./end-computer";
import { formatHostErrorDiagnostic } from "./host-diagnostic";
import type { InitErrorMessage, SharedToOwner, StderrMessage, StdoutMessage } from "./kernel-protocol-shared";
import type { CentralizedKernelWorker } from "./kernel-worker";
import { machineRequests, type MachineRequestPlatform, type ServedRequest } from "./machine-requests";
import type { ServiceNetwork } from "./networking/service-network";
import type { ProcessMemories } from "./process-memories";
import type { LaunchedImage } from "./program-launcher";
import { ProgramRuntime, type ProgramMessage, type ProgramPlatform } from "./program-runtime";
import { startComputer, type ComputerPlatform, type StartMessage } from "./start-computer";
import type { StorageCloseLedger } from "./storage-close-ledger";
import type { SupervisedWorkerAdapter } from "./supervised-worker-adapter";
import {
  NoValidOverlayGenerationError, OlderComputerError, UnconfirmedDiskError, UnfinishedDiskError,
} from "./vfs/saved-computer";

type ToOwner = SharedToOwner | StdoutMessage | StderrMessage | ProgramMessage;

/** What a host gives a computer. */
export type ComputerParts = Omit<ComputerPlatform, "made" | "openedMemories" | "fatal" | "post">;

export interface WorkerPlatform<Image extends LaunchedImage, Start, Own extends { type: string }>
  extends Pick<EndPlatform, "cancel" | "beforeWorkers" | "close">,
  Pick<MachineRequestPlatform<Image>, "openTemporary" | "writeFile"> {
  /** Send a message to the owner. `Own` are those that only this host has. */
  send(message: ToOwner | Own, transfer: Transferable[]): void;
  /** What of the storage is open. */
  readonly storage: StorageCloseLedger;
  readonly programs: Pick<ProgramPlatform<Image>,
    "publishExit" | "imageFields" | "terminationProvesQuiescence" | "releaseViews" | "failureContext" | "tracing"
    | "wantsTestFault">;
  /** What this host gives the computer that `message` asks for. */
  prepare(message: Start): Promise<ComputerParts>;
  /** There is a kernel. It has not started. */
  made?(kernel: CentralizedKernelWorker): void;
  /** Programs can run. Tell the owner. */
  started(): void;
  /** The computer did not start. */
  startFailed?(): Promise<void>;
  /** The computer is about to end. */
  ending?(): Promise<void>;
  /** End this Worker, soon: the messages to the owner have to leave. */
  die(): void;
}

function recovery(error: unknown): InitErrorMessage["recovery"] {
  if (error instanceof NoValidOverlayGenerationError) return "no-valid-overlay-generation";
  if (error instanceof UnfinishedDiskError) return "unfinished-disk";
  if (error instanceof OlderComputerError) return "older-computer";
  return undefined;
}

export class ComputerWorker<Image extends LaunchedImage, Start extends StartMessage<unknown, unknown>, Own extends { type: string }> {
  /** These come with the start. */
  kernel!: CentralizedKernelWorker;
  memories!: ProcessMemories;
  #workers!: SupervisedWorkerAdapter;
  #services: ServiceNetwork | undefined;
  #hasMemoryGroups = false;
  #ready = false;
  #failed = false;
  readonly runtime: ProgramRuntime<Image>;
  readonly #platform: WorkerPlatform<Image, Start, Own>;
  readonly #serve: (message: { type: string }) => boolean;

  constructor(platform: WorkerPlatform<Image, Start, Own>) {
    this.#platform = platform;
    const post = (message: ToOwner, transfer?: ArrayBuffer[]) => this.post(message, transfer);
    this.runtime = new ProgramRuntime<Image>({
      ...platform.programs,
      publishExit: (pid, image, status) => {
        this.runtime.jobs.exited(pid, status);
        platform.programs.publishExit(pid, image, status);
      },
      kernel: () => this.kernel,
      memories: () => this.memories,
      hasMemoryGroups: () => this.#hasMemoryGroups,
      createWorker: (init) => this.#workers.createWorker(init),
      post,
      fatal: (error) => this.#fail(error),
    });
    this.#serve = machineRequests({
      kernel: () => this.kernel,
      services: () => this.#services!,
      ready: () => this.#ready,
      runtime: this.runtime,
      post,
      openTemporary: platform.openTemporary,
      writeFile: (message, write) => platform.storage.run(() => platform.writeFile(message, write)),
      end: () => this.#end(),
    });
  }

  /** Whether the computer has started, and has not begun to end. */
  get ready(): boolean {
    return this.#ready;
  }

  /** Tell the owner, unless a job of the computer itself has the output. */
  post(message: ToOwner | Own, transfer: Transferable[] = []): void {
    const { jobs } = this.runtime;
    const { type } = message;
    if (type === "stdout" || type === "stderr") {
      const { pid, data } = message as StdoutMessage | StderrMessage;
      if (jobs.output(pid, type, data)) return;
    }
    this.#platform.send(message, transfer);
  }

  receive(message: ServedRequest | Start): void {
    if (message.type === "init") {
      void this.#start(message as Start);
    } else if (!this.#serve(message)) {
      this.runtime.lifecycle.reportHostDiagnostic({
        pid: 0, source: "worker protocol",
        message: `[kernel-worker] unknown message type: ${String(message.type)}`,
      });
    }
  }

  async #start(message: Start): Promise<void> {
    const platform = this.#platform;
    // WHY within the gate: an end that comes meanwhile waits for all of this.
    await this.runtime.creators.run("kernel initialization", async () => {
      try {
        await platform.storage.run(async () => {
          await startComputer(message, this.runtime, {
            ...await platform.prepare(message),
            made: ({ kernel, workers, services }) => {
              this.kernel = kernel;
              this.#workers = workers;
              this.#services = services;
              platform.made?.(kernel);
            },
            openedMemories: (memories) => {
              this.memories = memories;
              this.#hasMemoryGroups = message.config.memoryGroups !== undefined;
            },
            fatal: (error) => this.#fail(error),
            post: (own) => this.post(own),
          });
          this.#ready = true;
          platform.started();
        });
      } catch (error) {
        this.#stop();
        if (error instanceof UnconfirmedDiskError) this.kernel.failPersistenceWriter(error);
        await platform.startFailed?.().catch((failure: unknown) => {
          console.error(`[kernel-worker] cleaning up after a failed start: ${formatHostErrorDiagnostic(failure)}`);
        });
        throw error;
      }
    }).catch((error: unknown) => {
      this.#stop();
      this.post({ type: "init_error", error: formatHostErrorDiagnostic(error), recovery: recovery(error) });
    });
  }

  #stop(): void {
    this.#ready = false;
    this.kernel?.sessionLinks.dispose();
    this.#services?.dispose();
  }

  async #end(): Promise<unknown> {
    if (this.#platform.ending !== undefined) await this.#platform.ending();
    const { cancel, beforeWorkers, close } = this.#platform;
    return endComputer(this.runtime, {
      kernel: () => this.kernel, workers: () => this.#workers, stop: () => this.#stop(), cancel, beforeWorkers, close,
    });
  }

  /** Nobody can trust the kernel any more, so nothing may call it. */
  #fail(error: Error): void {
    if (this.#failed) return;
    this.#failed = true;
    this.#stop();
    const detail = formatHostErrorDiagnostic(error);
    try {
      this.runtime.lifecycle.reportHostDiagnostic({
        pid: 0, source: "kernel fatal", message: `[kernel-worker] fatal kernel instance failure: ${detail}`,
      });
      this.post({ type: "kernel_fatal", error: detail });
    } finally {
      this.runtime.terminateAll();
      this.#platform.die();
    }
  }
}
