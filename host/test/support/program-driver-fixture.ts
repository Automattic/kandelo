import { readFileSync } from "node:fs";
import { vi } from "vitest";
import { resolveBinary } from "../../src/shared/binary-resolver";
import { createWorkerAbsence, DeferredWorkerHandle } from "../../src/program/deferred-worker-handle";
import { KernelDriver } from "../../src/kernel/driver";
import type { DirectWorkers } from "../../src/direct/direct-workers";
import { NodePlatformIO } from "../../src/vfs/host-directories";
import { ProcessGenerationObservations, type ProcessGenerationEventData } from "../../src/shared/process-generation-observation";
import {
  ProgramDriver, type EndedProgram, type ProgramDriverHost, type ProgramDriverKernel, type ProgramImage,
  type ProgramThreadWorker,
} from "../../src/kernel/program-driver";
import { MockWorkerHandle, type WorkerHandle } from "../../src/shared/worker-adapter";
import { beginProcessWorkerExecution, createProcessWorkerStartupPermit, createWorkerQuiescence } from "../../src/program/worker-quiescence";
import { PROGRAM } from "./program-number";

/**
 * A kernel whose decisions about ending programs are the real ones. It runs
 * no guest, so the calls that carry out an effect are stand-ins.
 */
export async function decidingKernel(): Promise<ProgramDriverKernel> {
  const real = new KernelDriver(
    {}, new NodePlatformIO(),
  );
  const bytes = readFileSync(resolveBinary("kernel.wasm"));
  await real.init(bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer);
  return {
    get canReportPrograms() { return real.canReportPrograms; },
    programReport: (facts, perform) => real.programReport(facts, perform),
    notifyHostProcessCrashed: vi.fn(),
    killBlockedProcessForTeardown: vi.fn(async () => {}),
    beginKernelTeardown: vi.fn(async () => {}),
    deactivateProcess: vi.fn(() => true),
    unregisterProcess: vi.fn(() => true),
    channelListeners: { settle: vi.fn(async () => {}) },
    retireChannels: vi.fn(async () => {}),
    direct: { release: vi.fn() } as unknown as DirectWorkers,
  };
}

export type TestImage = ProgramImage & { worker: WorkerHandle; released?: boolean };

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
    workerAbsence: createWorkerAbsence(worker, () => {}),
  };
}

export function testThread(tid: number, start = true): ProgramThreadWorker {
  return { ...testWorker(start), tid };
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
  const observed: ProcessGenerationEventData[] = [];
  const observations = new ProcessGenerationObservations((event) => { observed.push(event); });
  observations.enable();
  const host: ProgramDriverHost<TestImage> = {
    kernel: () => kernel,
    current: (pid) => images.get(pid),
    takeThreads(pid) { const taken = threads.get(pid) ?? []; threads.delete(pid); return taken; },
    onEnding: vi.fn(),
    publishExit: (pid, _image, status) => { log.push(`exit ${pid} ${status}`); },
    async endWorker(pid, image, thread) {
      log.push(`end ${thread?.tid ?? pid}`);
      await (thread?.worker ?? image.worker).terminate();
      log.push(`gone ${thread?.tid ?? pid}`);
      return false;
    },
    releaseViews: vi.fn(() => true),
    forget: (pid) => { images.delete(pid); },
    onEnded: (_pid, _image, result) => { results.push(result); },
    onDetached: (pid) => { log.push(`detached ${pid}`); },
    launch: () => { throw new Error("nothing is launched here"); },
    onShutdownProgress: (...event) => { progress.push(event); },
    observations,
    reportDiagnostic: ({ message }) => { diagnostics.push(message); },
  };
  const driver = new ProgramDriver(host);
  let program = PROGRAM;
  return {
    driver, kernel, host, images, threads, log, results, progress, diagnostics, observed,
    /** Register a running image as `pid`. */
    run(pid: number, start = true): TestImage {
      const image: TestImage = {
        ...testWorker(start),
        program: program++,
        memory: new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true }),
        memoryLease: {
          release() {
            if (image.released) throw new Error("released twice");
            image.released = true;
            log.push(`release ${pid}`);
          },
        } as unknown as TestImage["memoryLease"],
      };
      images.set(pid, image);
      observations.admit(pid, image);
      return image;
    },
  };
}
