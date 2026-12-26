import { readFileSync } from "node:fs";
import { vi } from "vitest";
import { resolveBinary } from "../../src/binary-resolver";
import { createWorkerAbsence, DeferredWorkerHandle } from "../../src/deferred-worker-handle";
import { CentralizedKernelWorker } from "../../src/kernel-worker";
import { NodePlatformIO } from "../../src/vfs/host-directories";
import { ProcessGenerationObservations } from "../../src/process-generation-observation";
import {
  ProgramDriver, type EndedProgram, type ProgramDriverHost, type ProgramDriverKernel, type ProgramImage,
  type ProgramThreadWorker,
} from "../../src/program-driver";
import { MockWorkerHandle, type WorkerHandle } from "../../src/worker-adapter";
import { beginProcessWorkerExecution, createProcessWorkerStartupPermit, createWorkerQuiescence } from "../../src/worker-quiescence";

/**
 * A kernel whose decisions about ending programs are the real ones. It runs
 * no guest, so the calls that carry out an effect are stand-ins.
 */
export async function decidingKernel(): Promise<ProgramDriverKernel> {
  const real = new CentralizedKernelWorker(
    { maxWorkers: 1, dataBufferSize: 65536, useSharedMemory: true }, new NodePlatformIO(),
  );
  const bytes = readFileSync(resolveBinary("kernel.wasm"));
  await real.init(bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer);
  return {
    get canReportPrograms() { return real.canReportPrograms; },
    programReport: (facts, perform) => real.programReport(facts, perform),
    notifyHostProcessCrashed: vi.fn(),
    failIfDirectWorkerHeldLock: vi.fn(() => false),
    killBlockedProcessForTeardown: vi.fn(async () => new Set<number>()),
    beginKernelTeardown: vi.fn(async () => new Set<number>()),
    deactivateProcess: vi.fn(() => true),
    unregisterProcess: vi.fn(() => true),
    settleRetiredChannelListeners: vi.fn(async () => {}),
    releaseDirectGeneration: vi.fn(),
    reapHostOwnedExitedProcess: vi.fn(() => "reaped" as const),
  };
}

export type TestImage = ProgramImage & { worker: WorkerHandle; released?: "exact" | "forced" };

export function testWorker(start = true) {
  const worker = new DeferredWorkerHandle(() => new MockWorkerHandle());
  const startupPermit = createProcessWorkerStartupPermit();
  if (start) {
    worker.start();
    // The program runs: it can no longer be stopped from starting.
    beginProcessWorkerExecution(startupPermit);
  }
  return {
    worker,
    startupPermit,
    workerQuiescence: createWorkerQuiescence(),
    execRetirement: createWorkerQuiescence(),
    workerAbsence: createWorkerAbsence(worker, () => {}),
  };
}

export function testThread(tid: number, start = true): ProgramThreadWorker {
  return { ...testWorker(start), tid, threadExit: createWorkerQuiescence() };
}

/** A host that writes down what the driver asks of it. */
export async function programDriverFixture() {
  const kernel = await decidingKernel();
  const images = new Map<number, TestImage>();
  const threads = new Map<number, ProgramThreadWorker[]>();
  const log: string[] = [];
  const results: EndedProgram[] = [];
  const progress: [number, number, boolean][] = [];
  const diagnostics: string[] = [];
  const observations = new ProcessGenerationObservations(() => {});
  const host: ProgramDriverHost<TestImage> = {
    kernel: () => kernel,
    current: (pid) => images.get(pid),
    takeThreads(pid) { const taken = threads.get(pid) ?? []; threads.delete(pid); return taken; },
    onEnding: vi.fn(),
    publishExit: (pid, _image, status) => { log.push(`exit ${pid} ${status}`); },
    async endWorker(pid, image, thread, fenced) {
      log.push(`end ${thread?.tid ?? pid}${fenced ? "" : " without fence"}`);
      await (thread?.worker ?? image.worker).terminate();
      log.push(`gone ${thread?.tid ?? pid}`);
    },
    releaseViews: vi.fn(() => true),
    forget: (pid) => { images.delete(pid); },
    onEnded: (_pid, _image, result) => { results.push(result); },
    onDetached: (pid) => { log.push(`detached ${pid}`); },
    onShutdownProgress: (...event) => { progress.push(event); },
    observations,
    reportDiagnostic: ({ message }) => { diagnostics.push(message); },
  };
  const driver = new ProgramDriver(host);
  return {
    driver, kernel, host, images, threads, log, results, progress, diagnostics,
    /** Register a running image as `pid`. */
    run(pid: number, start = true): TestImage {
      const lease = (how: "exact" | "forced") => () => {
        if (image.released) throw new Error("released twice");
        image.released = how;
        log.push(`${how} release ${pid}`);
      };
      const image: TestImage = {
        ...testWorker(start),
        memory: new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true }),
        memoryLease: {
          release: lease("exact"), releaseAfterForcedTermination: lease("forced"),
        } as unknown as TestImage["memoryLease"],
      };
      images.set(pid, image);
      return image;
    },
  };
}
